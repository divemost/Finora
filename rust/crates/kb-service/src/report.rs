//! The problem report and the saved log: plain text the person can read before anything leaves the computer. Port of
//! src/main/report.ts (and the listing of src/main/diagnostics.ts).
//!
//! A report holds the version, the error, settings as kinds only, the names and sizes of the data files (a file name that is not one
//! of the app's own is shown as `[other file]`), and the log lines, redacted once more. Never install.log, never a path, never what
//! the person wrote anywhere but in the report file itself: the address of the GitHub form holds only the public code, the version
//! and the system. Free of the desktop and the database so that it can be tested; `ops/report.rs` gathers the facts and runs it.
use kb_core::redact::Redactor;
use kb_crypto::transfer::TRANSFER_EXTENSION;
use kb_session::time::iso;
use regex::Regex;
use std::fs;
use std::path::Path;
use std::sync::LazyLock;
use std::time::UNIX_EPOCH;

/// The page of the project's public issues where a person files a problem report.
pub const ISSUES_NEW_URL: &str = "https://github.com/divemost/Finora/issues/new";
/// The whole address of the form, the text in it included, stays under this.
pub const ISSUE_URL_MAX: usize = 1500;
const APP_LOG_LINES: usize = 200;
const STARTUP_LOG_LINES: usize = 200;
const HELPER_LOG_LINES: usize = 100;
/// What the person writes under "What happened?" is cut to this many characters (UTF-16 units).
const USER_TEXT_MAX: usize = 1000;
const LINE_MAX: usize = 1200;
/// Enough of a folder to see what is there, not a listing of everything.
const MAX_LISTED: usize = 30;

static APP_VERSION: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// The version of the program, which only the app knows (this crate's own version is not it). Call once at start.
pub fn set_app_version(version: &'static str) {
    let _ = APP_VERSION.set(version);
}

/// The version a report states: the app's when it said so, else this crate's.
pub fn app_version() -> &'static str {
    APP_VERSION.get().copied().unwrap_or(env!("CARGO_PKG_VERSION"))
}

/// A public error code, e.g. `AUTH-003`.
pub fn is_code_shaped(code: &str) -> bool {
    static CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Z]{2,4}-[0-9]{3}$").expect("code pattern"));
    CODE.is_match(code)
}

/// What is switched on, never any value: no names, folders, addresses or keys. Each is `on`, `off` or `unknown` unless noted.
pub struct Settings {
    pub assistant: &'static str,
    /// `anthropic`, `openai` (the providers that use the OpenAI-compatible format), `custom`, `none` or `unknown`.
    pub provider: &'static str,
    /// `off`, `folder`, `webdav`.
    pub sync: &'static str,
    pub two_factor: &'static str,
    pub device_unlock: &'static str,
}

/// The facts a report is made from.
pub struct Facts<'a> {
    pub data_dir: &'a Path,
    pub version: &'a str,
    pub commit: &'a str,
    /// `windows`, `macos` or `linux`.
    pub platform: &'a str,
    pub arch: &'a str,
    pub os_release: &'a str,
    pub language: &'a str,
    pub now_ms: i64,
    pub settings: &'a Settings,
    /// The failure that stops the account file from opening, if any: its code and how the key is protected.
    pub read_failure: Option<(&'a str, &'a str)>,
}

fn read_lines(file: &Path) -> Vec<String> {
    fs::read(file)
        .map(|bytes| String::from_utf8_lossy(&bytes).lines().filter(|l| !l.is_empty()).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn last<T: Clone>(items: &[T], count: usize) -> Vec<T> {
    items[items.len().saturating_sub(count)..].to_vec()
}

fn cut(line: &str) -> String {
    if line.chars().count() > LINE_MAX {
        line.chars().take(LINE_MAX).chain(['…']).collect()
    } else {
        line.to_owned()
    }
}

const META_FIELDS: [&str; 12] = ["t", "lvl", "area", "code", "id", "op", "ev", "v", "commit", "os", "arch", "lang"];
/// Version, commit, system and architecture hold digits that the redaction would take out.
const PLAIN_META: [&str; 4] = ["v", "commit", "os", "arch"];

/// A fixed field's value as it may be shown: the right shape and nothing the redaction would change; otherwise `None`.
fn meta_value(redactor: &Redactor, key: &str, value: &serde_json::Value) -> Option<String> {
    // The fixed fields hold codes, names and versions: a value with anything else in it is left out.
    static SAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.:+\- ]{1,64}$").expect("safe pattern"));
    static ISO_TIME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+Z$").expect("time pattern"));
    let text = value.as_str().filter(|v| SAFE.is_match(v))?;
    let fine = if key == "t" { ISO_TIME.is_match(text) } else { PLAIN_META.contains(&key) || redactor.redact(text, 64) == text };
    fine.then(|| text.to_owned())
}

fn json_text(text: &str) -> String {
    serde_json::Value::String(text.to_owned()).to_string()
}

/// A line of app.log again through the redaction: only its free-text fields (they were redacted when written), so the time, code
/// and operation stay readable. A line that is not JSON is redacted whole.
fn app_line(redactor: &Redactor, line: &str) -> String {
    let Ok(serde_json::Value::Object(entry)) = serde_json::from_str::<serde_json::Value>(line) else {
        return cut(&redactor.redact(line, LINE_MAX));
    };
    let mut fields: Vec<String> = Vec::new();
    for key in META_FIELDS {
        if let Some(value) = entry.get(key).and_then(|v| meta_value(redactor, key, v)) {
            fields.push(format!("{}:{}", json_text(key), json_text(&value)));
        }
    }
    for key in ["msg", "stack"] {
        if let Some(text) = entry.get(key).and_then(|v| v.as_str()) {
            fields.push(format!("{}:{}", json_text(key), json_text(&redactor.redact(text, 2048))));
        }
    }
    cut(&format!("{{{}}}", fields.join(",")))
}

/// A line of a log that holds raw text (startup.log, helper.log): everything after the time is redacted. The time in front of a
/// line of startup.log (`  1234 ms  `) and of helper.log (RFC 3339) is kept as it is.
fn raw_line(redactor: &Redactor, line: &str) -> String {
    static TIME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:\s*[0-9]+ ms\s+|[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9:.]+(?:Z|[+-][0-9]{2}:[0-9]{2})\s+)").expect("time prefix")
    });
    let time = TIME.find(line).map_or("", |m| m.as_str());
    cut(&format!("{time}{}", redactor.redact(&line[time.len()..], LINE_MAX)))
}

struct Section {
    title: &'static str,
    lines: Vec<String>,
}

/// The log files of the data folder as redacted lines, oldest first. Never install.log. `all`: the whole logs, not the last lines.
fn sections(redactor: &Redactor, data_dir: &Path, all: bool) -> [Section; 3] {
    let logs = data_dir.join("logs");
    let count = |n: usize| if all { usize::MAX } else { n };
    let app: Vec<String> =
        [logs.join("app.1.log"), logs.join("app.log")].iter().flat_map(|f| read_lines(f)).map(|l| app_line(redactor, &l)).collect();
    let startup: Vec<String> = [logs.join("startup.prev.log"), logs.join("startup.log")]
        .iter()
        .flat_map(|f| read_lines(f))
        .map(|l| raw_line(redactor, &l))
        .collect();
    let helper: Vec<String> = read_lines(&data_dir.join("updates").join("helper.log")).iter().map(|l| raw_line(redactor, l)).collect();
    [
        Section { title: "App log (app.1.log, app.log)", lines: last(&app, count(APP_LOG_LINES)) },
        Section { title: "Startup log (startup.prev.log, startup.log)", lines: last(&startup, count(STARTUP_LOG_LINES)) },
        // The update helper's log is short and always limited, in a saved log too.
        Section { title: "Update helper log (updates/helper.log)", lines: last(&helper, HELPER_LOG_LINES) },
    ]
}

fn section_text(section: &Section) -> String {
    let mut out = vec![format!("{}:", section.title)];
    if section.lines.is_empty() {
        out.push("  (empty)".to_owned());
    }
    out.extend(section.lines.iter().map(|l| format!("  {l}")));
    out.join("\n")
}

fn os_name(platform: &str, release: &str) -> String {
    match platform {
        // The build number is the third number of 10.0.26100: from 22000 on it is Windows 11.
        "windows" => {
            let build = release.split('.').nth(2).and_then(|n| n.parse::<u32>().ok()).unwrap_or(0);
            if build >= 22000 { "Windows 11" } else { "Windows 10" }.to_owned()
        }
        "macos" => "macOS".to_owned(),
        "linux" => "Linux".to_owned(),
        other => other.to_owned(),
    }
}

fn header(f: &Facts) -> String {
    let commit = if f.commit.is_empty() { String::new() } else { format!(" ({})", f.commit) };
    [
        format!("Finora {}{commit}", f.version),
        format!("System: {} ({} {}), {}", os_name(f.platform, f.os_release), f.platform, f.os_release, f.arch),
        format!("Language: {}", f.language),
        format!("Created: {}", iso(f.now_ms)),
    ]
    .join("\n")
}

/// All log files in one redacted text, for "Save log…".
pub fn build_log_text(redactor: &Redactor, f: &Facts) -> String {
    let mut parts = vec![header(f), String::new()];
    for section in &sections(redactor, f.data_dir, true) {
        parts.push(section_text(section));
        parts.push(String::new());
    }
    parts.join("\n").trim_end().to_owned() + "\n"
}

struct Logged {
    time: String,
    id: String,
    op: String,
}

/// The most recent log entry with this public code: when it happened, which error and which operation.
fn logged_error(redactor: &Redactor, data_dir: &Path, code: &str) -> Option<Logged> {
    let logs = data_dir.join("logs");
    let lines: Vec<String> = [logs.join("app.1.log"), logs.join("app.log")].iter().flat_map(|f| read_lines(f)).collect();
    lines.iter().rev().find_map(|line| {
        let entry: serde_json::Value = serde_json::from_str(line).ok()?;
        (entry["code"] == code).then(|| {
            let field = |key: &str| meta_value(redactor, key, &entry[key]).unwrap_or_default();
            Logged { time: field("t"), id: field("id"), op: field("op") }
        })
    })
}

/// The names Finora itself gives to files in these places; any other name could be a person's own and is not shown.
fn own_name(name: &str) -> bool {
    static OWN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"^(?:account\.json\.damaged-[0-9]+|before-[a-z]+-[0-9_-]+(?: ?\([0-9]+\)|-[0-9]+)?\.{TRANSFER_EXTENSION}|[0-9]{{10,}})$"
        ))
        .expect("own name pattern")
    });
    OWN.is_match(name)
}

fn describe(path: &Path) -> String {
    let Ok(meta) = fs::metadata(path) else { return "missing".to_owned() };
    let modified = meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
    if meta.is_dir() {
        format!("folder, modified {}", iso(modified))
    } else {
        format!("{} bytes, modified {}", meta.len(), iso(modified))
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut found: Vec<String> =
        fs::read_dir(dir).map(|d| d.filter_map(|e| e.ok()?.file_name().into_string().ok()).collect()).unwrap_or_default();
    found.sort();
    found
}

/// Which files exist, how big they are and when they changed. Names, sizes and dates only: never what is inside a file.
fn listing(f: &Facts) -> String {
    let dir = f.data_dir;
    let (code, seal) = f.read_failure.unwrap_or(("none", "n/a"));
    let mut lines = vec![
        format!("Finora {} on {} {} ({})", f.version, f.platform, f.arch, f.os_release),
        format!("Created {}", iso(f.now_ms)),
        format!("Error: {code}; seal: {seal}"),
        String::new(),
        "Data folder (names, sizes and dates only):".to_owned(),
    ];
    let damaged = names(dir).into_iter().filter(|n| own_name(n));
    let files = ["account.json", "account.json.tmp", "account.json.bak", "finora.db", "prefs.json"].map(str::to_owned);
    for name in files.into_iter().chain(damaged) {
        lines.push(format!("  {name}: {}", describe(&dir.join(&name))));
    }
    for folder in ["safety-backups", "erased"] {
        lines.push(format!("  {folder}/: {}", describe(&dir.join(folder))));
        let children = names(&dir.join(folder));
        for child in children.iter().take(MAX_LISTED) {
            let shown = if own_name(child) { child.as_str() } else { "[other file]" };
            lines.push(format!("    {shown}: {}", describe(&dir.join(folder).join(child))));
        }
        if children.len() > MAX_LISTED {
            lines.push(format!("    … and {} more", children.len() - MAX_LISTED));
        }
    }
    lines.join("\n")
}

fn indent(text: &str) -> String {
    text.lines().map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n")
}

/// The whole text of a problem report. Nothing in it is sent anywhere by itself.
pub fn build_report(redactor: &Redactor, f: &Facts, code: Option<&str>, user_text: &str) -> String {
    let code = code.filter(|c| is_code_shaped(c));
    let logged = code.and_then(|c| logged_error(redactor, f.data_dir, c));
    let text = redactor.redact(user_text.trim(), USER_TEXT_MAX);
    let or_unknown = |s: Option<&String>| s.filter(|s| !s.is_empty()).cloned().unwrap_or_else(|| "unknown".to_owned());
    let s = f.settings;
    let mut parts = vec![
        "Problem report".to_owned(),
        String::new(),
        header(f),
        String::new(),
        "Error:".to_owned(),
        format!("  Code: {}", code.unwrap_or("none")),
        format!("  Internal code: {}", or_unknown(logged.as_ref().map(|l| &l.id))),
        format!("  Time: {}", or_unknown(logged.as_ref().map(|l| &l.time))),
        format!("  Operation: {}", or_unknown(logged.as_ref().map(|l| &l.op))),
        String::new(),
        "What happened (written by the person):".to_owned(),
        if text.is_empty() { "  (nothing written)".to_owned() } else { indent(&text) },
        String::new(),
        "Settings (kinds only):".to_owned(),
        format!("  Assistant: {}", s.assistant),
        format!("  Assistant provider: {}", s.provider),
        format!("  Sync: {}", s.sync),
        format!("  Two-step sign-in: {}", s.two_factor),
        format!("  Device unlock: {}", s.device_unlock),
        String::new(),
        listing(f),
        String::new(),
    ];
    for section in &sections(redactor, f.data_dir, false) {
        parts.push(section_text(section));
        parts.push(String::new());
    }
    parts.join("\n").trim_end().to_owned() + "\n"
}

/// `URLSearchParams` encoding with `%20` for a space.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || b"*-._".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// What may be in the address from a version or a system name: plain characters, not long.
fn plain(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii_alphanumeric() || " .-+_()".contains(*c)).take(40).collect()
}

/// The address of the new-issue page of the project with the form filled in: a short title, the code, version and system, never log
/// lines and never what the person wrote (that stays in the report file). The person adds the saved report and sends it from their
/// own GitHub account.
pub fn build_issue_url(f: &Facts, code: Option<&str>) -> String {
    let code = code.filter(|c| is_code_shaped(c));
    let version = plain(f.version);
    let os = plain(&format!("{} {}", os_name(f.platform, f.os_release), f.arch));
    let title = format!("{} · {version} · {os}", code.unwrap_or("Problem"));
    let query = [
        ("template", "problem-report.yml"),
        ("title", title.as_str()),
        ("code", code.unwrap_or("none")),
        ("version", version.as_str()),
        ("os", os.as_str()),
        ("attach", "Attach the report file you saved."),
    ]
    .map(|(k, v)| format!("{k}={}", encode(v)))
    .join("&");
    let url = format!("{ISSUES_NEW_URL}?{query}");
    if url.len() <= ISSUE_URL_MAX {
        url
    } else {
        format!("{ISSUES_NEW_URL}?template=problem-report.yml")
    }
}

/// The version of the operating system as the system tells it (`10.0.26100`, `6.12.0`), `unknown` when it does not, never more than
/// digits, letters and a few marks.
pub fn os_release() -> String {
    let raw = os_release_raw().unwrap_or_default();
    let clean: String = raw.trim().chars().filter(|c| c.is_ascii_alphanumeric() || ".-+_".contains(*c)).take(64).collect();
    if clean.is_empty() {
        "unknown".to_owned()
    } else {
        clean
    }
}

#[cfg(target_os = "linux")]
fn os_release_raw() -> Option<String> {
    fs::read_to_string("/proc/sys/kernel/osrelease").ok()
}

#[cfg(target_os = "macos")]
fn os_release_raw() -> Option<String> {
    let out = std::process::Command::new("sw_vers").arg("-productVersion").output().ok()?;
    String::from_utf8(out.stdout).ok()
}

/// `cmd /C ver` prints `Microsoft Windows [Version 10.0.26100.1234]`; the build number is all that is needed.
#[cfg(windows)]
fn os_release_raw() -> Option<String> {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW: no console flashes up.
    let out = std::process::Command::new("cmd").args(["/C", "ver"]).creation_flags(0x0800_0000).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let version = text.split("Version ").nth(1)?.split(']').next()?;
    Some(version.to_owned())
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn os_release_raw() -> Option<String> {
    None
}

/// The processor architecture as the Electron app names it.
pub fn arch_name() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}
