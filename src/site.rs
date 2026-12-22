//! Serves a folder as a website.

use crate::htaccess::{self, Facts, Outcome, Settings};
use crate::http::{Access, Exchange, Handler, Request};
use crate::pages::{self, Row, OWN};
use crate::watch::{Event, Watcher};
use crate::{mime, php, text};
use fancy_regex::Regex;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

const HTML: &str = "text/html; charset=utf-8";
const MAX_CHANGED_PAGE: u64 = 10 * 1024 * 1024;

pub struct Options {
    pub single_page_app: bool,
    pub reload: bool,
    pub php: Option<PathBuf>,
}

pub struct Site {
    root: PathBuf,
    access: Access,
    rules: htaccess::Cache,
    watcher: Option<Arc<Watcher>>,
    single_page_app: bool,
    /// Found when the first PHP page is opened.
    php: Mutex<Option<PathBuf>>,
}

/// Returns why an address can't be used, or None if it is fine.
///
/// Windows ignores a dot or space at the end of a name and reads ":" as a
/// hidden stream, so "index.php." or "index.php::$DATA" would show PHP source.
pub fn is_unsafe(path: &str) -> bool {
    path.contains(['\\', ':', '\0'])
        || path.chars().any(char::is_control)
        || path.split('/').any(|p| p == ".." || p.ends_with(['.', ' ']))
        || (cfg!(windows) && path.split('/').any(text::is_device_name))
}

pub fn is_hidden(path: &str) -> bool {
    path.split('/').any(|p| p.starts_with('.') && p != ".well-known")
}

impl Site {
    pub fn new(folder: &Path, access: Access, options: &Options) -> Result<Self, String> {
        // Laravel, Symfony and similar projects keep their pages in "public".
        let has = |name: &str| folder.join(name).is_file();
        let nested = !["index.html", "index.htm", "index.php", ".htaccess"].iter().any(|n| has(n))
            && has("public/index.php");
        let root = if nested { folder.join("public") } else { folder.to_owned() };
        let watcher = options.reload.then(|| Watcher::start(folder)).transpose()?;
        Ok(Site {
            root,
            access,
            rules: Default::default(),
            watcher,
            single_page_app: options.single_page_app,
            php: Mutex::new(options.php.clone()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Looks again as long as PHP is missing, so it can be installed meanwhile.
    fn php(&self) -> Option<PathBuf> {
        let mut known = self.php.lock().unwrap_or_else(|e| e.into_inner());
        if known.is_none() {
            *known = crate::find_php::find();
        }
        known.clone()
    }

    fn disk(&self, path: &str) -> PathBuf {
        let mut full = self.root.clone();
        full.extend(path.split('/').filter(|p| !p.is_empty() && *p != "."));
        full
    }

    fn own_page(&self, request: &Request, exchange: &mut Exchange, name: &str) -> io::Result<()> {
        match (&self.watcher, name) {
            (Some(_), "live.js") => exchange.send(200, "text/javascript", pages::LIVE_SCRIPT.as_bytes()),
            (Some(watcher), "events") if request.method == "GET" => {
                exchange.start(200, &[("Content-Type", "text/event-stream")], None)?;
                let seen = text::query_value(request.query(), "v").unwrap_or_default();
                watcher.follow(&seen, |event| {
                    let line = match event {
                        Event::Ping => ": ping\n\n".to_owned(),
                        Event::Change { version, css_only } => format!(
                            "data: {{\"version\": {}, \"css\": {css_only}}}\n\n",
                            text::json_string(&version)
                        ),
                    };
                    exchange.write_body(line.as_bytes())
                });
                Ok(())
            }
            _ => exchange.send(404, HTML, pages::message("Not found", "There is no such page.").as_bytes()),
        }
    }
}

impl Handler for Site {
    fn handle(&self, request: &Request, exchange: &mut Exchange) -> io::Result<()> {
        // Keeps the phone link's key out of requests to other websites.
        exchange.extra_headers.push(("Referrer-Policy".into(), "same-origin".into()));
        if !self.access.check(request, exchange)? {
            return Ok(());
        }
        exchange.extra_headers.clear();
        let Some(path) = text::percent_decode(request.raw_path()) else {
            return exchange.send(400, "text/plain", b"This address can't be read.");
        };
        if let Some(name) = path.strip_prefix(OWN) {
            return self.own_page(request, exchange, name);
        }
        let visit = Visit { site: self, request };
        if is_unsafe(&path) || (!request.is_from_this_computer() && is_hidden(&path)) {
            return visit.fail(exchange, "/", 404);
        }
        let mut squeezed = path.clone();
        while squeezed.contains("//") {
            squeezed = squeezed.replace("//", "/");
        }
        // Closed files stay closed, whatever the rules would make of them.
        let name = squeezed.rsplit('/').next().unwrap_or("");
        if name.to_ascii_lowercase().starts_with(".ht") || visit.settings(&squeezed).denies(name) {
            return visit.fail(exchange, &squeezed, 403);
        }
        let header = |name: &str| request.header(name).map(str::to_owned);
        let facts = Facts {
            method: &request.method,
            host: request.header("Host").unwrap_or("").trim(),
            port: self.access.port,
            remote: request.peer.ip().to_string(),
            root: &self.root,
            target: &request.target,
            header: &header,
        };
        match htaccess::resolve(&self.rules, &facts, &squeezed, request.query()) {
            Outcome::Redirect { status, location } => exchange.redirect(status, &location),
            Outcome::Status(status) => visit.fail(exchange, &squeezed, status),
            Outcome::Serve { path, query, rewritten } => {
                if is_unsafe(&path) {
                    return visit.fail(exchange, "/", 404);
                }
                visit.serve(exchange, &Place { path: &path, query: &query, rewritten, status: 200 })
            }
        }
    }

    fn finished(&self, request: &Request, status: u16) {
        if status != 0 && !request.target.starts_with(OWN) {
            crate::log(&format!("{status}  {} {}", request.method, crate::without_key(&request.target)));
        }
    }
}

struct Place<'a> {
    path: &'a str,
    query: &'a str,
    rewritten: bool,
    /// The status of an ordinary answer. Error pages use their own.
    status: u16,
}

struct Visit<'a> {
    site: &'a Site,
    request: &'a Request,
}

impl Visit<'_> {
    fn settings(&self, path: &str) -> Settings {
        Settings::new(&self.site.rules, &self.site.root, path)
    }

    fn serve(&self, exchange: &mut Exchange, place: &Place) -> io::Result<()> {
        let path = place.path;
        let disk = self.site.disk(path);
        let settings = self.settings(path);
        if disk.is_dir() {
            return self.folder(exchange, place, &disk, &settings);
        }
        if !path.ends_with('/') && disk.is_file() {
            return self.file(exchange, place, path, "", &disk);
        }
        // "/index.php/products/5" is the page index.php with extra details.
        let ends = path.match_indices(".php/").map(|(i, _)| i + 4);
        for end in ends {
            let script = self.site.disk(&path[..end]);
            if script.is_file() {
                return self.file(exchange, place, &path[..end], &path[end..], &script);
            }
        }
        if place.status == 200 {
            // "/about" shows about.html, as most hosting services do.
            let with_ending = format!("{path}.html");
            let page = self.site.disk(&with_ending);
            if !path.ends_with('/') && page.is_file() {
                return self.file(exchange, place, &with_ending, "", &page);
            }
            if let Some(stand_in) = self.stand_in(path, &settings) {
                let disk = self.site.disk(&stand_in);
                if disk.is_file() {
                    let place = Place { rewritten: true, ..*place };
                    return self.file(exchange, &place, &stand_in, "", &disk);
                }
            }
        }
        self.fail(exchange, path, 404)
    }

    /// Picks the page that handles addresses with no file of their own.
    fn stand_in(&self, path: &str, settings: &Settings) -> Option<String> {
        if let Some(page) = settings.fallback() {
            return Some(page.to_owned());
        }
        let last = path.rsplit('/').next().unwrap_or("");
        let wants_page = self.request.header("Accept").unwrap_or("").contains("text/html");
        let index = self.site.disk("/index.html");
        if self.site.single_page_app && wants_page && !last.contains('.') {
            return Some("/index.html".into());
        }
        if index.is_file() {
            return (wants_page && !last.contains('.') && draws_app(&index)).then(|| "/index.html".into());
        }
        // PHP's own test server does this as well.
        let has_rules = self.site.disk("/.htaccess").is_file();
        (!last.contains('.') && !has_rules).then(|| "/index.php".into())
    }

    fn folder(
        &self,
        exchange: &mut Exchange,
        place: &Place,
        disk: &Path,
        settings: &Settings,
    ) -> io::Result<()> {
        let path = place.path;
        if !path.ends_with('/') {
            let query = self.request.query();
            let mark = if query.is_empty() { "" } else { "?" };
            let location = format!("{}/{mark}{query}", text::encode_path(path));
            return exchange.redirect(301, &location);
        }
        let usual = ["index.html", "index.htm", "index.php"].map(String::from);
        for name in settings.index().unwrap_or(&usual) {
            let page = match name.strip_prefix('/') {
                Some(_) => name.clone(),
                None => format!("{path}{name}"),
            };
            let disk = self.site.disk(&page);
            if !is_unsafe(&page) && disk.is_file() {
                return self.file(exchange, place, &page, "", &disk);
            }
        }
        if !settings.lists_files() || settings.denies("") {
            return self.fail(exchange, path, 403);
        }
        let show_hidden = self.request.is_from_this_computer();
        let Ok(rows) = list(disk, "", show_hidden) else {
            return self.fail(exchange, path, 403);
        };
        let name = path.trim_matches('/');
        let title = if name.is_empty() {
            self.site.root.file_name().map_or("Files".into(), |n| n.to_string_lossy().into_owned())
        } else {
            name.to_owned()
        };
        let up = if name.is_empty() { "" } else { "<p><a href=\"../\">Up one folder</a></p>" };
        let empty = if rows.is_empty() { "<p>This folder is empty.</p>" } else { "" };
        let body = format!("<h1>{}</h1>{up}{empty}{}", text::escape_html(&title), pages::rows(&rows));
        let page = self.with_reload(pages::page(&title, &body).into_bytes(), true);
        exchange.send(place.status, HTML, &page)
    }

    fn file(
        &self,
        exchange: &mut Exchange,
        place: &Place,
        path: &str,
        info: &str,
        disk: &Path,
    ) -> io::Result<()> {
        let settings = self.settings(path);
        // A short Windows name, such as HTACCE~1, stands for the real one.
        let real = disk.canonicalize()?;
        let name = real.file_name().map_or(String::new(), |n| n.to_string_lossy().into_owned());
        if !self.request.is_from_this_computer() {
            let root = self.site.root.canonicalize()?;
            let inside = real.strip_prefix(&root).map(|p| p.to_string_lossy().replace('\\', "/"));
            if !inside.is_ok_and(|p| !is_hidden(&p)) {
                return self.fail(exchange, path, 404);
            }
        }
        if name.to_ascii_lowercase().starts_with(".ht") || settings.denies(&name) {
            return self.fail(exchange, path, 403);
        }
        let ending = mime::extension(&real);
        exchange.extra_headers = settings
            .header_changes(&name)
            .into_iter()
            .filter(|h| !h.name.eq_ignore_ascii_case("cache-control"))
            .filter_map(|h| Some((h.name, h.value?)))
            .collect();
        if matches!(ending.as_str(), "php" | "phtml") {
            return self.php(exchange, place, path, info, disk);
        }
        if !matches!(self.request.method.as_str(), "GET" | "HEAD") {
            return exchange.send(405, "text/plain", b"This file can only be read.");
        }
        let kind = settings.media_type(&ending).map_or_else(|| mime::for_path(&real), str::to_owned);
        let Ok(mut file) = File::open(disk) else {
            return self.fail(exchange, path, 403);
        };
        let size = file.metadata()?.len();
        if kind.starts_with("text/html") && size <= MAX_CHANGED_PAGE {
            let mut content = Vec::new();
            file.read_to_end(&mut content)?;
            let whole = self.is_whole_page(&content);
            return exchange.send(place.status, &kind, &self.with_reload(content, whole));
        }
        let range = self.request.header("Range").filter(|_| place.status == 200);
        send_file(exchange, &mut file, size, &kind, range, place.status, &[])
    }

    fn php(
        &self,
        exchange: &mut Exchange,
        place: &Place,
        path: &str,
        info: &str,
        disk: &Path,
    ) -> io::Result<()> {
        let Some(program) = self.site.php() else {
            crate::log_once("PHP was not found. Open this folder again to install it.");
            let text = "This page needs PHP, and this computer doesn't have it yet. Close the RightHost \
                        window and open the folder again, and RightHost will offer to install it. If you \
                        install PHP or XAMPP yourself, just refresh this page.";
            return exchange.send(500, HTML, pages::message("PHP is not installed", text).as_bytes());
        };
        if let Some(watcher) = &self.site.watcher {
            watcher.uses_php.store(true, Ordering::Relaxed);
        }
        let page = php::Page {
            program: &program,
            root: &self.site.root,
            file: disk,
            script: path,
            info,
            query: place.query,
            rewritten: place.rewritten,
            port: self.site.access.port,
            status: place.status,
        };
        php::run(&page, self.request, exchange, &|start| {
            self.is_whole_page(start).then(|| self.reload_tag()).flatten()
        })
    }

    /// Sends an error, with the site's own page for it if there is one.
    fn fail(&self, exchange: &mut Exchange, path: &str, status: u16) -> io::Result<()> {
        let settings = self.settings(path);
        if let Some(page) = settings.error_page(status) {
            if page.starts_with('/') {
                let page = page.split('?').next().unwrap_or(page);
                let disk = self.site.disk(page);
                if !is_unsafe(page) && disk.is_file() {
                    let place = Place { path: page, query: "", rewritten: true, status };
                    // A page that can't be shown must not ask for itself again.
                    let name = disk.file_name().map_or("".into(), |n| n.to_string_lossy());
                    if !self.settings(page).denies(&name) && !is_hidden(page) {
                        return self.file(exchange, &place, page, "", &disk);
                    }
                }
            } else if page.starts_with("http://") || page.starts_with("https://") {
                return exchange.redirect(302, page);
            } else if page != "default" {
                return exchange.send(status, HTML, page.trim_start_matches('"').as_bytes());
            }
        }
        let text = match status {
            403 => "This site doesn't allow opening this address.",
            404 => "There is no file at this address.",
            410 => "This page was removed.",
            500 => "The .htaccess rules lead in a circle.",
            _ => "This address can't be opened.",
        };
        let page = pages::message(crate::http::reason(status), text);
        exchange.send(status, HTML, &self.with_reload(page.into_bytes(), true))
    }

    fn reload_tag(&self) -> Option<Vec<u8>> {
        let version = self.site.watcher.as_ref()?.version();
        Some(format!("<script src=\"{OWN}live.js?v={version}\"></script>").into_bytes())
    }

    fn with_reload(&self, mut content: Vec<u8>, whole: bool) -> Vec<u8> {
        if let Some(tag) = self.reload_tag().filter(|_| whole) {
            let lower = content.to_ascii_lowercase();
            let at = lower.windows(7).rposition(|w| w == b"</body>").unwrap_or(content.len());
            content.splice(at..at, tag);
        }
        content
    }

    /// Tells a whole page from a piece of HTML that a script fetches.
    fn is_whole_page(&self, content: &[u8]) -> bool {
        if content.starts_with(b"\xff\xfe") || content.starts_with(b"\xfe\xff") {
            return false; // UTF-16, where the added tag would be unreadable.
        }
        if let Some(purpose) = self.request.header("Sec-Fetch-Dest") {
            return purpose == "document";
        }
        let start = content[..content.len().min(4096)].to_ascii_lowercase();
        [&b"<!doctype html"[..], b"<html"].iter().any(|m| start.windows(m.len()).any(|w| w == *m))
    }
}

/// Finds the element that React, Vue and Vite projects draw the app into.
fn draws_app(index: &Path) -> bool {
    static PATTERN: OnceLock<Option<Regex>> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| Regex::new(r#"(?i)<div[^>]*\sid=["']?(root|app)["'\s>]"#).ok());
    let mut content = Vec::new();
    let read = File::open(index).and_then(|f| f.take(256 * 1024).read_to_end(&mut content));
    let text = String::from_utf8_lossy(&content);
    read.is_ok() && pattern.as_ref().is_some_and(|p| p.is_match(&text).unwrap_or(false))
}

/// Lists a folder: folders first, then files, by name.
pub fn list(folder: &Path, download: &str, show_hidden: bool) -> io::Result<Vec<Row>> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir(folder)?.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Follows links. A broken one is left out.
        let Ok(info) = std::fs::metadata(entry.path()) else {
            continue;
        };
        if (name.starts_with('.') && !show_hidden) || is_unsafe(&name) {
            continue;
        }
        let link = format!("./{}", text::encode_component(&name));
        found.push((
            info.is_file(),
            name.to_lowercase(),
            if info.is_dir() {
                Row { name: format!("{name}/"), link: link + "/", note: String::new(), action: None }
            } else {
                let action = (!download.is_empty()).then(|| ("Download".into(), format!("{link}{download}")));
                Row { name, link, note: text::readable_size(info.len()), action }
            },
        ));
    }
    found.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    Ok(found.into_iter().map(|f| f.2).collect())
}

/// Reads "bytes=0-99". Browsers ask for ranges to skip through video.
/// Ok(None) means the whole file, and Err means outside it.
fn parse_range(range: Option<&str>, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some((first, last)) = range.and_then(|r| r.trim().strip_prefix("bytes=")?.split_once('-')) else {
        return Ok(None);
    };
    let number = |text: &str| text.parse::<u64>().ok();
    let (start, end) = match (first, last) {
        ("", last) => match number(last) {
            Some(count) => (size.saturating_sub(count), size),
            None => return Ok(None),
        },
        (first, "") => match number(first) {
            Some(start) => (start, size),
            None => return Ok(None),
        },
        (first, last) => match (number(first), number(last)) {
            (Some(start), Some(last)) if start <= last => (start, size.min(last.saturating_add(1))),
            _ => return Ok(None),
        },
    };
    if start < end {
        Ok(Some((start, end)))
    } else {
        Err(())
    }
}

pub fn send_file(
    exchange: &mut Exchange,
    file: &mut File,
    size: u64,
    kind: &str,
    range: Option<&str>,
    status: u16,
    extra: &[(&str, &str)],
) -> io::Result<()> {
    let mut headers = vec![("Content-Type", kind), ("Accept-Ranges", "bytes")];
    headers.extend_from_slice(extra);
    let part;
    let (status, start, end) = match parse_range(range, size) {
        Err(()) => {
            part = format!("bytes */{size}");
            headers.push(("Content-Range", &part));
            return exchange.start(416, &headers, Some(0));
        }
        Ok(None) => (status, 0, size),
        Ok(Some((start, end))) => {
            part = format!("bytes {start}-{}/{size}", end - 1);
            headers.push(("Content-Range", &part));
            (206, start, end)
        }
    };
    exchange.start(status, &headers, Some(end - start))?;
    if exchange.is_head() {
        return Ok(());
    }
    file.seek(SeekFrom::Start(start))?;
    let mut source = file.take(end - start);
    let mut buffer = vec![0u8; 256 * 1024];
    loop {
        let count = source.read(&mut buffer)?;
        if count == 0 {
            return Ok(());
        }
        exchange.write_body(&buffer[..count])?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_ranges() {
        assert_eq!(parse_range(None, 10), Ok(None));
        assert_eq!(parse_range(Some("bytes=0-3"), 10), Ok(Some((0, 4))));
        assert_eq!(parse_range(Some("bytes=5-"), 10), Ok(Some((5, 10))));
        assert_eq!(parse_range(Some("bytes=-3"), 10), Ok(Some((7, 10))));
        assert_eq!(parse_range(Some("bytes=5-99"), 10), Ok(Some((5, 10))));
        assert_eq!(parse_range(Some("bytes=10-"), 10), Err(()));
        assert_eq!(parse_range(Some("bytes=0-1,3-4"), 10), Ok(None));
        assert_eq!(parse_range(Some("bytes=-"), 10), Ok(None));
    }

    #[test]
    fn refuses_addresses_that_windows_reads_differently() {
        for bad in ["/../a", "/a/..", "/a\\b", "/index.php.", "/index.php ", "/a.php::$DATA", "/C:/x", "/a\0"]
        {
            assert!(is_unsafe(bad), "{bad:?}");
        }
        for good in ["/", "/a b/c.d", "/é", "/.well-known/x", "/a..b"] {
            assert!(!is_unsafe(good), "{good:?}");
        }
        assert!(is_hidden("/a/.env") && is_hidden("/.git/config") && !is_hidden("/.well-known/a"));
    }
}
