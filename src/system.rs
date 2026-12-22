//! What differs between Windows and other systems.

use std::path::{Path, PathBuf};

#[cfg(windows)]
mod windows {
    use std::ffi::{c_void, OsStr};
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn SetConsoleTitleW(title: *const u16) -> i32;
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn ShellExecuteW(
            window: *mut c_void,
            verb: *const u16,
            file: *const u16,
            parameters: *const u16,
            folder: *const u16,
            show: i32,
        ) -> *mut c_void;
        fn SHChangeNotify(event: i32, flags: u32, first: *const c_void, second: *const c_void);
    }

    fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().filter(|c| *c != 0).chain([0]).collect()
    }

    pub fn set_title(title: &str) {
        let title = wide(title);
        // SAFETY: the text ends with a zero and outlives the call.
        unsafe { SetConsoleTitleW(title.as_ptr()) };
    }

    pub fn owns_window() -> bool {
        let mut list = [0u32; 2];
        // SAFETY: the count matches the size of the list.
        unsafe { GetConsoleProcessList(list.as_mut_ptr(), 2) == 1 }
    }

    pub fn open(address: &str) -> bool {
        const SW_SHOWNORMAL: i32 = 1;
        let (verb, address) = (wide("open"), wide(address));
        let none = std::ptr::null();
        // SAFETY: both texts end with a zero and outlive the call. The other
        // pointers may be null.
        let result = unsafe {
            ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), address.as_ptr(), none, none, SW_SHOWNORMAL)
        };
        result as usize > 32
    }

    pub fn menu_changed() {
        const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;
        // SAFETY: this event takes no data, so both pointers are null.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, 0, std::ptr::null(), std::ptr::null()) };
    }
}

#[cfg(windows)]
pub use windows::{menu_changed, open, owns_window, set_title};

#[cfg(not(windows))]
pub fn set_title(_title: &str) {}

/// True when the window closes together with this program, as it does after a
/// double-click. Then messages need a pause to be read.
#[cfg(not(windows))]
pub fn owns_window() -> bool {
    false
}

/// Opens an address in the browser.
#[cfg(not(windows))]
pub fn open(address: &str) -> bool {
    let program = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
    let quiet = std::process::Stdio::null;
    std::process::Command::new(program).arg(address).stdout(quiet()).stderr(quiet()).spawn().is_ok()
}

/// Turns the long form of a Windows path, `\\?\C:\folder`, into the usual one.
/// PHP and many other programs can't use the long form.
pub fn plain(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(rest) => match rest.strip_prefix(r"UNC\") {
            Some(share) => format!(r"\\{share}").into(),
            None => rest.into(),
        },
        None => path,
    }
}

pub fn home_folder() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Where RightHost keeps its own files.
pub fn data_folder() -> Result<PathBuf, String> {
    let found = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("RightHost"))
    } else {
        home_folder().map(|h| h.join(".local/state/righthost"))
    };
    found.filter(|f| f.is_absolute()).ok_or_else(|| "Your user folder was not found.".into())
}

pub fn downloads_folder() -> Result<PathBuf, String> {
    #[cfg(windows)]
    {
        // People move this folder to another drive, and Windows notes it here.
        use winreg::{enums::HKEY_CURRENT_USER, RegKey};
        let place = r"Software\Microsoft\Windows\CurrentVersion\Explorer\User Shell Folders";
        let value: Option<String> = RegKey::predef(HKEY_CURRENT_USER)
            .open_subkey(place)
            .and_then(|key| key.get_value("{374DE290-123F-4565-9164-39C4925E467B}"))
            .ok();
        if let (Some(value), Some(home)) = (value, home_folder()) {
            let full = PathBuf::from(value.replace("%USERPROFILE%", &home.to_string_lossy()));
            if full.is_absolute() && full.is_dir() {
                return Ok(full);
            }
        }
    }
    home_folder().map(|h| h.join("Downloads")).ok_or_else(|| "Your user folder was not found.".into())
}

/// Makes Windows treat a file like any other download, so it warns before
/// running a program that came from the phone.
pub fn mark_as_downloaded(path: &Path) {
    if cfg!(windows) {
        let mut mark = path.as_os_str().to_owned();
        mark.push(":Zone.Identifier");
        // Drives such as USB sticks can't store the mark. The file is still fine.
        let _ = std::fs::write(mark, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
}

/// This computer's address on the network that it uses.
pub fn network_address() -> Result<std::net::IpAddr, String> {
    let offline = "Connect this computer to Wi-Fi first, then try again.";
    // For UDP this only picks a network. Nothing is sent. The address is one
    // that is reserved for documentation.
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).map_err(|_| offline)?;
    socket.connect(("192.0.2.1", 9)).map_err(|_| offline)?;
    let address = socket.local_addr().map_err(|_| offline)?.ip();
    if address.is_loopback() || address.is_unspecified() {
        return Err(offline.into());
    }
    Ok(address)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_long_windows_paths() {
        for (given, expected) in [
            (r"\\?\C:\a b\c", r"C:\a b\c"),
            (r"\\?\UNC\server\share\x", r"\\server\share\x"),
            (r"\\server\share", r"\\server\share"),
            (r"C:\", r"C:\"),
        ] {
            assert_eq!(plain(given.into()), PathBuf::from(expected));
        }
    }
}
