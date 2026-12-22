//! Tells open pages when a file in the folder changes.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

const INTERVAL: Duration = Duration::from_millis(300);
const PING: Duration = Duration::from_secs(15);
const UNWATCHED: [&str; 4] = ["node_modules", "vendor", "target", "__pycache__"];
/// Where PHP sites keep files that they write themselves.
const WRITTEN_BY_PHP: [&str; 8] = ["storage", "cache", "var", "tmp", "temp", "logs", "sessions", "uploads"];
const PHP_SOURCES: [&str; 12] =
    ["php", "phtml", "inc", "html", "htm", "twig", "css", "js", "mjs", "json", "svg", "htaccess"];

type Files = HashMap<PathBuf, (Option<SystemTime>, u64)>;

struct State {
    count: u64,
    css_only: bool,
    listeners: usize,
}

pub struct Watcher {
    folder: PathBuf,
    /// Differs in every run, so pages notice that the server was restarted.
    run: String,
    state: Mutex<State>,
    changed: Condvar,
    pub uses_php: AtomicBool,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    Ping,
    Change { version: String, css_only: bool },
}

impl Watcher {
    pub fn start(folder: &Path) -> Result<Arc<Self>, String> {
        let watcher = Arc::new(Watcher {
            folder: folder.to_owned(),
            run: crate::text::random_key()?[..8].to_owned(),
            state: Mutex::new(State { count: 0, css_only: false, listeners: 0 }),
            changed: Condvar::new(),
            uses_php: AtomicBool::new(false),
        });
        let worker = watcher.clone();
        std::thread::spawn(move || worker.watch());
        Ok(watcher)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn name(&self, count: u64) -> String {
        format!("{}-{count}", self.run)
    }

    pub fn version(&self) -> String {
        self.name(self.lock().count)
    }

    fn scan(&self) -> Files {
        let mut found = Files::new();
        let mut pending = vec![self.folder.clone()];
        while let Some(folder) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(folder) else {
                continue;
            };
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    if !name.starts_with('.') && !UNWATCHED.contains(&&*name) {
                        pending.push(entry.path());
                    }
                } else if !name.starts_with('.') || name == ".htaccess" {
                    if let Ok(info) = entry.metadata() {
                        found.insert(entry.path(), (info.modified().ok(), info.len()));
                    }
                }
            }
        }
        found
    }

    /// A PHP page can write files each time it opens. Reloading for those
    /// would never stop.
    fn matters(&self, path: &Path) -> bool {
        if !self.uses_php.load(Ordering::Relaxed) {
            return true;
        }
        let inside = path.strip_prefix(&self.folder).unwrap_or(path);
        let written = inside.parent().is_some_and(|parent| {
            parent.iter().any(|part| {
                let part = part.to_string_lossy().to_ascii_lowercase();
                WRITTEN_BY_PHP.contains(&part.as_str())
            })
        });
        let ending = crate::mime::extension(path);
        !written && (PHP_SOURCES.contains(&ending.as_str()) || path.ends_with(".htaccess"))
    }

    fn watch(&self) {
        let mut known = self.scan();
        loop {
            {
                let mut state = self.lock();
                while state.listeners == 0 {
                    state = self.changed.wait(state).unwrap_or_else(|e| e.into_inner());
                }
            }
            let started = Instant::now();
            let mut latest = self.scan();
            let took = started.elapsed();
            if latest != known {
                // Wait until a build, or a save of several files, has finished.
                for _ in 0..20 {
                    std::thread::sleep(Duration::from_millis(60));
                    let settled = self.scan();
                    if settled == latest {
                        break;
                    }
                    latest = settled;
                }
                self.report(&known, &latest);
                known = latest;
            }
            // A huge folder is checked less often, to stay near 10% of one core.
            std::thread::sleep(INTERVAL.max(took * 9));
        }
    }

    fn report(&self, before: &Files, after: &Files) {
        let paths: HashSet<&PathBuf> = before.keys().chain(after.keys()).collect();
        let changed: Vec<&PathBuf> =
            paths.into_iter().filter(|p| before.get(*p) != after.get(*p) && self.matters(p)).collect();
        if changed.is_empty() {
            return;
        }
        let css_only = changed
            .iter()
            .all(|p| before.contains_key(*p) && after.contains_key(*p) && crate::mime::extension(p) == "css");
        let mut state = self.lock();
        state.count += 1;
        state.css_only = css_only;
        self.changed.notify_all();
    }

    /// Calls `send` for each change until it fails, which means that the page
    /// was closed.
    pub fn follow(&self, seen: &str, mut send: impl FnMut(Event) -> std::io::Result<()>) {
        let mut seen = seen.to_owned();
        let mut state = self.lock();
        state.listeners += 1;
        self.changed.notify_all();
        loop {
            let until = Instant::now() + PING;
            while self.name(state.count) == seen {
                let left = until.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                state = self.changed.wait_timeout(state, left).unwrap_or_else(|e| e.into_inner()).0;
            }
            let version = self.name(state.count);
            let event = if version == seen {
                Event::Ping
            } else {
                // A page that missed a change needs a full reload.
                let is_next = state.count > 0 && seen == self.name(state.count - 1);
                let css_only = state.css_only && is_next;
                seen.clone_from(&version);
                Event::Change { version, css_only }
            };
            drop(state);
            let sent = send(event);
            state = self.lock();
            if sent.is_err() {
                state.listeners -= 1;
                return;
            }
        }
    }
}
