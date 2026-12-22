//! Runs PHP pages through php-cgi, which comes with PHP for Windows.

use crate::http::{Exchange, Request};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

const NAME: &str = if cfg!(windows) { "php-cgi.exe" } else { "php-cgi" };

/// Looks for php-cgi on the PATH and where the common packages put it.
pub fn find() -> Option<PathBuf> {
    // Only full paths count, so a php-cgi inside the served folder never runs.
    let on_path = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>());
    let mut folders: Vec<PathBuf> = on_path.unwrap_or_default();
    if cfg!(windows) {
        for place in [r"C:\xampp\php", r"C:\php", r"C:\tools\php"] {
            folders.push(place.into());
        }
        for parent in [r"C:\laragon\bin\php", r"C:\wamp64\bin\php", r"C:\wamp\bin\php", r"C:\tools"] {
            folders.extend(newest_first(Path::new(parent), "php"));
        }
        if let Some(data) = std::env::var_os("LOCALAPPDATA") {
            let packages = Path::new(&data).join(r"Microsoft\WinGet\Packages");
            folders.extend(newest_first(&packages, "PHP.PHP"));
        }
    }
    let found = folders.into_iter().filter(|f| f.is_absolute()).map(|f| f.join(NAME));
    found.into_iter().find(|f| f.is_file())
}

fn newest_first(parent: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(parent) else {
        return Vec::new();
    };
    let mut found: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .map(|e| e.path())
        .collect();
    let version = |path: &PathBuf| -> Vec<u32> {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        name.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
    };
    found.sort_by_key(|p| std::cmp::Reverse(version(p)));
    found
}

pub struct Page<'a> {
    pub program: &'a Path,
    pub root: &'a Path,
    pub file: &'a Path,
    /// The script's address, such as /index.php.
    pub script: &'a str,
    /// What follows the script in the address, such as /products/5.
    pub info: &'a str,
    pub query: &'a str,
    pub rewritten: bool,
    pub port: u16,
    /// The status to use unless the page sets its own.
    pub status: u16,
}

/// Stops PHP when the browser goes away.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn forward_slashes(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// Runs the page. `tail` gets the start of the output and gives what to add
/// at the end of an HTML page.
pub fn run(
    page: &Page,
    request: &Request,
    exchange: &mut Exchange,
    tail: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
) -> io::Result<()> {
    // The body goes through a file, so PHP can read it at its own speed.
    let mut body = temporary_file()?;
    io::copy(exchange, &mut body)?;
    body.rewind()?;

    let mut command = Command::new(page.program);
    // A request header named Proxy must not become a setting for PHP's own
    // connections, and no other request's details may leak into this one.
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("HTTP_") || upper.starts_with("REDIRECT_") {
            command.env_remove(&name);
        }
    }
    let host = request.header("Host").unwrap_or("localhost");
    let settings = [
        ("GATEWAY_INTERFACE", "CGI/1.1".to_owned()),
        ("SERVER_SOFTWARE", concat!("RightHost/", env!("CARGO_PKG_VERSION")).to_owned()),
        ("SERVER_PROTOCOL", "HTTP/1.1".to_owned()),
        ("SERVER_NAME", host.split(':').next().unwrap_or("localhost").to_owned()),
        ("SERVER_PORT", page.port.to_string()),
        ("SERVER_ADDR", request.local.ip().to_string()),
        ("REMOTE_ADDR", request.peer.ip().to_string()),
        ("REMOTE_PORT", request.peer.port().to_string()),
        ("REQUEST_SCHEME", "http".to_owned()),
        ("REQUEST_METHOD", request.method.clone()),
        ("REQUEST_URI", request.target.clone()),
        ("QUERY_STRING", page.query.to_owned()),
        ("DOCUMENT_ROOT", forward_slashes(page.root)),
        ("SCRIPT_FILENAME", forward_slashes(page.file)),
        ("SCRIPT_NAME", page.script.to_owned()),
        ("REDIRECT_STATUS", "200".to_owned()),
    ];
    command.envs(settings);
    if !page.info.is_empty() {
        command.env("PATH_INFO", page.info);
    }
    // With both of these, php-cgi takes the address apart in its own way.
    if page.rewritten && page.info.is_empty() {
        command.env("REDIRECT_URL", crate::text::percent_decode(request.raw_path()).unwrap_or_default());
        command.env("REDIRECT_QUERY_STRING", page.query);
    }
    if request.content_length > 0 {
        command.env("CONTENT_LENGTH", request.content_length.to_string());
    }
    if let Some(kind) = request.header("Content-Type") {
        command.env("CONTENT_TYPE", kind);
    }
    for (name, value) in &request.headers {
        let name = name.to_ascii_uppercase().replace('-', "_");
        let safe = name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if safe && !value.contains('\0') && !["PROXY", "CONTENT_LENGTH", "CONTENT_TYPE"].contains(&&*name) {
            command.env(format!("HTTP_{name}"), value);
        }
    }
    let started = command
        .current_dir(page.file.parent().unwrap_or(page.root))
        .stdin(Stdio::from(body))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let mut child = match started {
        Ok(child) => Running(child),
        Err(error) => {
            crate::log(&format!("PHP could not start: {error}"));
            let text = crate::pages::message("PHP could not start", &error.to_string());
            return exchange.send(500, "text/html; charset=utf-8", text.as_bytes());
        }
    };
    if let Some(errors) = child.0.stderr.take() {
        std::thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                crate::log(&format!("PHP  {line}"));
            }
        });
    }
    let Some(output) = child.0.stdout.take() else {
        return Ok(());
    };
    let mut output = BufReader::new(output);
    let (status, headers) = read_headers(&mut output, page.status)?;
    send_output(output, status, headers, exchange, tail)
}

fn read_headers(output: &mut impl BufRead, status: u16) -> io::Result<(u16, Vec<(String, String)>)> {
    let mut status = status;
    let mut explicit = false;
    let mut headers: Vec<(String, String)> = Vec::new();
    loop {
        let mut line = Vec::new();
        if output.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&line);
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if name.eq_ignore_ascii_case("status") {
            let code = value.split(' ').next().and_then(|c| c.parse().ok());
            status = code.filter(|c| (200..600).contains(c)).unwrap_or(500);
            explicit = true;
        } else {
            if name.eq_ignore_ascii_case("location") && !explicit {
                status = 302;
            }
            headers.push((name.to_owned(), value.to_owned()));
        }
    }
    Ok((status, headers))
}

fn send_output(
    mut output: impl Read,
    status: u16,
    mut headers: Vec<(String, String)>,
    exchange: &mut Exchange,
    tail: &dyn Fn(&[u8]) -> Option<Vec<u8>>,
) -> io::Result<()> {
    let get = |name: &str| {
        headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.to_ascii_lowercase())
    };
    let is_html = get("content-type").is_some_and(|k| k.starts_with("text/html"));
    let plain = get("content-encoding").is_none();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut count = output.read(&mut buffer)?;
    let add = (is_html && plain && !(300..400).contains(&status)).then(|| tail(&buffer[..count])).flatten();
    if add.is_some() {
        headers.retain(|(n, _)| !n.eq_ignore_ascii_case("content-length"));
    }
    headers.retain(|(n, _)| !["connection", "transfer-encoding"].contains(&n.to_ascii_lowercase().as_str()));
    let list: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
    exchange.start(status, &list, None)?;
    if exchange.is_head() {
        return Ok(());
    }
    while count > 0 {
        exchange.write_body(&buffer[..count])?;
        count = output.read(&mut buffer)?;
    }
    match add {
        Some(add) => exchange.write_body(&add),
        None => Ok(()),
    }
}

/// An unnamed file that only this program can open and that is gone when closed.
fn temporary_file() -> io::Result<std::fs::File> {
    let name = crate::text::random_key().map_err(io::Error::other)?;
    let path = std::env::temp_dir().join(format!("righthost-{name}.tmp"));
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        const FILE_ATTRIBUTE_TEMPORARY: u32 = 0x100;
        options.custom_flags(FILE_FLAG_DELETE_ON_CLOSE).attributes(FILE_ATTRIBUTE_TEMPORARY);
        // PHP gets a handle of its own from this one, so nobody else needs access.
        options.share_mode(0);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    #[cfg(unix)]
    std::fs::remove_file(&path)?;
    file.flush()?;
    Ok(file)
}
