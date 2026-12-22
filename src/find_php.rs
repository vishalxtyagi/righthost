//! Finds the PHP that is already on this computer, or helps to install it.

use std::path::{Path, PathBuf};

const PROGRAM: &str = if cfg!(windows) { "php-cgi.exe" } else { "php-cgi" };

/// Looks in the PATH first, then in every program that Windows lists as
/// installed. XAMPP, Laragon, WampServer and winget are found that way, on any
/// drive and in any folder.
pub fn find() -> Option<PathBuf> {
    search_path().iter().find_map(|folder| beside_php(folder)).or_else(installed)
}

/// The folders in the PATH. Only full paths count, so a program inside the
/// served folder never runs by mistake.
fn search_path() -> Vec<PathBuf> {
    let current = std::env::var_os("PATH").unwrap_or_default();
    let mut folders: Vec<PathBuf> = std::env::split_paths(&current).collect();
    #[cfg(windows)]
    folders.extend(windows::saved_path());
    folders.retain(|f| f.is_absolute());
    folders
}

fn beside_php(folder: &Path) -> Option<PathBuf> {
    let direct = folder.join(PROGRAM);
    if direct.is_file() {
        return Some(direct);
    }
    // Some installers put only a link to php in the PATH.
    let link = folder.join(if cfg!(windows) { "php.exe" } else { "php" });
    let real = link.canonicalize().ok()?.with_file_name(PROGRAM);
    real.is_file().then(|| crate::system::plain(real))
}

/// Looks through one installed program. Server packages keep PHP in "php", or
/// one folder for each version in "bin\php".
#[cfg_attr(not(windows), allow(dead_code))]
fn inside(program: &Path) -> Option<PathBuf> {
    let versions = std::fs::read_dir(program.join("bin").join("php")).into_iter().flatten().flatten();
    let mut versions: Vec<PathBuf> = versions.map(|e| e.path()).collect();
    versions
        .sort_by_key(|p| std::cmp::Reverse(numbers(&p.file_name().unwrap_or_default().to_string_lossy())));
    let places = [program.to_owned(), program.join("php")].into_iter().chain(versions);
    places.map(|p| p.join(PROGRAM)).find(|p| p.is_file())
}

fn numbers(text: &str) -> Vec<u32> {
    text.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect()
}

#[cfg(not(windows))]
fn installed() -> Option<PathBuf> {
    None
}

#[cfg(windows)]
use windows::installed;

#[cfg(windows)]
mod windows {
    use super::{inside, PathBuf};
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE};
    use winreg::RegKey;

    /// The PATH as Windows has it now. Explorer passes on an older copy until
    /// the next sign-in, so a PHP installed a minute ago is missing there.
    pub fn saved_path() -> Vec<PathBuf> {
        let machine = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
        let places = [(HKEY_CURRENT_USER, "Environment"), (HKEY_LOCAL_MACHINE, machine)];
        let mut found = Vec::new();
        for (root, place) in places {
            let value = RegKey::predef(root).open_subkey(place).and_then(|k| k.get_value("Path"));
            let text: String = value.unwrap_or_default();
            found.extend(std::env::split_paths(&expand(&text)));
        }
        found
    }

    /// Fills in names such as %LOCALAPPDATA%.
    fn expand(text: &str) -> String {
        let mut out = String::new();
        for (i, part) in text.split('%').enumerate() {
            match (i % 2, std::env::var(part)) {
                (1, Ok(value)) => out.push_str(&value),
                _ => out.push_str(part),
            }
        }
        out
    }

    /// Asks Windows where each installed program is, as Settings does.
    pub fn installed() -> Option<PathBuf> {
        let list = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
        let list_32_bit = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall";
        let places =
            [(HKEY_CURRENT_USER, list), (HKEY_LOCAL_MACHINE, list), (HKEY_LOCAL_MACHINE, list_32_bit)];
        places.into_iter().find_map(|(root, place)| {
            let list = RegKey::predef(root).open_subkey(place).ok()?;
            let folders =
                list.enum_keys().flatten().filter_map(|name| folder_of(&list.open_subkey(name).ok()?));
            folders.into_iter().find_map(|folder| inside(&folder))
        })
    }

    /// Not every program says where it is, but its uninstaller is there too.
    fn folder_of(program: &RegKey) -> Option<PathBuf> {
        let read = |name: &str| program.get_value::<String, _>(name).unwrap_or_default();
        let stated = PathBuf::from(read("InstallLocation").trim().trim_matches('"'));
        if stated.is_absolute() {
            return Some(stated);
        }
        let command = read("UninstallString");
        let file = match command.strip_prefix('"') {
            Some(rest) => rest.split('"').next()?,
            None => &command[..command.to_ascii_lowercase().find(".exe")? + 4],
        };
        let folder = PathBuf::from(file).parent()?.to_owned();
        folder.is_absolute().then_some(folder)
    }
}

/// Offers to install PHP with winget, which is part of Windows. Returns when
/// the user is done, whatever they chose.
#[cfg(windows)]
pub fn offer() {
    use std::io::{IsTerminal, Write};
    use std::process::Command;

    let Some(winget) = search_path().into_iter().map(|f| f.join("winget.exe")).find(|f| f.exists()) else {
        return;
    };
    if !std::io::stdin().is_terminal() {
        return;
    }
    print!("This folder has PHP pages, but PHP isn't installed.\nType y to install it now, or press Enter to go on without it: ");
    let _ = std::io::stdout().flush();
    let mut answer = String::new();
    let _ = std::io::stdin().read_line(&mut answer);
    if !answer.trim().eq_ignore_ascii_case("y") {
        return;
    }
    let search = Command::new(&winget).args(["search", "--id", "PHP.PHP", "--source", "winget"]).output();
    let newest = search.ok().and_then(|s| newest_package(&String::from_utf8_lossy(&s.stdout)));
    let Some(package) = newest else {
        println!("Windows couldn't reach its app catalogue. Try again later.\n");
        return;
    };
    // winget shows what it installs, and any question of its own.
    let done =
        Command::new(&winget).args(["install", "--id", &package, "--exact", "--source", "winget"]).status();
    if !done.is_ok_and(|s| s.success()) {
        println!("PHP was not installed.\n");
    }
}

#[cfg(not(windows))]
pub fn offer() {}

/// Picks the newest version from winget's list, such as PHP.PHP.8.4.
#[cfg_attr(not(windows), allow(dead_code))]
fn newest_package(list: &str) -> Option<String> {
    list.split_whitespace()
        .filter(|word| {
            let version = word.strip_prefix("PHP.PHP.").unwrap_or("");
            version.split('.').count() == 2 && version.split('.').all(|n| n.parse::<u32>().is_ok())
        })
        .max_by_key(|word| numbers(word))
        .map(str::to_owned)
}

/// Settings for a PHP that has no php.ini yet, as after a fresh install. It
/// would run without the database and text functions that most sites need.
pub fn settings(program: &Path) -> Vec<String> {
    let Some(folder) = program.parent().filter(|_| cfg!(windows)) else {
        return Vec::new();
    };
    let modules = folder.join("ext");
    if folder.join("php.ini").exists() || std::env::var_os("PHPRC").is_some() || !modules.is_dir() {
        return Vec::new();
    }
    // The order matters: exif needs mbstring.
    let common = [
        "curl",
        "fileinfo",
        "gd",
        "intl",
        "mbstring",
        "exif",
        "mysqli",
        "openssl",
        "pdo_mysql",
        "pdo_sqlite",
        "sqlite3",
        "zip",
    ];
    let mut out = vec!["-d".to_owned(), format!("extension_dir={}", modules.display())];
    for name in common.iter().filter(|n| modules.join(format!("php_{n}.dll")).is_file()) {
        out.extend(["-d".to_owned(), format!("extension={name}")]);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_newest_package() {
        let list = "Name        Id              Version\n---\nPHP 8.3     PHP.PHP.8.3     8.3.29\n\
                    PHP 8.10    PHP.PHP.8.10    8.10.1\nPHP NTS     PHP.PHP.NTS.8.11 8.11\nPHP 8.4 PHP.PHP.8.4 8.4\n\
                    Other PHP.PHP.8.\u{2026} 1";
        assert_eq!(newest_package(list).as_deref(), Some("PHP.PHP.8.10"));
        assert_eq!(newest_package("No package found"), None);
    }

    #[test]
    fn finds_php_inside_server_packages() {
        let base = std::env::temp_dir().join(format!("righthost-php-{}", std::process::id()));
        let make = |path: &str| {
            let folder = base.join(path);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join(PROGRAM), "").unwrap();
            folder.join(PROGRAM)
        };
        let xampp = make("xampp/php");
        make("laragon/bin/php/php-8.3.1");
        let newest = make("laragon/bin/php/php-8.10.0");
        let alone = make("alone");
        assert_eq!(inside(&base.join("xampp")), Some(xampp));
        assert_eq!(inside(&base.join("laragon")), Some(newest));
        assert_eq!(inside(&base.join("alone")), Some(alone));
        assert_eq!(inside(&base.join("nothing")), None);
        std::fs::remove_dir_all(base).unwrap();
    }
}
