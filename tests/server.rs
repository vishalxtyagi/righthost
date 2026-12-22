//! Starts the real program and talks to it as a browser or a phone would.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("righthost-test-{}-{number}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Folder(path.canonicalize().unwrap())
    }

    fn write(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.0.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
        path
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Program {
    child: Child,
    lines: BufReader<std::process::ChildStdout>,
}

impl Drop for Program {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Program {
    fn start(home: &Folder, args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_righthost"))
            .arg("--no-browser")
            .args(args)
            .env("HOME", &home.0)
            .env("USERPROFILE", &home.0)
            .env("LOCALAPPDATA", &home.0)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap());
        Program { child, lines }
    }

    /// Reads the output until a line holds the text, and gives what follows.
    fn after(&mut self, text: &str) -> String {
        loop {
            let mut line = String::new();
            assert!(self.lines.read_line(&mut line).unwrap() > 0, "no line with {text}");
            if let Some((_, rest)) = line.split_once(text) {
                return rest.trim().to_owned();
            }
        }
    }
}

struct Answer {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Answer {
    fn header(&self, name: &str) -> Option<&str> {
        self.head.lines().find_map(|line| {
            let (n, value) = line.split_once(": ")?;
            n.eq_ignore_ascii_case(name).then_some(value)
        })
    }

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

#[track_caller]
fn ask(address: &str, request: &str, headers: &str, body: &[u8]) -> Answer {
    let mut stream = TcpStream::connect(address).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(40))).unwrap();
    let host = if headers.starts_with("Host:") { String::new() } else { format!("Host: {address}\r\n") };
    write!(stream, "{request} HTTP/1.1\r\n{host}{headers}\r\n").unwrap();
    stream.write_all(body).unwrap();
    let mut data = Vec::new();
    stream.read_to_end(&mut data).unwrap();
    let at = data.windows(4).position(|w| w == b"\r\n\r\n").expect("no answer");
    let head = String::from_utf8(data[..at].to_vec()).unwrap();
    let status = head.split(' ').nth(1).unwrap().parse().unwrap();
    Answer { status, head, body: data[at + 4..].to_vec() }
}

#[track_caller]
fn get(address: &str, path: &str) -> Answer {
    ask(address, &format!("GET {path}"), "", b"")
}

fn site(home: &Folder, folder: &Path, extra: &[&str]) -> (Program, String) {
    let mut args = vec![folder.to_str().unwrap()];
    args.extend(extra);
    let mut program = Program::start(home, &args);
    let link = program.after("URL      http://localhost:");
    let port = link.split('/').next().unwrap();
    (program, format!("127.0.0.1:{port}"))
}

/// This computer's address on its network, or None when it has none.
fn network() -> Option<String> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback()).then(|| ip.to_string())
}

#[test]
fn serves_a_website() {
    let (home, folder) = (Folder::new(), Folder::new());
    folder.write("index.html", "<!doctype html><body>home</body>");
    folder.write("a & b 100%/é.txt", "nested");
    folder.write("app.js", "export default 1");
    folder.write("about.html", "about");
    folder.write("video.mp4", b"0123456789");
    folder.write(".env", "secret");
    let (_program, address) = site(&home, &folder.0, &[]);

    let page = get(&address, "/");
    assert_eq!(page.status, 200);
    assert!(page.text().contains("home<script src=\"/__righthost__/live.js?v="));
    assert!(page.text().ends_with("</script></body>"));
    assert_eq!(page.header("Cache-Control"), Some("no-store"));
    assert_eq!(page.header("Content-Length").unwrap(), page.body.len().to_string());

    assert_eq!(get(&address, "/a%20&%20b%20100%25/%C3%A9.txt").text(), "nested");
    assert_eq!(get(&address, "/a%20&%20b%20100%25").header("Location"), Some("/a%20&%20b%20100%25/"));
    assert!(get(&address, "/a%20&%20b%20100%25/").text().contains("./%C3%A9.txt"));
    assert_eq!(get(&address, "/app.js").header("Content-Type"), Some("text/javascript"));
    assert_eq!(get(&address, "/about").text(), "about");
    assert_eq!(get(&address, "/nope").status, 404);
    assert_eq!(ask(&address, "HEAD /app.js", "", b"").body.len(), 0);
    assert_eq!(ask(&address, "POST /app.js", "Content-Length: 3\r\n", b"abc").status, 405);

    let part = ask(&address, "GET /video.mp4", "Range: bytes=2-4\r\n", b"");
    assert_eq!((part.status, part.text().as_str()), (206, "234"));
    assert_eq!(part.header("Content-Range"), Some("bytes 2-4/10"));
    assert_eq!(ask(&address, "GET /video.mp4", "Range: bytes=50-\r\n", b"").status, 416);

    // A piece of a page that a script asks for must arrive unchanged.
    let piece = ask(&address, "GET /", "Sec-Fetch-Dest: empty\r\n", b"");
    assert!(!piece.text().contains("live.js"));
}

#[test]
fn refuses_what_it_should() {
    let (home, outer) = (Folder::new(), Folder::new());
    outer.write("secret.txt", "secret");
    outer.write("site/a.txt", "a");
    let (_program, address) = site(&home, &outer.0.join("site"), &[]);

    for path in [
        "/../secret.txt",
        "/%2e%2e/secret.txt",
        "/..%2fsecret.txt",
        "/..%5csecret.txt",
        "/a.txt.",
        "/a.txt::$DATA",
        "/%00",
    ] {
        let answer = get(&address, path);
        assert_eq!(answer.status, 404, "{path}");
        assert!(!answer.text().contains("secret"), "{path}");
    }
    for host in ["evil.example", "evil.example:8000", "localhost:1", ""] {
        assert_eq!(ask(&address, "GET /", &format!("Host: {host}\r\n"), b"").status, 403, "{host}");
    }
    let port = address.split(':').nth(1).unwrap();
    assert_eq!(ask(&address, "GET /a.txt", &format!("Host: localhost:{port}\r\n"), b"").status, 200);
    assert_eq!(ask(&address, "POST /", "Transfer-Encoding: chunked\r\n", b"").status, 411);
    assert_eq!(ask(&address, "POST /", "Content-Length: 1\r\nContent-Length: 2\r\n", b"a").status, 400);
    assert_eq!(ask(&address, "GET http://evil.example/", "", b"").status, 400);
    assert_eq!(ask(&address, "GET /", &format!("X: {}\r\n", "a".repeat(80_000)), b"").status, 431);

    // The ordinary server is not reachable from the network.
    if let Some(ip) = network() {
        assert!(TcpStream::connect(format!("{ip}:{port}")).is_err());
    }
}

#[test]
fn opens_app_routes_but_not_missing_files() {
    let (home, folder) = (Folder::new(), Folder::new());
    folder.write("index.html", "<!doctype html><div id=\"root\"></div>");
    let (_program, address) = site(&home, &folder.0, &["--no-reload"]);
    let page = ask(&address, "GET /settings/profile", "Accept: text/html\r\n", b"");
    assert_eq!((page.status, page.text().contains("root")), (200, true));
    assert_eq!(ask(&address, "GET /missing.js", "Accept: text/html\r\n", b"").status, 404);
    assert_eq!(ask(&address, "GET /api/users", "Accept: application/json\r\n", b"").status, 404);

    let plain = Folder::new();
    plain.write("index.html", "<!doctype html><p>plain</p>");
    let (_program, address) = site(&home, &plain.0, &[]);
    assert_eq!(ask(&address, "GET /settings", "Accept: text/html\r\n", b"").status, 404);
}

#[test]
fn opens_one_page_and_finds_its_port() {
    let (home, folder) = (Folder::new(), Folder::new());
    let page = folder.write("my page.html", "<html>mine");
    let mut first = Program::start(&home, &[page.to_str().unwrap()]);
    let mut second = Program::start(&home, &[page.to_str().unwrap()]);
    let links = [first.after("URL"), second.after("URL")];
    assert_ne!(links[0], links[1]);
    for link in links {
        let (address, path) = link.strip_prefix("http://localhost:").unwrap().split_once('/').unwrap();
        assert_eq!(path, "my%20page.html");
        assert!(get(&format!("127.0.0.1:{address}"), &format!("/{path}")).text().contains("mine"));
    }
}

#[test]
fn never_shows_php_source_without_php() {
    let (home, folder) = (Folder::new(), Folder::new());
    folder.write("index.php", "<?php $password = 'hunter2';");
    let nothing = folder.write("not-php", "");
    let (_program, address) = site(&home, &folder.0, &["--php", nothing.to_str().unwrap()]);
    for path in ["/", "/index.php", "/INDEX.PHP", "/index.php.", "/index.php/x"] {
        assert!(!get(&address, path).text().contains("hunter2"), "{path}");
    }
}

fn next_event(reader: &mut impl BufRead) -> String {
    loop {
        let mut line = String::new();
        assert!(reader.read_line(&mut line).unwrap() > 0);
        if let Some(data) = line.strip_prefix("data: ") {
            return data.trim().to_owned();
        }
    }
}

#[test]
fn reloads_after_a_save() {
    let (home, folder) = (Folder::new(), Folder::new());
    folder.write("index.html", "<!doctype html>1");
    folder.write("style.css", "a{}");
    let (_program, address) = site(&home, &folder.0, &[]);
    let page = get(&address, "/").text();
    let version = page.split("live.js?v=").nth(1).unwrap().split('"').next().unwrap().to_owned();

    let mut stream = TcpStream::connect(&address).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(8))).unwrap();
    write!(stream, "GET /__righthost__/events?v={version} HTTP/1.1\r\nHost: {address}\r\n\r\n").unwrap();
    let mut events = BufReader::new(stream);
    std::thread::sleep(Duration::from_millis(500));

    let started = Instant::now();
    folder.write("style.css", "a{color:red}");
    assert!(next_event(&mut events).ends_with("\"css\": true}"));
    assert!(started.elapsed() < Duration::from_secs(2), "took {:?}", started.elapsed());
    folder.write("index.html", "<!doctype html>22");
    assert!(next_event(&mut events).ends_with("\"css\": false}"));
    folder.write("new.txt", "x");
    assert!(next_event(&mut events).ends_with("\"css\": false}"));

    // A page that comes back with an old version hears about it at once.
    let mut stream = TcpStream::connect(&address).unwrap();
    write!(stream, "GET /__righthost__/events?v={version} HTTP/1.1\r\nHost: {address}\r\n\r\n").unwrap();
    assert!(next_event(&mut BufReader::new(stream)).ends_with("\"css\": false}"));
}

/// Opens the link from the QR code and gives the address and the cookie.
fn scan(link: &str) -> (String, String) {
    let (address, path) = link.strip_prefix("http://").unwrap().split_once('/').unwrap();
    let answer = get(address, &format!("/{path}"));
    assert_eq!(answer.status, 303);
    assert!(!answer.header("Location").unwrap().contains("key="));
    let cookie = answer.header("Set-Cookie").unwrap();
    assert!(cookie.contains("HttpOnly"));
    (address.to_owned(), format!("Cookie: {}\r\n", cookie.split(';').next().unwrap()))
}

#[test]
fn shares_files_both_ways() {
    let Some(_) = network() else {
        return eprintln!("skipped: no network");
    };
    let (home, folder) = (Folder::new(), Folder::new());
    let file = folder.write("report é.pdf", "pdf!");
    folder.write("beside.txt", "not shared");
    let mut program = Program::start(&home, &["--share", file.to_str().unwrap()]);
    let link = program.after("Phone  ");
    let (phone, cookie) = scan(&link);
    let from_phone =
        |request: &str, headers: &str, body: &[u8]| ask(&phone, request, &format!("{cookie}{headers}"), body);

    // Without the key, nothing opens.
    for path in ["/", "/i/1", "/__righthost__/lists", "/?key=", "/?key=wrong"] {
        assert_eq!(get(&phone, path).status, 403, "{path}");
    }
    let refused =
        ask(&phone, "PUT /__righthost__/send?name=x", "X-RightHost: 1\r\nContent-Length: 1\r\n", b"x");
    assert_eq!(refused.status, 403);

    let page = from_phone("GET /", "", b"").text();
    assert!(page.contains("report é.pdf") && page.contains("Choose files") && !page.contains("<svg"));
    let download = from_phone("GET /i/1?download=1", "", b"");
    assert_eq!(download.text(), "pdf!");
    assert_eq!(
        download.header("Content-Disposition"),
        Some("attachment; filename*=UTF-8''report%20%C3%A9.pdf")
    );
    for path in ["/i/1/", "/i/1/../beside.txt", "/i/1/beside.txt", "/i/2", "/beside.txt"] {
        assert_eq!(from_phone(&format!("GET {path}"), "", b"").status, 404, "{path}");
    }

    // Files from the phone are saved apart, and never replace each other.
    let content = vec![7u8; 3_000_000];
    for expected in ["photo.jpg", "photo (2).jpg"] {
        let head = format!("X-RightHost: 1\r\nContent-Length: {}\r\n", content.len());
        let sent = from_phone("PUT /__righthost__/send?name=..%2F..%2Fphoto.jpg", &head, &content);
        assert_eq!((sent.status, sent.text().as_str()), (201, expected));
        assert_eq!(std::fs::read(home.0.join("Downloads/RightHost").join(expected)).unwrap(), content);
    }
    // Another website can't add the header, so it can't send files.
    assert_eq!(from_phone("PUT /__righthost__/send?name=x", "Content-Length: 1\r\n", b"x").status, 404);

    // Only this user's own right-click menu can add something to share.
    let port = phone.split(':').nth(1).unwrap();
    let here = format!("127.0.0.1:{port}");
    let add = "X-RightHost-Token: wrong\r\nContent-Length: 4\r\n";
    assert_eq!(ask(&here, "POST /__righthost__/add", add, b"/etc").status, 403);
    assert_eq!(from_phone("POST /__righthost__/add", add, b"/etc").status, 404);

    // A second share joins the first, and the page on this computer has the code.
    folder.write("photos/a.txt", "in a folder");
    folder.write("photos/.hidden", "hidden");
    folder.write("photos/page.svg", "<svg/>");
    #[cfg(unix)]
    std::os::unix::fs::symlink(folder.0.join("beside.txt"), folder.0.join("photos/out.txt")).unwrap();
    let mut second = Program::start(&home, &["--share", folder.0.join("photos").to_str().unwrap()]);
    second.after("Added to what you are sharing.");
    assert!(second.child.wait().unwrap().success());
    assert!(get(&here, "/").text().contains("<svg class=\"qr\""));
    assert!(from_phone("GET /__righthost__/lists", "", b"").text().contains("photos"));
    let list = from_phone("GET /i/2/", "", b"").text();
    assert!(list.contains("a.txt") && !list.contains(".hidden"));
    assert_eq!(from_phone("GET /i/2/a.txt", "", b"").text(), "in a folder");
    assert_eq!(from_phone("GET /i/2/page.svg", "", b"").header("Content-Security-Policy"), Some("sandbox"));
    for path in ["/i/2/.hidden", "/i/2/%2e%2e/beside.txt", "/i/2/out.txt"] {
        assert_eq!(from_phone(&format!("GET {path}"), "", b"").status, 404, "{path}");
    }

    // The whole user folder is refused, with the reason.
    let refused = Command::new(env!("CARGO_BIN_EXE_righthost"))
        .args(["--share", home.0.to_str().unwrap()])
        .env("HOME", &home.0)
        .env("USERPROFILE", &home.0)
        .env("LOCALAPPDATA", &home.0)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("can't be shared"));
}

#[test]
fn shares_many_files_picked_at_once() {
    let Some(_) = network() else {
        return eprintln!("skipped: no network");
    };
    let (home, folder) = (Folder::new(), Folder::new());
    let mut programs: Vec<Program> = (0..12)
        .map(|i| {
            let file = folder.write(&format!("file-{i}.txt"), i.to_string());
            Program::start(&home, &["--share", file.to_str().unwrap()])
        })
        .collect();
    let until = Instant::now() + Duration::from_secs(12);
    while programs.iter_mut().filter_map(|p| p.child.try_wait().unwrap()).count() < 11 {
        assert!(Instant::now() < until, "some shares never joined");
        std::thread::sleep(Duration::from_millis(50));
    }
    let at = programs.iter_mut().position(|p| p.child.try_wait().unwrap().is_none()).unwrap();
    let main = &mut programs[at];
    let (phone, cookie) = scan(&main.after("Phone  "));
    let page = ask(&phone, "GET /", &cookie, b"").text();
    for i in 0..12 {
        assert!(page.contains(&format!("file-{i}.txt")), "file-{i}.txt is missing");
    }
}

#[test]
fn shares_a_website() {
    let Some(_) = network() else {
        return eprintln!("skipped: no network");
    };
    let (home, folder) = (Folder::new(), Folder::new());
    let page = folder.write("index.html", "<!doctype html>mobile");
    folder.write(".env", "secret");
    folder.write("logo.png", "png");
    let mut program = Program::start(&home, &["--share", page.to_str().unwrap()]);
    let (phone, cookie) = scan(&program.after("Phone  "));
    let list = ask(&phone, "GET /", &cookie, b"").text();
    let link = list.split("href=\"http://").nth(1).unwrap().split('"').next().unwrap();
    let (address, cookie) = scan(&format!("http://{link}"));
    assert!(ask(&address, "GET /index.html", &cookie, b"").text().contains("mobile"));
    assert_eq!(ask(&address, "GET /logo.png", &cookie, b"").text(), "png");
    assert_eq!(ask(&address, "GET /.env", &cookie, b"").status, 404);
    assert_eq!(get(&address, "/index.html").status, 403);
}

#[test]
fn stays_off_the_port_of_another_server() {
    // Apache and nginx listen on every address, not only on this computer's.
    for every_address in ["0.0.0.0", "::"] {
        let (home, folder) = (Folder::new(), Folder::new());
        folder.write("index.html", "<!doctype html>ours");
        let other = (8000..8100).find_map(|port| TcpListener::bind((every_address, port)).ok());
        let Some(other) = other else { continue };
        let taken = other.local_addr().unwrap().port();
        let (_program, address) = site(&home, &folder.0, &[]);
        assert_ne!(address, format!("127.0.0.1:{taken}"), "shared a port with {every_address}");
        assert!(get(&address, "/").text().contains("ours"));

        // Asked for that very port, it says why it can't use it.
        let refused = Command::new(env!("CARGO_BIN_EXE_righthost"))
            .args(["--no-browser", "--port", &taken.to_string(), folder.0.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("another server is using it"));
    }
}

#[test]
fn runs_php_pages() {
    let (home, folder) = (Folder::new(), Folder::new());
    folder.write(
        "index.php",
        "<!doctype html><?php echo 'sum ', 20 + 22, ' ', $_GET['q'] ?? '', ' ', $_SERVER['SCRIPT_NAME'], ' ',
         basename($_SERVER['SCRIPT_FILENAME']), ' ', extension_loaded('mbstring') ? 'mb' : 'no-mb';",
    );
    folder.write("form.php", "<?php echo strlen(file_get_contents('php://input')), json_encode($_POST);");
    folder.write("a b/é.php", "<?php echo 'deep';");
    let (_program, address) = site(&home, &folder.0, &[]);
    let page = get(&address, "/?q=a%26b");
    // GitHub's Windows machines have PHP, so there this must not be skipped.
    if page.text().contains("needs PHP") && !(cfg!(windows) && std::env::var_os("CI").is_some()) {
        return eprintln!("skipped: no PHP");
    }
    assert_eq!(page.status, 200, "{}", page.text());
    assert!(page.text().contains("sum 42 a&b /index.php index.php"), "{}", page.text());
    assert!(page.text().contains("live.js"));
    assert!(!cfg!(windows) || page.text().contains(" mb"), "{}", page.text());
    assert_eq!(get(&address, "/a%20b/%C3%A9.php").text(), "deep");
    let form = "Content-Type: application/x-www-form-urlencoded\r\nContent-Length: 7\r\n";
    assert_eq!(ask(&address, "POST /form.php", form, b"a=1&b=2").text(), "7{\"a\":\"1\",\"b\":\"2\"}");
    // Unknown addresses go to index.php, as with PHP's own test server.
    assert!(get(&address, "/products/5").text().contains("sum 42"));
}
