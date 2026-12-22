//! A small HTTP/1.1 server: one thread and one request per connection.

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const MAX_HEAD: usize = 64 * 1024;
const MAX_HEADERS: usize = 100;
const MAX_CONNECTIONS: usize = 256;
const READ_TIMEOUT: Duration = Duration::from_secs(20);

pub struct Request {
    pub method: String,
    /// Path and query exactly as the browser sent them.
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub content_length: u64,
    pub local: SocketAddr,
    pub peer: SocketAddr,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    pub fn raw_path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }

    pub fn query(&self) -> &str {
        self.target.split_once('?').map_or("", |(_, q)| q)
    }

    pub fn is_from_this_computer(&self) -> bool {
        self.local.ip().is_loopback()
    }

    pub fn cookie(&self, name: &str) -> Option<&str> {
        self.header("Cookie")?.split(';').find_map(|pair| {
            let (key, value) = pair.trim().split_once('=')?;
            (key == name).then_some(value)
        })
    }
}

/// The connection: the request body is read from it, and the answer goes to it.
pub struct Exchange {
    stream: TcpStream,
    early_body: io::Cursor<Vec<u8>>,
    body_left: u64,
    head_only: bool,
    pub extra_headers: Vec<(String, String)>,
    pub status: u16,
}

impl Read for Exchange {
    /// Reads the request body and stops at its end.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let limit = buffer.len().min(self.body_left.min(usize::MAX as u64) as usize);
        if limit == 0 {
            return Ok(0);
        }
        let mut count = self.early_body.read(&mut buffer[..limit])?;
        if count == 0 {
            count = self.stream.read(&mut buffer[..limit])?;
        }
        if count == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.body_left -= count as u64;
        Ok(count)
    }
}

impl Exchange {
    /// Sends the status line and headers. With no length, the end of the
    /// connection marks the end of the body.
    pub fn start(&mut self, status: u16, headers: &[(&str, &str)], length: Option<u64>) -> io::Result<()> {
        self.status = status;
        let mut head = format!("HTTP/1.1 {status} {}\r\n", reason(status));
        let extra = self.extra_headers.iter().map(|(n, v)| (n.as_str(), v.as_str()));
        let mut has_cache_rule = false;
        for (name, value) in headers.iter().copied().chain(extra) {
            // A line break in a value could add headers or start a new response.
            if name.is_empty() || (name.to_owned() + value).contains(['\r', '\n', '\0']) {
                continue;
            }
            has_cache_rule |= name.eq_ignore_ascii_case("cache-control");
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if !has_cache_rule {
            // A refresh always shows the latest saved version of a file.
            head.push_str("Cache-Control: no-store\r\n");
        }
        if let Some(length) = length {
            head.push_str(&format!("Content-Length: {length}\r\n"));
        }
        head.push_str("Connection: close\r\n\r\n");
        self.stream.write_all(head.as_bytes())
    }

    pub fn write_body(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.head_only {
            return Ok(());
        }
        self.stream.write_all(bytes)
    }

    pub fn is_head(&self) -> bool {
        self.head_only
    }

    pub fn send(&mut self, status: u16, kind: &str, body: &[u8]) -> io::Result<()> {
        self.start(status, &[("Content-Type", kind)], Some(body.len() as u64))?;
        self.write_body(body)
    }

    pub fn redirect(&mut self, status: u16, location: &str) -> io::Result<()> {
        self.start(status, &[("Location", location)], Some(0))
    }

    /// Closes politely. Closing while unread data is waiting would make the
    /// system cut the connection, and the browser could lose the answer.
    fn finish(mut self) {
        let _ = self.stream.shutdown(Shutdown::Write);
        let _ = self.stream.set_read_timeout(Some(Duration::from_millis(500)));
        let mut buffer = [0u8; 16 * 1024];
        for _ in 0..64 {
            match self.stream.read(&mut buffer) {
                Ok(count) if count > 0 => {}
                _ => break,
            }
        }
    }
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        410 => "Gone",
        411 => "Length Required",
        413 => "Content Too Large",
        416 => "Range Not Satisfiable",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        _ => "Status",
    }
}

pub trait Handler: Send + Sync + 'static {
    fn handle(&self, request: &Request, exchange: &mut Exchange) -> io::Result<()>;
    /// Called after each answer, for the log.
    fn finished(&self, _request: &Request, _status: u16) {}
}

/// Answers requests on the listener until the program ends.
pub fn serve(listener: TcpListener, handler: Arc<dyn Handler>) {
    static OPEN: AtomicUsize = AtomicUsize::new(0);
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        if OPEN.load(Ordering::Relaxed) >= MAX_CONNECTIONS {
            continue; // Dropping the stream closes it.
        }
        OPEN.fetch_add(1, Ordering::Relaxed);
        let handler = handler.clone();
        let started = std::thread::Builder::new().spawn(move || {
            let _ = converse(stream, &*handler);
            OPEN.fetch_sub(1, Ordering::Relaxed);
        });
        if started.is_err() {
            OPEN.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

fn converse(mut stream: TcpStream, handler: &dyn Handler) -> io::Result<()> {
    stream.set_read_timeout(Some(READ_TIMEOUT))?;
    stream.set_nodelay(true)?;
    let parsed = read_request(&mut stream);
    let (early_body, length, head_only) = match &parsed {
        Ok((request, early)) => (early.clone(), request.content_length, request.method == "HEAD"),
        Err(_) => (Vec::new(), 0, false),
    };
    let mut exchange = Exchange {
        stream,
        early_body: io::Cursor::new(early_body),
        body_left: length,
        head_only,
        extra_headers: Vec::new(),
        status: 0,
    };
    match parsed {
        Ok((request, _)) => {
            let result = handler.handle(&request, &mut exchange);
            handler.finished(&request, exchange.status);
            exchange.finish();
            result
        }
        Err(0) => Ok(()), // The browser opened a spare connection and left it unused.
        Err(status) => {
            let sent = exchange.send(status, "text/plain", reason(status).as_bytes());
            exchange.finish();
            sent
        }
    }
}

/// Returns the request and any part of its body that arrived with the headers.
fn read_request(stream: &mut TcpStream) -> Result<(Request, Vec<u8>), u16> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let count = match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return Err(if data.is_empty() { 0 } else { 400 }),
            Ok(count) => count,
        };
        data.extend_from_slice(&chunk[..count]);
        if let Some((request, used)) = parse_head(&data, stream)? {
            return Ok((request, data.split_off(used)));
        }
        if data.len() > MAX_HEAD {
            return Err(431);
        }
    }
}

fn parse_head(data: &[u8], stream: &TcpStream) -> Result<Option<(Request, usize)>, u16> {
    let mut storage = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut parsed = httparse::Request::new(&mut storage);
    let used = match parsed.parse(data) {
        Ok(httparse::Status::Complete(used)) => used,
        Ok(httparse::Status::Partial) => return Ok(None),
        Err(httparse::Error::TooManyHeaders) => return Err(431),
        Err(_) => return Err(400),
    };
    let headers: Vec<(String, String)> = parsed
        .headers
        .iter()
        .map(|h| (h.name.to_owned(), String::from_utf8_lossy(h.value).into_owned()))
        .collect();
    let target = parsed.path.unwrap_or("").to_owned();
    if !target.starts_with('/') {
        return Err(400);
    }
    let values = |name: &str| -> Vec<&str> {
        headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.trim()).collect()
    };
    if !values("Transfer-Encoding").is_empty() {
        return Err(411); // Browsers always say how long a body is.
    }
    let content_length = match values("Content-Length")[..] {
        [] => 0,
        [one] if !one.is_empty() && one.bytes().all(|b| b.is_ascii_digit()) => {
            one.parse().map_err(|_| 413u16)?
        }
        _ => return Err(400),
    };
    let request = Request {
        method: parsed.method.unwrap_or("").to_owned(),
        target,
        content_length,
        local: stream.local_addr().map_err(|_| 400u16)?,
        peer: stream.peer_addr().map_err(|_| 400u16)?,
        headers,
    };
    if values_differ(&request) {
        return Err(400);
    }
    Ok(Some((request, used)))
}

fn values_differ(request: &Request) -> bool {
    let hosts = request.headers.iter().filter(|(n, _)| n.eq_ignore_ascii_case("host"));
    hosts.count() > 1
}

/// Who may use a server.
pub struct Access {
    pub port: u16,
    /// This computer's address on the Wi-Fi, when other devices are let in.
    pub network: Option<IpAddr>,
    pub key: String,
}

impl Access {
    /// Returns true when the request may go on. Otherwise it was answered.
    pub fn check(&self, request: &Request, exchange: &mut Exchange) -> io::Result<bool> {
        // A website can point its own domain name at this computer and read
        // local files through the visitor's browser. Such requests carry that
        // domain in the Host header, so only this server's names are accepted.
        let host = request.header("Host").unwrap_or("").trim().to_ascii_lowercase();
        let own = |name: &str| host == format!("{name}:{}", self.port) || (self.port == 80 && host == name);
        let network = self.network.map(|ip| ip.to_string());
        if !own("localhost") && !own("127.0.0.1") && !network.as_deref().is_some_and(own) {
            deny(exchange, "Open this address as localhost.")?;
            return Ok(false);
        }
        if request.is_from_this_computer() {
            return Ok(true);
        }
        let given = crate::text::query_value(request.query(), "key").unwrap_or_default();
        if request.method == "GET" && self.matches(&given) {
            // One leading slash only: "//name" would lead to another website.
            let path = format!("/{}", request.raw_path().trim_start_matches('/'));
            let cookie = format!("{}={}; Path=/; HttpOnly; SameSite=Lax", self.cookie(), self.key);
            exchange.start(303, &[("Location", &path), ("Set-Cookie", &cookie)], Some(0))?;
            return Ok(false);
        }
        if request.cookie(&self.cookie()).is_some_and(|key| self.matches(key)) {
            return Ok(true);
        }
        deny(exchange, "Scan the QR code on the computer again.")?;
        Ok(false)
    }

    fn matches(&self, given: &str) -> bool {
        !self.key.is_empty() && crate::text::same_key(given, &self.key)
    }

    /// Cookies don't tell ports apart, so the port is part of the name.
    pub fn cookie(&self) -> String {
        format!("righthost_{}", self.port)
    }
}

fn deny(exchange: &mut Exchange, message: &str) -> io::Result<()> {
    let page = crate::pages::message("Not allowed", message);
    exchange.send(403, "text/html; charset=utf-8", page.as_bytes())
}

/// Tells whether another server already answers on this port of this computer.
///
/// Trying to listen isn't enough. Windows can let two programs listen on one
/// port when one of them, as Apache does, listens on every address. Browsers
/// also try IPv6 first for "localhost", where a different program may answer.
fn is_answered(port: u16) -> bool {
    const PATIENCE: Duration = Duration::from_millis(150);
    [IpAddr::V4(Ipv4Addr::LOCALHOST), IpAddr::V6(Ipv6Addr::LOCALHOST)]
        .iter()
        .any(|ip| TcpStream::connect_timeout(&(*ip, port).into(), PATIENCE).is_ok())
}

/// Listens on the wanted port, or on the first free one from `first`.
pub fn listen(port: Option<u16>, first: u16, network: Option<IpAddr>) -> io::Result<(Vec<TcpListener>, u16)> {
    let loopback = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let open = |port: u16| -> io::Result<(Vec<TcpListener>, u16)> {
        let local = TcpListener::bind((loopback, port))?;
        let port = local.local_addr()?.port();
        let mut all = vec![local];
        if let Some(ip) = network {
            all.push(TcpListener::bind((ip, port))?);
        }
        Ok((all, port))
    };
    if let Some(port) = port {
        if is_answered(port) {
            return Err(io::Error::new(io::ErrorKind::AddrInUse, "another server is using it"));
        }
        return open(port);
    }
    for candidate in first..first + 100 {
        if !is_answered(candidate) {
            if let Ok(found) = open(candidate) {
                return Ok(found);
            }
        }
    }
    open(0)
}
