//! RightHost: right-click any folder for a live localhost URL, or share files
//! with your phone.

mod find_php;
mod htaccess;
mod http;
mod hub;
#[cfg(windows)]
mod install;
mod mime;
mod pages;
mod php;
mod site;
mod system;
mod text;
mod watch;

use http::Access;
use std::collections::HashSet;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// The release workflow sets the version. Other builds say what they are.
pub const VERSION: &str = match option_env!("RIGHTHOST_VERSION") {
    Some(version) => version,
    None => "development build",
};
const SITE_PORT: u16 = 8000;
const HUB_PORT: u16 = 8765;
const HELP: &str = "\
RightHost serves a folder on localhost with live reload, and shares files with
your phone. Run it with no options to add it to the right-click menu.

Usage:
  righthost <folder or page>          open it with a local server
  righthost --share <file or folder>  share it with a phone on your Wi-Fi

Options:
  --port <number>      use exactly this port
  --address <address>  this computer's Wi-Fi address, if the wrong one is found
  --php <file>         the php-cgi program to use
  --spa                answer every unknown page with index.html
  --no-reload          don't refresh pages after a save
  --no-browser         don't open the browser
  --install            add RightHost to the right-click menu
  --uninstall          remove RightHost
  --version            show the version
";

// --- Log --------------------------------------------------------------------

/// Prints from a separate thread. Selecting text in a Windows console pauses
/// its output, and the server must keep answering while that happens.
pub fn log(line: &str) {
    static LINES: OnceLock<Mutex<Sender<String>>> = OnceLock::new();
    let sender = LINES.get_or_init(|| {
        let (sender, lines) = channel::<String>();
        std::thread::spawn(move || {
            for line in lines {
                let _ = writeln!(std::io::stdout(), "{line}");
            }
        });
        Mutex::new(sender)
    });
    let _ = sender.lock().unwrap_or_else(|e| e.into_inner()).send(text::printable(line));
}

pub fn log_once(line: &str) {
    static SEEN: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    let seen = SEEN.get_or_init(Default::default);
    if seen.lock().unwrap_or_else(|e| e.into_inner()).insert(line.to_owned()) {
        log(line);
    }
}

pub fn without_key(target: &str) -> String {
    match target.split_once("key=") {
        Some((before, after)) if before.ends_with(['?', '&']) => {
            let rest = after.find('&').map_or("", |i| &after[i..]);
            format!("{before}key=...{rest}")
        }
        _ => target.to_owned(),
    }
}

// --- Options ----------------------------------------------------------------

#[derive(Default, Debug)]
struct Args {
    target: Option<PathBuf>,
    share: bool,
    port: Option<u16>,
    address: Option<IpAddr>,
    php: Option<PathBuf>,
    spa: bool,
    no_reload: bool,
    no_browser: bool,
    action: Option<&'static str>,
}

fn read_args(given: impl Iterator<Item = std::ffi::OsString>) -> Result<Args, String> {
    let mut args = Args::default();
    let mut given = given;
    let mut only_paths = false;
    while let Some(word) = given.next() {
        let text = word.to_string_lossy().into_owned();
        if only_paths || !text.starts_with("--") {
            if args.target.replace(word.into()).is_some() {
                return Err("Give one file or folder at a time.".into());
            }
            continue;
        }
        let mut value = || given.next().ok_or_else(|| format!("{text} needs a value."));
        match text.as_str() {
            "--" => only_paths = true,
            "--share" => args.share = true,
            "--port" => {
                let port = value()?.to_string_lossy().parse().ok().filter(|p| *p > 0);
                args.port = Some(port.ok_or("The port must be a number from 1 to 65535.")?);
            }
            "--address" => {
                let ip: Option<Ipv4Addr> = value()?.to_string_lossy().parse().ok();
                args.address = Some(ip.ok_or("The address must look like 192.168.1.20.")?.into());
            }
            "--php" => args.php = Some(value()?.into()),
            "--spa" => args.spa = true,
            "--no-reload" => args.no_reload = true,
            "--no-browser" => args.no_browser = true,
            "--install" => args.action = Some("install"),
            "--uninstall" => args.action = Some("uninstall"),
            "--version" => args.action = Some("version"),
            "--help" => args.action = Some("help"),
            _ => return Err(format!("{text} is not an option. Use --help to see them all.")),
        }
    }
    Ok(args)
}

/// Makes the path full and removes the dot that the menu adds to folders.
fn full_path(target: &Path) -> Result<PathBuf, String> {
    let full = std::path::absolute(target).map_err(|e| format!("This can't be opened: {e}"))?;
    let full = system::plain(full.components().collect());
    full.metadata().map_err(|e| format!("{} can't be opened: {e}", full.display()))?;
    Ok(full)
}

// --- Servers ----------------------------------------------------------------

fn start(listeners: Vec<TcpListener>, handler: Arc<dyn http::Handler>) {
    for listener in listeners {
        let handler = handler.clone();
        std::thread::spawn(move || http::serve(listener, handler));
    }
}

fn site_options(args: &Args) -> Result<site::Options, String> {
    let php = args.php.as_deref().map(full_path).transpose()?;
    Ok(site::Options { single_page_app: args.spa, reload: !args.no_reload, php })
}

/// Starts a website and returns its port and folder.
fn start_site(
    folder: &Path,
    port: Option<u16>,
    network: Option<IpAddr>,
    key: &str,
    options: &site::Options,
) -> Result<(u16, PathBuf), String> {
    let (listeners, port) = http::listen(port, SITE_PORT, network).map_err(|e| {
        format!("The server can't use {}: {e}", port.map_or("a port".into(), |p| format!("port {p}")))
    })?;
    let access = Access { port, network, key: key.to_owned() };
    let site = site::Site::new(folder, access, options)?;
    let root = site.root().to_owned();
    start(listeners, Arc::new(site));
    Ok((port, root))
}

fn has_php(target: &Path) -> bool {
    let is_page = mime::extension(target) == "php";
    is_page || ["index.php", "public/index.php"].iter().any(|page| target.join(page).is_file())
}

fn wait_forever() -> ! {
    loop {
        std::thread::park();
    }
}

fn open_site(args: &Args, target: &Path) -> Result<(), String> {
    let (folder, page) = if target.is_dir() {
        (target, String::new())
    } else {
        let folder = target.parent().ok_or("This page has no folder.")?;
        let name = target.file_name().unwrap_or_default().to_string_lossy();
        (folder, text::encode_path(&name))
    };
    std::fs::read_dir(folder).map_err(|e| format!("{} can't be read: {e}", folder.display()))?;
    let options = site_options(args)?;
    if options.php.is_none() && has_php(target) && find_php::find().is_none() {
        find_php::offer();
    }
    let (port, root) = start_site(folder, args.port, None, "", &options)?;
    let link = format!("http://localhost:{port}/{page}");
    system::set_title(&format!("localhost:{port} - {}", folder.display()));
    log(&format!("Serving  {}", root.display()));
    log(&format!("URL      {link}"));
    log("To stop, close this window or press Ctrl+C.");
    if !args.no_browser && !system::open(&link) {
        log("Open the URL above in your browser.");
    }
    wait_forever()
}

/// Shares through the RightHost window that is already sharing, or becomes
/// that window. Its lock is released by the system when it closes.
fn share(args: &Args, target: &Path) -> Result<(), String> {
    let folder = system::data_folder()?;
    let problem = |e: std::io::Error| format!("RightHost can't use its folder: {e}");
    std::fs::create_dir_all(&folder).map_err(problem)?;
    let state = folder.join("sharing.txt");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(folder.join("sharing.lock"))
        .map_err(problem)?;
    // Several files can be shared with one click, and each starts RightHost.
    let patience = Instant::now() + Duration::from_secs(15);
    while lock.try_lock().is_err() {
        let text = std::fs::read_to_string(&state).unwrap_or_default();
        let mut lines = text.lines();
        let port = lines.next().and_then(|p| p.parse().ok());
        if let (Some(port), Some(token)) = (port, lines.next()) {
            if let Ok(answer) = hub::hand_over(port, token, target) {
                return answer.map(|()| println!("Added to what you are sharing."));
            }
        }
        if Instant::now() > patience {
            return Err("Another RightHost window doesn't answer. Close it, then try again.".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }

    let ip = args.address.map_or_else(system::network_address, Ok)?;
    let (listeners, port) = http::listen(args.port, HUB_PORT, Some(ip))
        .map_err(|e| format!("Sharing can't start on {ip}: {e}"))?;
    let options = site_options(args)?;
    let token = text::random_key()?;
    let access = Access { port, network: Some(ip), key: text::random_key()? };
    let site = move |folder: &Path, page: &str| {
        let key = text::random_key()?;
        let (port, _) = start_site(folder, None, Some(ip), &key, &options)?;
        Ok((format!("http://{ip}:{port}{page}?key={key}"), format!("http://localhost:{port}{page}")))
    };
    let inbox = system::downloads_folder()?.join("RightHost");
    let hub = Arc::new(hub::Hub::new(access, token.clone(), inbox, system::home_folder(), Box::new(site)));
    hub.add(target)?;
    start(listeners, hub.clone());
    write_private(&state, &format!("{port}\n{token}\n")).map_err(problem)?;
    system::set_title("Sharing with your phone - RightHost");
    log(&format!("Phone  {}", hub.phone_link()));
    log(&format!("Here   {}", hub.local_link()));
    log("To stop sharing, close this window or press Ctrl+C.");
    if !args.no_browser && !system::open(&hub.local_link()) {
        log("Open the second address in your browser to see the QR code.");
    }
    wait_forever()
}

/// Writes a file that only this user can read. On Windows, the user's own
/// app data folder already has that limit.
fn write_private(path: &Path, content: &str) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(content.as_bytes())
}

// --- Start ------------------------------------------------------------------

#[cfg(windows)]
fn change_menu(action: &str) -> Result<(), String> {
    if action == "uninstall" {
        install::uninstall()?;
        println!("RightHost is removed.");
    } else {
        install::install()?;
        println!("RightHost is ready.\n");
        println!("Right-click a folder and choose:");
        println!("  Open with local server   to see it in your browser");
        println!("  Share with phone         to open it on your phone\n");
        println!("On Windows 11, choose \"Show more options\" first, or hold Shift as you");
        println!("right-click. You can delete the file that you downloaded.");
    }
    Ok(())
}

#[cfg(not(windows))]
fn change_menu(_action: &str) -> Result<(), String> {
    Err("The right-click menu needs Windows. Use --help to see what works here.".into())
}

fn run() -> Result<(), String> {
    let args = read_args(std::env::args_os().skip(1))?;
    match (args.action, &args.target) {
        (Some("version"), _) => println!("righthost {VERSION}"),
        (Some("help"), _) => print!("{HELP}"),
        (Some(action), _) => return change_menu(action),
        (None, Some(target)) => {
            let target = full_path(target)?;
            return if args.share { share(&args, &target) } else { open_site(&args, &target) };
        }
        (None, None) if cfg!(windows) && std::env::args_os().len() < 2 => return change_menu("install"),
        (None, None) => print!("{HELP}"),
    }
    Ok(())
}

fn main() {
    let changes_menu = std::env::args_os().skip(1).all(|a| a == "--install" || a == "--uninstall");
    let result = run();
    if let Err(why) = &result {
        eprintln!("{}", text::printable(why));
    }
    if (result.is_err() || changes_menu) && system::owns_window() {
        println!("\nPress Enter to close this window.");
        let _ = std::io::stdin().read_line(&mut String::new());
    }
    std::process::exit(i32::from(result.is_err()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(words: &[&str]) -> Result<Args, String> {
        read_args(words.iter().map(Into::into))
    }

    #[test]
    fn reads_options() {
        let found = args(&["--share", "--port", "9000", "C:\\a b\\."]).unwrap();
        assert!(found.share && found.port == Some(9000) && found.target.is_some());
        for bad in [
            &["--port", "0"][..],
            &["--port", "x"],
            &["--port"],
            &["--nope"],
            &["a", "b"],
            &["--address", "x"],
        ] {
            assert!(args(bad).is_err(), "{bad:?}");
        }
        assert_eq!(args(&["--", "--share"]).unwrap().target, Some("--share".into()));
    }

    #[test]
    fn hides_keys_in_the_log() {
        assert_eq!(without_key("/a?key=secret"), "/a?key=...");
        assert_eq!(without_key("/a?key=secret&b=1"), "/a?key=...&b=1");
        assert_eq!(without_key("/a?b=1"), "/a?b=1");
    }
}
