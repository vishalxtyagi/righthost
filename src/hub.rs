//! Shares files and folders with phones on the same Wi-Fi, and takes files back.

use crate::http::{Access, Exchange, Handler, Request};
use crate::pages::{self, Row, OWN};
use crate::site::{is_hidden, is_unsafe, list, send_file};
use crate::{mime, text};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const HTML: &str = "text/html; charset=utf-8";
const TOKEN_HEADER: &str = "X-RightHost-Token";
const MAX_PATH_TEXT: u64 = 64 * 1024;

/// Starts a website for a folder. Gives its links for the phone and for here.
pub type StartSite = dyn Fn(&Path, &str) -> Result<(String, String), String> + Send + Sync;

struct Item {
    id: u64,
    name: String,
    path: PathBuf,
    is_folder: bool,
    /// Links for the phone and for this computer.
    site: Option<(String, String)>,
}

pub struct Hub {
    access: Access,
    /// Proves that a new share comes from this user's own right-click menu.
    token: String,
    items: Mutex<Vec<Item>>,
    next_id: AtomicU64,
    inbox: PathBuf,
    received: Mutex<Vec<(String, u64)>>,
    start_site: Box<StartSite>,
    last_phone: Mutex<Option<Instant>>,
    last_here: Mutex<Option<Instant>>,
    home: Option<PathBuf>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn seen_within(moment: &Mutex<Option<Instant>>, seconds: u64) -> bool {
    lock(moment).is_some_and(|m| m.elapsed() < Duration::from_secs(seconds))
}

impl Hub {
    pub fn new(
        access: Access,
        token: String,
        inbox: PathBuf,
        home: Option<PathBuf>,
        start_site: Box<StartSite>,
    ) -> Self {
        Hub {
            access,
            token,
            items: Mutex::default(),
            next_id: AtomicU64::new(1),
            inbox,
            received: Mutex::default(),
            start_site,
            last_phone: Mutex::default(),
            last_here: Mutex::default(),
            home,
        }
    }

    pub fn phone_link(&self) -> String {
        let ip = self.access.network.map(|ip| ip.to_string()).unwrap_or_default();
        format!("http://{ip}:{}/?key={}", self.access.port, self.access.key)
    }

    pub fn local_link(&self) -> String {
        format!("http://localhost:{}/", self.access.port)
    }

    /// True when a page that shows new items is open somewhere.
    pub fn is_watched(&self) -> bool {
        seen_within(&self.last_phone, 10) || seen_within(&self.last_here, 90)
    }

    pub fn add(&self, path: &Path) -> Result<(), String> {
        let info = path.metadata().map_err(|e| format!("{} can't be shared: {e}", path.display()))?;
        if info.is_dir() {
            check_shareable(path, self.home.as_deref())?;
        }
        if lock(&self.items).iter().any(|i| i.path == path) {
            return Ok(());
        }
        let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let ending = mime::extension(path);
        let index = ["index.html", "index.htm", "index.php", "public/index.php"];
        let site = if info.is_dir() && index.iter().any(|i| path.join(i).is_file()) {
            Some((self.start_site)(path, "/")?)
        } else if info.is_file() && matches!(ending.as_str(), "html" | "htm" | "php") {
            let folder = path.parent().ok_or("This page has no folder.")?;
            check_shareable(folder, self.home.as_deref())?;
            Some((self.start_site)(folder, &format!("/{}", text::encode_path(&name)))?)
        } else {
            None
        };
        crate::log(&format!("Sharing  {}", path.display()));
        lock(&self.items).push(Item {
            id: self.next_id.fetch_add(1, Ordering::Relaxed),
            name,
            path: path.to_owned(),
            is_folder: info.is_dir(),
            site,
        });
        Ok(())
    }

    /// The part of both pages that changes while they are open.
    fn lists(&self, here: bool) -> String {
        let mut rows = Vec::new();
        let mut out = String::new();
        for item in lock(&self.items).iter() {
            let link = format!("/i/{}", item.id);
            let site = item.site.as_ref().map(|(phone, local)| if here { local } else { phone });
            let (note, action) = if item.is_folder {
                ("Folder".to_owned(), site.map(|s| ("Open website".into(), s.clone())))
            } else {
                let size = item.path.metadata().map_or(0, |m| m.len());
                (text::readable_size(size), Some(("Download".into(), format!("{link}?download=1"))))
            };
            let link = match site {
                Some(site) if !item.is_folder => site.clone(),
                _ if item.is_folder => link + "/",
                _ => link,
            };
            rows.push(Row { name: item.name.clone(), link, note, action });
        }
        rows.reverse(); // Newest first.
        out.push_str(&pages::rows(&rows));
        let received = lock(&self.received);
        if !received.is_empty() {
            let title = if here { "Received from your phone" } else { "Sent to the computer" };
            out.push_str(&format!("<h2>{title}</h2><ul class=\"files\">"));
            for (name, size) in received.iter().rev() {
                out.push_str(&format!(
                    "<li><span class=\"name\">{}</span><span>{}</span></li>",
                    text::escape_html(name),
                    text::readable_size(*size)
                ));
            }
            out.push_str("</ul>");
            if here {
                let place = text::escape_html(&self.inbox.to_string_lossy());
                out.push_str(&format!("<p class=\"quiet\">Saved in {place}</p>"));
            }
        }
        out
    }

    fn home_page(&self, here: bool) -> Result<String, String> {
        let lists = format!("<div id=\"lists\">{}</div>", self.lists(here));
        let script = format!("<script src=\"{OWN}hub.js\"></script>");
        let body = if here {
            let link = self.phone_link();
            format!(
                "<div class=\"scan\"><h1>Scan with your phone's camera</h1>{}\
                 <p>{}</p><p class=\"quiet\">Your phone must be on the same Wi-Fi. Anyone there \
                 who has this link can open what you share until you close the RightHost \
                 window.</p></div><h2>Shared now</h2>{lists}\
                 <p class=\"quiet\">Right-click more files or folders to add them here.</p>{script}",
                pages::qr_svg(&link)?,
                text::escape_html(&link),
            )
        } else {
            format!(
                "<h1>Shared with you</h1>{lists}<h2>Send to the computer</h2>\
                 <p><button class=\"main\" id=\"pick\">Choose files or photos</button></p>\
                 <input type=\"file\" id=\"files\" multiple hidden>\
                 <p id=\"sending\" role=\"status\"></p>{script}"
            )
        };
        Ok(pages::page("RightHost", &body))
    }

    fn own_page(&self, request: &Request, exchange: &mut Exchange, name: &str) -> io::Result<()> {
        let here = request.is_from_this_computer();
        match (request.method.as_str(), name) {
            ("GET", "hub.js") => exchange.send(200, "text/javascript", pages::HUB_SCRIPT.as_bytes()),
            ("GET", "lists") => {
                *lock(if here { &self.last_here } else { &self.last_phone }) = Some(Instant::now());
                exchange.send(200, HTML, self.lists(here).as_bytes())
            }
            // Other websites can't add this header without permission, which
            // this server never gives. So they can't send files here.
            ("PUT", "send") if request.header("X-RightHost").is_some() => {
                let name = text::query_value(request.query(), "name").unwrap_or_default();
                match self.receive(exchange, &name, request.content_length) {
                    Ok(saved) => exchange.send(201, "text/plain; charset=utf-8", saved.as_bytes()),
                    Err(error) => {
                        crate::log(&format!("A file from the phone was not saved: {error}"));
                        exchange.send(500, "text/plain", b"The computer could not save this file.")
                    }
                }
            }
            ("POST", "add") if here => {
                let token = request.header(TOKEN_HEADER).unwrap_or("");
                if !text::same_key(token, &self.token) || request.content_length > MAX_PATH_TEXT {
                    return exchange.send(403, "text/plain", b"Not allowed");
                }
                let mut path = String::new();
                exchange.read_to_string(&mut path)?;
                match self.add(Path::new(&path)) {
                    Ok(()) => {
                        if !self.is_watched() {
                            crate::system::open(&self.local_link());
                        }
                        exchange.send(200, "text/plain", b"added")
                    }
                    Err(why) => exchange.send(400, "text/plain; charset=utf-8", why.as_bytes()),
                }
            }
            _ => self.missing(exchange),
        }
    }

    fn missing(&self, exchange: &mut Exchange) -> io::Result<()> {
        let page = pages::message("Not found", "This is no longer shared.");
        exchange.send(404, HTML, page.as_bytes())
    }

    /// Saves a file and never replaces one that is already there.
    fn receive(&self, exchange: &mut Exchange, name: &str, size: u64) -> io::Result<String> {
        std::fs::create_dir_all(&self.inbox)?;
        let name = safe_name(name);
        let (stem, ending) = match name.rfind('.').filter(|i| *i > 0) {
            Some(at) => name.split_at(at),
            None => (name.as_str(), ""),
        };
        let mut number = 1;
        let (mut file, saved) = loop {
            let candidate = if number == 1 { name.clone() } else { format!("{stem} ({number}){ending}") };
            match OpenOptions::new().write(true).create_new(true).open(self.inbox.join(&candidate)) {
                Ok(file) => break (file, candidate),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && number < 10_000 => number += 1,
                Err(e) => return Err(e),
            }
        };
        let path = self.inbox.join(&saved);
        let copied = io::copy(exchange, &mut file).and_then(|count| {
            file.flush()?;
            if count == size {
                Ok(())
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            }
        });
        drop(file);
        if let Err(error) = copied {
            let _ = std::fs::remove_file(&path);
            return Err(error);
        }
        crate::system::mark_as_downloaded(&path);
        crate::log(&format!("Received  {}", path.display()));
        lock(&self.received).push((saved.clone(), size));
        Ok(saved)
    }

    fn item(&self, request: &Request, exchange: &mut Exchange, rest: &str) -> io::Result<()> {
        let (id, inside) = match rest.split_once('/') {
            Some((id, inside)) => (id, Some(inside)),
            None => (rest, None),
        };
        let found = lock(&self.items)
            .iter()
            .find(|i| i.id.to_string() == id)
            .map(|i| (i.path.clone(), i.is_folder, i.name.clone()));
        let Some((path, is_folder, title)) = found else {
            return self.missing(exchange);
        };
        let (path, inside) = match (is_folder, inside) {
            (false, None) => (path, ""),
            (true, None) => return exchange.redirect(302, &format!("/i/{id}/")),
            (true, Some(inside)) => {
                if is_unsafe(inside) || is_hidden(inside) {
                    return self.missing(exchange);
                }
                let mut full = path.clone();
                full.extend(inside.split('/').filter(|p| !p.is_empty() && *p != "."));
                // A link inside the folder must not lead out of it.
                let (Ok(root), Ok(real)) = (path.canonicalize(), full.canonicalize()) else {
                    return self.missing(exchange);
                };
                let within = real.strip_prefix(&root).map(|p| p.to_string_lossy().replace('\\', "/"));
                if !within.is_ok_and(|p| !is_hidden(&p)) {
                    return self.missing(exchange);
                }
                (full, inside)
            }
            (false, Some(_)) => return self.missing(exchange),
        };
        if path.is_dir() {
            if !inside.is_empty() && !inside.ends_with('/') {
                return exchange.redirect(302, &text::encode_path(&format!("/i/{id}/{inside}/")));
            }
            let Ok(rows) = list(&path, "?download=1", false) else {
                return self.missing(exchange);
            };
            let up = if inside.is_empty() { "/" } else { "../" };
            let empty = if rows.is_empty() { "<p>This folder is empty.</p>" } else { "" };
            let title = path.file_name().map_or(title, |n| n.to_string_lossy().into_owned());
            let body = format!(
                "<h1>{}</h1><p><a href=\"{up}\">Back</a></p>{empty}{}",
                text::escape_html(&title),
                pages::rows(&rows)
            );
            return exchange.send(200, HTML, pages::page(&title, &body).as_bytes());
        }
        let Ok(mut file) = File::open(&path) else {
            return self.missing(exchange);
        };
        let size = file.metadata()?.len();
        let kind = mime::for_path(&path);
        let name = path.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
        let download = text::query_value(request.query(), "download").is_some();
        let place = format!(
            "{}; filename*=UTF-8''{}",
            if download { "attachment" } else { "inline" },
            text::encode_component(&name)
        );
        let mut extra = vec![("Content-Disposition", place.as_str()), ("X-Content-Type-Options", "nosniff")];
        if ["text/html", "image/svg+xml", "text/xml"].contains(&kind) {
            // A shared page must not act as this server's own page.
            extra.push(("Content-Security-Policy", "sandbox"));
        }
        send_file(exchange, &mut file, size, kind, request.header("Range"), 200, &extra)
    }
}

impl Handler for Hub {
    fn handle(&self, request: &Request, exchange: &mut Exchange) -> io::Result<()> {
        exchange.extra_headers.push(("Referrer-Policy".into(), "same-origin".into()));
        exchange.extra_headers.push(("X-Frame-Options".into(), "DENY".into()));
        if !self.access.check(request, exchange)? {
            return Ok(());
        }
        let Some(path) = text::percent_decode(request.raw_path()) else {
            return exchange.send(400, "text/plain", b"This address can't be read.");
        };
        if let Some(name) = path.strip_prefix(OWN) {
            return self.own_page(request, exchange, name);
        }
        if !matches!(request.method.as_str(), "GET" | "HEAD") {
            return exchange.send(405, "text/plain", b"This can only be read.");
        }
        if let Some(rest) = path.strip_prefix("/i/") {
            return self.item(request, exchange, rest);
        }
        if path != "/" {
            return self.missing(exchange);
        }
        match self.home_page(request.is_from_this_computer()) {
            Ok(page) => exchange.send(200, HTML, page.as_bytes()),
            Err(why) => exchange.send(500, HTML, pages::message("Something went wrong", &why).as_bytes()),
        }
    }

    fn finished(&self, request: &Request, status: u16) {
        if status != 0 && request.target.starts_with("/i/") {
            let who = if request.is_from_this_computer() { "This computer" } else { "Phone" };
            let path = text::percent_decode(request.raw_path()).unwrap_or_default();
            crate::log(&format!("{who} opened {} ({status})", self.title(&path)));
        }
    }
}

impl Hub {
    /// Names an item in the log, where its address would mean nothing.
    fn title(&self, path: &str) -> String {
        let rest = path.trim_start_matches("/i/");
        let (id, inside) = rest.split_once('/').unwrap_or((rest, ""));
        let items = lock(&self.items);
        match items.iter().find(|i| i.id.to_string() == id) {
            Some(item) if inside.is_empty() => item.name.clone(),
            Some(item) => format!("{}/{inside}", item.name),
            None => "something that isn't shared".into(),
        }
    }
}

/// Stops a whole drive or user folder from being shared by mistake.
pub fn check_shareable(folder: &Path, home: Option<&Path>) -> Result<(), String> {
    let real = folder.canonicalize().map_err(|e| format!("This folder can't be read: {e}"))?;
    let home = home.and_then(|h| h.canonicalize().ok());
    if real.parent().is_none() || home.is_some_and(|h| h.starts_with(&real)) {
        return Err("A whole drive or user folder can't be shared. Choose a folder inside it.".into());
    }
    Ok(())
}

/// Turns a name from another device into one that is safe on Windows.
fn safe_name(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = last
        .chars()
        .map(|c| if c.is_control() || "<>:\"|?*\u{202e}\u{202d}".contains(c) { '_' } else { c })
        .collect();
    let mut clean = clean.trim().trim_start_matches('.').trim_end_matches(['.', ' ']).to_owned();
    while clean.len() > 150 {
        // Shorten the name and keep its ending.
        let at = clean.rfind('.').filter(|i| *i > 0 && clean.len() - i < 20).unwrap_or(clean.len());
        let cut = clean[..at].char_indices().next_back().map_or(0, |(i, _)| i);
        clean.replace_range(cut..at, "");
    }
    if text::is_device_name(&clean) {
        clean.insert(0, '_');
    }
    if clean.is_empty() {
        "file".into()
    } else {
        clean
    }
}

/// Gives a path to the RightHost window that is already sharing.
pub fn hand_over(port: u16, token: &str, path: &Path) -> io::Result<Result<(), String>> {
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
    stream.set_read_timeout(Some(Duration::from_secs(20)))?;
    let body = path.to_str().ok_or_else(|| io::Error::other("The name can't be read."))?;
    write!(
        stream,
        "POST {OWN}add HTTP/1.1\r\nHost: localhost:{port}\r\n{TOKEN_HEADER}: {token}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    let text = answer.split_once("\r\n\r\n").map_or("", |(_, body)| body);
    if answer.starts_with("HTTP/1.1 200") {
        Ok(Ok(()))
    } else if answer.starts_with("HTTP/1.1 400") {
        Ok(Err(text.to_owned()))
    } else {
        Err(io::Error::other("The other RightHost window didn't accept it."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_names_safe() {
        for (given, expected) in [
            ("photo.jpg", "photo.jpg"),
            ("../../etc/passwd", "passwd"),
            ("C:\\Windows\\a.exe", "a.exe"),
            ("a<b>:c?.txt", "a_b__c_.txt"),
            ("CON", "_CON"),
            ("nul.txt", "_nul.txt"),
            ("COM1.log", "_COM1.log"),
            ("common.txt", "common.txt"),
            (".htaccess", "htaccess"),
            ("trailing. . ", "trailing"),
            ("..", "file"),
            ("", "file"),
            ("इमेज.png", "इमेज.png"),
        ] {
            assert_eq!(safe_name(given), expected, "{given:?}");
        }
        let long = safe_name(&("é".repeat(200) + ".jpeg"));
        assert!(long.len() <= 150 && long.ends_with(".jpeg"));
        assert!(safe_name(&"x".repeat(500)).len() <= 150);
        assert!(safe_name(&format!("a.{}", "b".repeat(300))).len() <= 150);
    }

    #[test]
    fn refuses_to_share_too_much() {
        let home = std::env::temp_dir().join("righthost-home-test");
        let inside = home.join("project");
        std::fs::create_dir_all(&inside).unwrap();
        assert!(check_shareable(Path::new("/"), Some(&home)).is_err());
        assert!(check_shareable(&home, Some(&home)).is_err());
        assert!(check_shareable(&std::env::temp_dir(), Some(&home)).is_err());
        assert!(check_shareable(&inside, Some(&home)).is_ok());
    }
}
