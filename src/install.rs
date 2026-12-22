//! Adds RightHost to the right-click menu of the current user. No
//! administrator rights are needed, because it changes only this user's part
//! of the registry.

use std::path::{Path, PathBuf};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::RegKey;

const CLASSES: &str = r"Software\Classes";
const APPS: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\RightHost";
const ICON: &[u8] = include_bytes!("../assets/righthost.ico");

struct Entry {
    verb: &'static str,
    label: &'static str,
    flags: &'static str,
    /// Where it shows, and how Explorer passes the path. A dot after a folder
    /// keeps the last backslash of a drive such as C:\ from breaking the quotes.
    places: &'static [(&'static str, &'static str)],
}

const ENTRIES: [Entry; 2] = [
    Entry {
        verb: "RightHost",
        label: "Open with local server",
        flags: "",
        places: &[
            (r"Directory\shell", r"%V\."),
            (r"Directory\Background\shell", r"%V\."),
            (r"Drive\shell", r"%V\."),
            (r"SystemFileAssociations\.html\shell", "%1"),
            (r"SystemFileAssociations\.htm\shell", "%1"),
            (r"SystemFileAssociations\.php\shell", "%1"),
        ],
    },
    Entry {
        verb: "RightHostShare",
        label: "Share with phone",
        flags: " --share",
        places: &[
            (r"*\shell", "%1"),
            (r"Directory\shell", r"%V\."),
            (r"Directory\Background\shell", r"%V\."),
        ],
    },
];

fn failed(what: &str) -> impl Fn(std::io::Error) -> String + '_ {
    move |error| format!("{what}: {error}")
}

fn copy_program(folder: &Path) -> Result<PathBuf, String> {
    let current = std::env::current_exe().map_err(failed("RightHost can't find its own file"))?;
    let target = folder.join("righthost.exe");
    std::fs::create_dir_all(folder).map_err(failed("The RightHost folder can't be made"))?;
    let same = matches!((current.canonicalize(), target.canonicalize()), (Ok(a), Ok(b)) if a == b);
    if !same {
        // Windows can't replace a running program, but it can rename one.
        let old = folder.join("righthost.old.exe");
        let _ = std::fs::remove_file(&old);
        if target.exists() {
            std::fs::rename(&target, &old).map_err(failed("Close every RightHost window, then try again"))?;
        }
        std::fs::copy(&current, &target).map_err(failed("RightHost can't be copied"))?;
        let _ = std::fs::remove_file(&old);
    }
    Ok(target)
}

pub fn install() -> Result<(), String> {
    let folder = crate::system::data_folder()?;
    let program = copy_program(&folder)?;
    let icon = folder.join("righthost.ico");
    std::fs::write(&icon, ICON).map_err(failed("The icon can't be saved"))?;
    let (program, icon) = (program.to_string_lossy(), icon.to_string_lossy());

    let user = RegKey::predef(HKEY_CURRENT_USER);
    let problem = failed("The right-click menu can't be changed");
    for entry in &ENTRIES {
        for (place, argument) in entry.places {
            let path = format!(r"{CLASSES}\{place}\{}", entry.verb);
            let (key, _) = user.create_subkey(&path).map_err(&problem)?;
            key.set_value("MUIVerb", &entry.label).map_err(&problem)?;
            key.set_value("Icon", &&*icon).map_err(&problem)?;
            let (command, _) = key.create_subkey("command").map_err(&problem)?;
            let line = format!("\"{program}\"{} \"{argument}\"", entry.flags);
            command.set_value("", &line).map_err(&problem)?;
        }
    }

    // Lists RightHost under Installed apps in Windows Settings.
    let problem = failed("RightHost can't be added to the list of apps");
    let (app, _) = user.create_subkey(APPS).map_err(&problem)?;
    for (name, value) in [
        ("DisplayName", "RightHost"),
        ("DisplayVersion", env!("CARGO_PKG_VERSION")),
        ("DisplayIcon", &icon),
        ("InstallLocation", &folder.to_string_lossy()),
        ("UninstallString", &format!("\"{program}\" --uninstall")),
    ] {
        app.set_value(name, &value).map_err(&problem)?;
    }
    for name in ["NoModify", "NoRepair"] {
        app.set_value(name, &1u32).map_err(&problem)?;
    }
    crate::system::menu_changed();
    Ok(())
}

pub fn uninstall() -> Result<(), String> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let remove = |path: &str| match user.delete_subkey_all(path) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(format!("The right-click menu can't be changed: {error}"))
        }
        _ => Ok(()),
    };
    for entry in &ENTRIES {
        for (place, _) in entry.places {
            remove(&format!(r"{CLASSES}\{place}\{}", entry.verb))?;
        }
    }
    remove(APPS)?;
    crate::system::menu_changed();

    let folder = crate::system::data_folder()?;
    for name in ["righthost.ico", "righthost.old.exe", "sharing.txt", "sharing.lock"] {
        let _ = std::fs::remove_file(folder.join(name));
    }
    let program = folder.join("righthost.exe");
    if program.exists() && std::fs::remove_file(&program).is_err() {
        // A running program can't delete itself, but it can move away. Windows
        // clears the temporary folder.
        let name = format!("righthost-removed-{}.exe", std::process::id());
        std::fs::rename(&program, std::env::temp_dir().join(name))
            .map_err(failed("Close every RightHost window, then try again"))?;
    }
    // This removes the folder only when it is empty.
    let _ = std::fs::remove_dir(&folder);
    Ok(())
}
