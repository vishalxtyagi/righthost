//! Reads .htaccess files and applies the parts that websites commonly use:
//! rewriting, redirects, index files, error pages, access rules and headers.

use fancy_regex::{Captures, Regex, RegexBuilder};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

const MAX_ROUNDS: usize = 10;
const MODULES: [&str; 8] =
    ["rewrite", "headers", "dir", "alias", "mime", "authz_core", "autoindex", "negotiation"];

#[derive(Default)]
pub struct Config {
    /// The folder's address, with a slash at both ends.
    url: String,
    uses_rewrite: bool,
    engine: Option<bool>,
    base: Option<String>,
    rules: Vec<Rule>,
    redirects: Vec<Redirect>,
    index: Option<Vec<String>>,
    listing: Option<bool>,
    denied: Option<bool>,
    file_access: Vec<(Regex, bool)>,
    headers: Vec<(Option<Regex>, HeaderChange)>,
    types: Vec<(String, String)>,
    error_pages: Vec<(u16, String)>,
    fallback: Option<String>,
    /// Directives that were left out, for the log.
    pub skipped: Vec<String>,
}

struct Redirect {
    status: u16,
    from: From,
    to: String,
}

enum From {
    Path(String),
    Pattern(Regex),
}

#[derive(Clone)]
pub struct HeaderChange {
    pub name: String,
    /// None removes the header.
    pub value: Option<String>,
}

struct Rule {
    conditions: Vec<Condition>,
    pattern: Regex,
    negated: bool,
    target: String,
    flags: Flags,
}

#[derive(Default)]
struct Flags {
    last: bool,
    end: bool,
    redirect: Option<u16>,
    append_query: bool,
    discard_query: bool,
    escape_backrefs: bool,
    no_escape: bool,
    skip: usize,
    chain: bool,
    next: bool,
}

struct Condition {
    subject: String,
    negated: bool,
    any: bool,
    test: Test,
}

enum Test {
    Matches(Regex),
    IsFile,
    IsFolder,
    HasContent,
    IsLink,
    Text(std::cmp::Ordering, bool, String),
    Number(fn(i64, i64) -> bool, i64),
}

/// The request details that rules can ask for.
pub struct Facts<'a> {
    pub method: &'a str,
    pub host: &'a str,
    pub port: u16,
    pub remote: String,
    pub root: &'a Path,
    pub target: &'a str,
    pub header: &'a dyn Fn(&str) -> Option<String>,
}

pub enum Outcome {
    Serve { path: String, query: String, rewritten: bool },
    Redirect { status: u16, location: String },
    Status(u16),
}

/// A file's time and size, to notice changes, and what it said.
type Known = (SystemTime, u64, Arc<Config>);

#[derive(Default)]
pub struct Cache {
    files: Mutex<HashMap<PathBuf, Known>>,
}

impl Cache {
    /// Returns the .htaccess files that apply to a path, outermost first.
    pub fn for_path(&self, root: &Path, path: &str) -> Vec<Arc<Config>> {
        let mut found = Vec::new();
        let mut folder = root.to_path_buf();
        let mut url = String::from("/");
        let mut names = path.split('/').filter(|n| !n.is_empty());
        loop {
            found.extend(self.load(&folder, &url));
            let Some(name) = names.next() else { break };
            folder.push(name);
            url.push_str(name);
            url.push('/');
            if !folder.is_dir() {
                break;
            }
        }
        found
    }

    fn load(&self, folder: &Path, url: &str) -> Option<Arc<Config>> {
        let file = folder.join(".htaccess");
        let info = std::fs::metadata(&file).ok().filter(|i| i.is_file())?;
        let stamp = (info.modified().ok()?, info.len());
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((modified, size, config)) = files.get(&file) {
            if (*modified, *size) == stamp {
                return Some(config.clone());
            }
        }
        let text = String::from_utf8_lossy(&std::fs::read(&file).ok()?).into_owned();
        let config = Arc::new(parse(&text, url));
        for line in &config.skipped {
            crate::log(&format!(".htaccess  not supported here, so ignored: {line}"));
        }
        files.insert(file, (stamp.0, stamp.1, config.clone()));
        Some(config)
    }
}

// --- Reading ----------------------------------------------------------------

/// Splits a line into words. Quotes keep a word with spaces together.
fn words(line: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut chars = line.chars().peekable();
    loop {
        while chars.peek().is_some_and(|c| c.is_whitespace()) {
            chars.next();
        }
        let Some(&first) = chars.peek() else { break };
        let mut word = String::new();
        if first == '"' || first == '\'' {
            chars.next();
            while let Some(c) = chars.next() {
                if c == '\\' && chars.peek().is_some_and(|&n| n == first || n == '\\') {
                    if chars.peek() == Some(&'\\') {
                        word.push('\\');
                    }
                    word.extend(chars.next());
                } else if c == first {
                    break;
                } else {
                    word.push(c);
                }
            }
        } else {
            while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
                word.push(c);
                if c == '\\' && chars.peek().is_some_and(|c| *c == ' ') {
                    word.extend(chars.next());
                }
            }
        }
        found.push(word);
    }
    found
}

fn regex(pattern: &str, ignore_case: bool) -> Result<Regex, String> {
    RegexBuilder::new(&if ignore_case { format!("(?i){pattern}") } else { pattern.to_owned() })
        .build()
        .map_err(|_| "a pattern that can't be read".to_owned())
}

fn matches(pattern: &Regex, text: &str) -> bool {
    pattern.is_match(text).unwrap_or(false)
}

/// Turns a pattern with * and ? into a regular expression.
fn wildcard(pattern: &str) -> Result<Regex, String> {
    let mut out = String::from("^");
    for c in pattern.chars() {
        match c {
            '*' => out.push_str(".*"),
            '?' => out.push('.'),
            c if c.is_alphanumeric() || c == '_' || c == '-' => out.push(c),
            c => {
                out.push('\\');
                out.push(c);
            }
        }
    }
    regex(&(out + "$"), cfg!(windows))
}

enum Section {
    Open,
    Skipped,
    Files(Regex),
}

pub fn parse(text: &str, url: &str) -> Config {
    let mut config = Config { url: url.into(), ..Config::default() };
    let mut sections: Vec<Section> = Vec::new();
    let mut conditions = Vec::new();
    let text = text.trim_start_matches('\u{feff}').replace("\\\r\n", " ").replace("\\\n", " ");
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with("</") {
            sections.pop();
            continue;
        }
        if let Some(inside) = line.strip_prefix('<') {
            let hidden = sections.iter().any(|s| matches!(s, Section::Skipped));
            let section = if hidden {
                Section::Skipped
            } else {
                open_section(&words(inside.trim_end_matches('>'))).unwrap_or_else(|| {
                    config.skipped.push(line.to_owned());
                    Section::Skipped
                })
            };
            sections.push(section);
            continue;
        }
        if sections.iter().any(|s| matches!(s, Section::Skipped)) {
            continue;
        }
        let files = sections.iter().rev().find_map(|s| match s {
            Section::Files(pattern) => Some(pattern),
            _ => None,
        });
        let words = words(line);
        if let Err(why) = directive(&mut config, &mut conditions, files, &words) {
            let why = if why.is_empty() { why } else { format!(" ({why})") };
            config.skipped.push(format!("{line}{why}"));
        }
    }
    config
}

fn open_section(words: &[String]) -> Option<Section> {
    let name = words.first()?.to_ascii_lowercase();
    let value = words.get(1).map(String::as_str).unwrap_or("");
    match name.as_str() {
        "ifmodule" => {
            let (absent, module) = match value.strip_prefix('!') {
                Some(module) => (true, module),
                None => (false, value),
            };
            let module = module.trim_start_matches("mod_");
            let module = module.trim_end_matches(".c").trim_end_matches("_module");
            Some(if MODULES.contains(&module) != absent { Section::Open } else { Section::Skipped })
        }
        "files" if value == "~" => regex(words.get(2)?, false).ok().map(Section::Files),
        "files" => wildcard(value).ok().map(Section::Files),
        "filesmatch" => regex(value, false).ok().map(Section::Files),
        "requireall" | "requireany" => Some(Section::Open),
        _ => None,
    }
}

fn directive(
    config: &mut Config,
    conditions: &mut Vec<Condition>,
    files: Option<&Regex>,
    words: &[String],
) -> Result<(), String> {
    let name = words[0].to_ascii_lowercase();
    let args = &words[1..];
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or_else(|| "it is incomplete".to_owned());
    let lower = |i: usize| args.get(i).map(|a| a.to_ascii_lowercase()).unwrap_or_default();
    match name.as_str() {
        "rewriteengine" => {
            config.uses_rewrite = true;
            config.engine = Some(lower(0) == "on");
        }
        "rewritebase" => {
            config.uses_rewrite = true;
            config.base =
                Some(format!("/{}", arg(0)?.trim_matches('/')).trim_end_matches('/').to_owned() + "/");
        }
        "rewriteoptions" => {}
        "rewritecond" => conditions.push(condition(arg(0)?, arg(1)?, args.get(2).map_or("", |f| f))?),
        "rewriterule" => {
            config.uses_rewrite = true;
            let conditions = std::mem::take(conditions);
            let (flags, ignore_case) = rule_flags(args.get(2).map_or("", |f| f))?;
            let pattern = arg(0)?;
            let (negated, pattern) = match pattern.strip_prefix('!') {
                Some(rest) => (true, rest),
                None => (false, pattern),
            };
            config.rules.push(Rule {
                conditions,
                pattern: regex(pattern, ignore_case)?,
                negated,
                target: arg(1)?.to_owned(),
                flags,
            });
        }
        "redirect" | "redirectmatch" | "redirectpermanent" | "redirecttemp" => {
            let status = match (name.as_str(), lower(0).as_str()) {
                ("redirectpermanent", _) => Some(301),
                ("redirecttemp", _) => Some(302),
                (_, "permanent") => Some(301),
                (_, "temp") => Some(302),
                (_, "seeother") => Some(303),
                (_, "gone") => Some(410),
                (_, first) => first.parse().ok(),
            };
            // The status is a word of its own only after these two.
            let named = matches!(name.as_str(), "redirect" | "redirectmatch");
            let skip = usize::from(named && status.is_some());
            let from = arg(skip)?;
            config.redirects.push(Redirect {
                status: status.unwrap_or(302),
                from: if name == "redirectmatch" {
                    From::Pattern(regex(from, false)?)
                } else {
                    From::Path(from.to_owned())
                },
                to: args.get(skip + 1).cloned().unwrap_or_default(),
            });
        }
        "directoryindex" => config.index = Some(args.to_vec()),
        "fallbackresource" => config.fallback = Some(arg(0)?.to_owned()),
        "errordocument" => {
            let status = arg(0)?.parse().map_err(|_| "it needs a number".to_owned())?;
            config.error_pages.push((status, args[1..].join(" ")));
        }
        "options" => {
            for option in args {
                match option.to_ascii_lowercase().as_str() {
                    "-indexes" | "none" => config.listing = Some(false),
                    "+indexes" | "indexes" | "all" => config.listing = Some(true),
                    _ => {}
                }
            }
        }
        "require" => {
            let denied = match (lower(0).as_str(), lower(1).as_str()) {
                ("all", "denied") => true,
                ("all", "granted") | ("local", _) | ("ip", _) | ("host", _) => false,
                _ => return Err("the site is open here".into()),
            };
            set_access(config, files, denied);
        }
        "deny" if lower(1) == "all" => set_access(config, files, true),
        "allow" => set_access(config, files, false),
        "order" | "satisfy" => {}
        "header" => {
            let skip = usize::from(matches!(lower(0).as_str(), "always" | "onsuccess"));
            let value = match lower(skip).as_str() {
                "set" | "add" | "append" | "merge" | "setifempty" => Some(arg(skip + 2)?.to_owned()),
                "unset" => None,
                _ => return Err(String::new()),
            };
            let change = HeaderChange { name: arg(skip + 1)?.trim_end_matches(':').to_owned(), value };
            config.headers.push((files.cloned(), change));
        }
        "addtype" => {
            for ending in args.iter().skip(1) {
                let ending = ending.trim_start_matches('.').to_ascii_lowercase();
                config.types.push((ending, args[0].clone()));
            }
        }
        // These don't change what a page shows while testing.
        "adddefaultcharset" | "addcharset" | "addencoding" | "serversignature" | "fileetag"
        | "indexignore" | "indexoptions" | "allowoverride" => {}
        _ => return Err(String::new()),
    }
    Ok(())
}

fn set_access(config: &mut Config, files: Option<&Regex>, denied: bool) {
    match files {
        Some(pattern) => config.file_access.push((pattern.clone(), denied)),
        None => config.denied = Some(denied),
    }
}

fn flag_list(text: &str) -> Vec<(String, String)> {
    text.trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(str::trim)
        .filter(|f| !f.is_empty())
        .map(|f| {
            let (name, value) = f.split_once('=').unwrap_or((f, ""));
            (name.to_ascii_lowercase(), value.to_owned())
        })
        .collect()
}

fn rule_flags(text: &str) -> Result<(Flags, bool), String> {
    let mut flags = Flags::default();
    let mut ignore_case = false;
    for (name, value) in flag_list(text) {
        match name.as_str() {
            "l" | "last" => flags.last = true,
            "end" => flags.end = true,
            "r" | "redirect" => {
                flags.redirect = Some(match value.as_str() {
                    "" | "temp" => 302,
                    "permanent" => 301,
                    "seeother" => 303,
                    code => code.parse().map_err(|_| "an unknown redirect code".to_owned())?,
                })
            }
            "f" | "forbidden" => flags.redirect = Some(403),
            "g" | "gone" => flags.redirect = Some(410),
            "nc" | "nocase" => ignore_case = true,
            "qsa" | "qsappend" => flags.append_query = true,
            "qsd" | "qsdiscard" => flags.discard_query = true,
            "ne" | "noescape" => flags.no_escape = true,
            "b" => flags.escape_backrefs = true,
            "s" | "skip" => flags.skip = value.parse().unwrap_or(0),
            "c" | "chain" => flags.chain = true,
            "n" | "next" => flags.next = true,
            "p" | "proxy" => return Err("it passes requests to another server".into()),
            // PT, E, T, H, CO, DPI and NS make no difference here.
            _ => {}
        }
    }
    Ok((flags, ignore_case))
}

fn condition(subject: &str, pattern: &str, flags: &str) -> Result<Condition, String> {
    let flags = flag_list(flags);
    let has = |names: [&str; 2]| flags.iter().any(|(n, _)| names.contains(&n.as_str()));
    let ignore_case = has(["nc", "nocase"]);
    let (negated, pattern) = match pattern.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, pattern),
    };
    let number = |test: fn(i64, i64) -> bool| -> Result<Test, String> {
        let value = pattern[3..].trim().parse().map_err(|_| "it needs a number".to_owned())?;
        Ok(Test::Number(test, value))
    };
    use std::cmp::Ordering::{Equal, Greater, Less};
    let test = match pattern {
        "-f" | "-F" => Test::IsFile,
        "-d" => Test::IsFolder,
        "-s" => Test::HasContent,
        "-l" | "-L" | "-h" => Test::IsLink,
        _ if pattern.starts_with("-eq") => number(|a, b| a == b)?,
        _ if pattern.starts_with("-ne") => number(|a, b| a != b)?,
        _ if pattern.starts_with("-gt") => number(|a, b| a > b)?,
        _ if pattern.starts_with("-ge") => number(|a, b| a >= b)?,
        _ if pattern.starts_with("-lt") => number(|a, b| a < b)?,
        _ if pattern.starts_with("-le") => number(|a, b| a <= b)?,
        _ => {
            let text = |order, or_equal, value: &str| {
                let value = value.trim_matches('"');
                Test::Text(order, or_equal, if ignore_case { value.to_lowercase() } else { value.into() })
            };
            if let Some(value) = pattern.strip_prefix("<=") {
                text(Less, true, value)
            } else if let Some(value) = pattern.strip_prefix(">=") {
                text(Greater, true, value)
            } else if let Some(value) = pattern.strip_prefix('<') {
                text(Less, false, value)
            } else if let Some(value) = pattern.strip_prefix('>') {
                text(Greater, false, value)
            } else if let Some(value) = pattern.strip_prefix('=') {
                text(Equal, true, value)
            } else {
                Test::Matches(regex(pattern, ignore_case)?)
            }
        }
    };
    Ok(Condition { subject: subject.to_owned(), negated, any: has(["or", "ornext"]), test })
}

// --- Rewriting --------------------------------------------------------------

/// Splits an address into the part that names something on disk and the rest,
/// as Apache does. "/index.php/a/b" gives "/index.php" and "/a/b".
fn split_info(root: &Path, path: &str) -> (String, String) {
    let mut folder = root.to_path_buf();
    let mut at = 0;
    while at < path.len() {
        let next = path[at + 1..].find('/').map_or(path.len(), |i| at + 1 + i);
        folder.push(&path[at + 1..next]);
        if !folder.is_dir() {
            return (path[..next].to_owned(), path[next..].to_owned());
        }
        at = next;
        if at + 1 == path.len() {
            break;
        }
    }
    (path.to_owned(), String::new())
}

fn disk_text(root: &Path, path: &str) -> String {
    let root = root.to_string_lossy().replace('\\', "/");
    format!("{}{path}", root.trim_end_matches('/'))
}

type Groups = Vec<String>;

fn groups(captures: Captures) -> Groups {
    captures.iter().map(|g| g.map_or(String::new(), |m| m.as_str().to_owned())).collect()
}

struct State<'a> {
    facts: &'a Facts<'a>,
    path: &'a str,
    query: &'a str,
    round: usize,
}

impl State<'_> {
    fn variable(&self, name: &str) -> String {
        let facts = self.facts;
        let header = |name: &str| (facts.header)(name).unwrap_or_default();
        let on_disk = || disk_text(facts.root, &split_info(facts.root, self.path).0);
        match name.to_ascii_uppercase().as_str() {
            "REQUEST_FILENAME" | "SCRIPT_FILENAME" => on_disk(),
            "REQUEST_URI" => self.path.to_owned(),
            "PATH_INFO" => split_info(facts.root, self.path).1,
            "QUERY_STRING" => self.query.to_owned(),
            "HTTP_HOST" => facts.host.to_owned(),
            "SERVER_NAME" => facts.host.split(':').next().unwrap_or("").to_owned(),
            "SERVER_PORT" => facts.port.to_string(),
            "HTTPS" => "off".into(),
            "REQUEST_SCHEME" => "http".into(),
            "REQUEST_METHOD" => facts.method.to_owned(),
            "SERVER_PROTOCOL" => "HTTP/1.1".into(),
            "THE_REQUEST" => format!("{} {} HTTP/1.1", facts.method, facts.target),
            "DOCUMENT_ROOT" => disk_text(facts.root, ""),
            "REMOTE_ADDR" | "REMOTE_HOST" => facts.remote.clone(),
            "ENV:REDIRECT_STATUS" if self.round > 0 => "200".into(),
            upper => {
                if let Some(name) = upper.strip_prefix("HTTP:") {
                    header(name)
                } else if let Some(name) = upper.strip_prefix("HTTP_") {
                    header(&name.replace('_', "-"))
                } else {
                    String::new()
                }
            }
        }
    }

    /// Fills in $1, %1 and %{NAME}.
    fn expand(&self, text: &str, rule: &[String], condition: &[String], escape: bool) -> String {
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = rest.find(['$', '%', '\\']) {
            out.push_str(&rest[..at]);
            let mark = rest.as_bytes()[at];
            let after = &rest[at + 1..];
            let digit = after.bytes().next().filter(u8::is_ascii_digit);
            if mark == b'\\' {
                let next = after.chars().next();
                out.extend(next.or(Some('\\')));
                rest = &after[next.map_or(0, char::len_utf8)..];
            } else if let Some(digit) = digit {
                let source = if mark == b'$' { rule } else { condition };
                let value = source.get((digit - b'0') as usize).map_or("", String::as_str);
                if escape {
                    out.push_str(&crate::text::encode_component(value));
                } else {
                    out.push_str(value);
                }
                rest = &after[1..];
            } else if mark == b'%' && after.starts_with('{') && after.contains('}') {
                let end = after.find('}').unwrap_or(0);
                out.push_str(&self.variable(&after[1..end]));
                rest = &after[end + 1..];
            } else {
                out.push(mark as char);
                rest = after;
            }
        }
        out + rest
    }

    fn holds(&self, condition: &Condition, rule: &[String], last: &mut Groups) -> bool {
        let subject = self.expand(&condition.subject, rule, last, false);
        let path = Path::new(&subject);
        let result = match &condition.test {
            Test::Matches(pattern) => match pattern.captures(&subject) {
                Ok(Some(captures)) => {
                    if !condition.negated {
                        *last = groups(captures);
                    }
                    true
                }
                _ => false,
            },
            Test::IsFile => path.is_file(),
            Test::IsFolder => path.is_dir(),
            Test::HasContent => path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0),
            Test::IsLink => path.symlink_metadata().is_ok_and(|m| m.is_symlink()),
            Test::Text(order, or_equal, value) => {
                let found = subject.as_str().cmp(value.as_str());
                found == *order || (*or_equal && found.is_eq())
            }
            Test::Number(test, value) => test(subject.trim().parse().unwrap_or(0), *value),
        };
        result != condition.negated
    }

    fn all_hold(&self, conditions: &[Condition], rule: &[String]) -> Option<Groups> {
        let mut last = Groups::new();
        let mut i = 0;
        while i < conditions.len() {
            if self.holds(&conditions[i], rule, &mut last) {
                // One of a group joined by [OR] is enough, so pass the others.
                while conditions[i].any && i + 1 < conditions.len() {
                    i += 1;
                }
            } else if !conditions[i].any {
                return None;
            }
            i += 1;
        }
        Some(last)
    }
}

/// Splits "http://host/path" into its host and path.
fn split_address(address: &str) -> Option<(&str, &str)> {
    let rest = address.strip_prefix("http://").or_else(|| address.strip_prefix("https://"))?;
    let at = rest.find('/').unwrap_or(rest.len());
    Some((&rest[..at], &rest[at..]))
}

fn is_absolute(address: &str) -> bool {
    split_address(address).is_some()
}

fn with_query(path: String, query: &str) -> String {
    if query.is_empty() {
        path
    } else {
        format!("{path}?{query}")
    }
}

enum Step {
    Same,
    Changed { path: String, query: String, end: bool },
    Done(Outcome),
}

fn run_rules(config: &Config, facts: &Facts, path: &str, query: &str, round: usize) -> Step {
    // Without its closing slash, a folder is first redirected to the address
    // that has one.
    let Some(start) = path.strip_prefix(config.url.as_str()) else {
        return Step::Same;
    };
    let mut current = path.to_owned();
    let mut input = start.to_owned();
    let mut query = query.to_owned();
    let mut changed = false;
    let mut end = false;
    let mut i = 0;
    let mut restarts = 0;
    while i < config.rules.len() {
        let rule = &config.rules[i];
        i += 1;
        let state = State { facts, path: &current, query: &query, round };
        let found = match rule.pattern.captures(&input) {
            Ok(Some(captures)) if !rule.negated => Some(groups(captures)),
            Ok(None) if rule.negated => Some(Groups::new()),
            _ => None,
        };
        let found = found.and_then(|g| state.all_hold(&rule.conditions, &g).map(|c| (g, c)));
        let Some((rule_groups, condition_groups)) = found else {
            // The rules chained to one that didn't match are passed over.
            let mut chained = rule.flags.chain;
            while chained && i < config.rules.len() {
                chained = config.rules[i].flags.chain;
                i += 1;
            }
            continue;
        };
        let status = rule.flags.redirect.unwrap_or(0);
        if status != 0 && !(300..400).contains(&status) {
            return Step::Done(Outcome::Status(status));
        }
        if rule.target != "-" {
            let text =
                state.expand(&rule.target, &rule_groups, &condition_groups, rule.flags.escape_backrefs);
            let (target, new_query) = match text.split_once('?') {
                Some((target, new)) => (target.to_owned(), Some(new.to_owned())),
                None => (text, None),
            };
            let old = if rule.flags.discard_query { String::new() } else { query.clone() };
            let next_query = match new_query {
                Some(new) if rule.flags.append_query && !old.is_empty() => {
                    if new.is_empty() {
                        old
                    } else {
                        format!("{new}&{old}")
                    }
                }
                Some(new) => new,
                None => old,
            };
            if let Some((host, rest)) = split_address(&target) {
                // Sites often send visitors to https or to their live address.
                // Here that would leave the copy being tested, so it is skipped.
                if rest.trim_start_matches('/') == current.trim_start_matches('/') {
                    crate::log_once(&format!(
                        ".htaccess  skipped the redirect to {host}, to stay on this copy"
                    ));
                    continue;
                }
            }
            let relative = !target.starts_with('/') && !is_absolute(&target);
            if status != 0 || is_absolute(&target) {
                let full = if relative {
                    format!("{}{target}", config.base.as_ref().unwrap_or(&config.url))
                } else {
                    target
                };
                let place = if rule.flags.no_escape { full } else { encode_address(&full) };
                let status = if status == 0 { 302 } else { status };
                return Step::Done(Outcome::Redirect { status, location: with_query(place, &next_query) });
            }
            query = next_query;
            changed = true;
            if relative {
                current = format!("{}{target}", config.url);
                input = target;
            } else {
                input = target.clone();
                current = target;
            }
        } else if rule.flags.discard_query {
            query.clear();
        }
        if rule.flags.end {
            end = true;
            break;
        }
        if rule.flags.last {
            break;
        }
        if rule.flags.next && restarts < 100 {
            restarts += 1;
            i = 0;
        }
        i += rule.flags.skip;
    }
    if !changed {
        return Step::Same;
    }
    if let (Some(base), Some(rest)) = (&config.base, current.strip_prefix(config.url.as_str())) {
        current = format!("{base}{rest}");
    }
    Step::Changed { path: current, query, end }
}

fn encode_address(address: &str) -> String {
    match split_address(address) {
        Some((_, rest)) => {
            let start = address.len() - rest.len();
            format!("{}{}", &address[..start], crate::text::encode_path(rest))
        }
        None => crate::text::encode_path(address),
    }
}

fn redirect_for(configs: &[Arc<Config>], path: &str, query: &str) -> Option<Outcome> {
    // The innermost file is asked first.
    for redirect in configs.iter().rev().flat_map(|c| &c.redirects) {
        let to = match &redirect.from {
            From::Path(from) => match path.strip_prefix(from.as_str()) {
                Some(rest) if rest.is_empty() || rest.starts_with('/') || from.ends_with('/') => {
                    format!("{}{}", redirect.to, crate::text::encode_path(rest))
                }
                _ => continue,
            },
            From::Pattern(pattern) => match pattern.captures(path) {
                Ok(Some(captures)) => {
                    let found = groups(captures);
                    let mut to = redirect.to.clone();
                    for i in (0..10).rev() {
                        let value = found.get(i).map_or("", String::as_str);
                        to = to.replace(&format!("${i}"), &crate::text::encode_path(value));
                    }
                    to
                }
                _ => continue,
            },
        };
        if !(300..400).contains(&redirect.status) {
            return Some(Outcome::Status(redirect.status));
        }
        let location = if to.contains('?') { to } else { with_query(to, query) };
        return Some(Outcome::Redirect { status: redirect.status, location });
    }
    None
}

/// Applies the rules until the address stops changing.
pub fn resolve(cache: &Cache, facts: &Facts, path: &str, query: &str) -> Outcome {
    let mut path = path.to_owned();
    let mut query = query.to_owned();
    let mut rewritten = false;
    for round in 0..MAX_ROUNDS {
        let configs = cache.for_path(facts.root, &path);
        let owner = configs.iter().rposition(|c| c.uses_rewrite);
        let engine =
            owner.is_some_and(|i| configs[..=i].iter().rev().find_map(|c| c.engine).unwrap_or(false));
        let step = match owner {
            Some(i) if engine => run_rules(&configs[i], facts, &path, &query, round),
            _ => Step::Same,
        };
        if let Step::Done(outcome) = step {
            return outcome;
        }
        if let Some(outcome) = redirect_for(&configs, &path, &query) {
            return outcome;
        }
        match step {
            Step::Changed { path: new, query: new_query, end } => {
                let same = new == path;
                path = new;
                query = new_query;
                rewritten |= !same;
                if same || end {
                    return Outcome::Serve { path, query, rewritten };
                }
            }
            _ => return Outcome::Serve { path, query, rewritten },
        }
    }
    crate::log(".htaccess  the rules never settle on an address");
    Outcome::Status(500)
}

// --- Everything else --------------------------------------------------------

/// The settings that apply to one path, merged from all its .htaccess files.
pub struct Settings(Vec<Arc<Config>>);

impl Settings {
    pub fn new(cache: &Cache, root: &Path, path: &str) -> Self {
        Settings(cache.for_path(root, path))
    }

    pub fn denies(&self, name: &str) -> bool {
        let mut denied = self.0.iter().rev().find_map(|c| c.denied).unwrap_or(false);
        for (pattern, value) in self.0.iter().flat_map(|c| &c.file_access) {
            if matches(pattern, name) {
                denied = *value;
            }
        }
        denied
    }

    pub fn index(&self) -> Option<&[String]> {
        self.0.iter().rev().find_map(|c| c.index.as_deref())
    }

    pub fn lists_files(&self) -> bool {
        self.0.iter().rev().find_map(|c| c.listing).unwrap_or(true)
    }

    pub fn fallback(&self) -> Option<&str> {
        self.0.iter().rev().find_map(|c| c.fallback.as_deref()).filter(|f| *f != "disabled")
    }

    pub fn error_page(&self, status: u16) -> Option<&str> {
        let pages = self.0.iter().rev().flat_map(|c| c.error_pages.iter().rev());
        pages.into_iter().find(|(s, _)| *s == status).map(|(_, page)| page.as_str())
    }

    pub fn media_type(&self, extension: &str) -> Option<&str> {
        let types = self.0.iter().rev().flat_map(|c| c.types.iter().rev());
        types.into_iter().find(|(e, _)| e == extension).map(|(_, kind)| kind.as_str())
    }

    pub fn header_changes(&self, name: &str) -> Vec<HeaderChange> {
        let all = self.0.iter().flat_map(|c| &c.headers);
        all.filter(|(files, _)| files.as_ref().is_none_or(|f| matches(f, name)))
            .map(|(_, change)| change.clone())
            .collect()
    }
}
