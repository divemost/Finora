//! The app log: `<data folder>/logs/app.log` (and `app.1.log`, the file before the last rotation). JSON lines: one session-start
//! line, then one line per failed operation or other problem. Port of src/main/applog.ts of the Electron app.
//!
//! The log only ever gets what [`Event`] holds: a public error code, the operation's name (only when it is an operation of the
//! contract), the area and the error message, redacted by `kb_core::redact` and cut to 300 characters. Never the input or the
//! result of an operation, prompts, answers or file contents. Nothing is sent anywhere. A file is moved to `app.1.log` at 512 KB
//! (1 MB in all); a line is at most 1 KB. On Unix the files are 0600 and the folder 0700.
use kb_core::error_codes;
use kb_core::redact::Redactor;
use kb_service::{AppError, OpLog};
use serde_json::{Map, Value};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A file is moved to app.1.log when it reaches this size, so the two files together stay under 1 MB.
pub const ROTATE_BYTES: u64 = 512 * 1024;
/// One entry (one line, with its line end) never gets longer than this.
pub const ENTRY_BYTES: usize = 1024;
const MESSAGE_CHARS: usize = 300;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Warn,
    Error,
}

impl Level {
    fn name(self) -> &'static str {
        match self {
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// What may be logged: nothing else gets in.
pub struct Event<'a> {
    pub lvl: Level,
    /// `ipc`, `sync`, `fx`, `backup`, `mcp`, `tray` or `startup`.
    pub area: &'a str,
    /// The internal error code (`auth.failed`); the log holds its public code and, for support, this one too.
    pub code: Option<&'a str>,
    pub op: Option<&'a str>,
    pub err: Option<&'a str>,
}

pub struct Options {
    /// The folder for app.log and app.1.log (made when missing).
    pub dir: PathBuf,
    pub version: String,
    pub commit: String,
    pub os: String,
    pub arch: String,
    pub lang: String,
    /// Home folders to take out of messages.
    pub homes: Vec<String>,
    /// Milliseconds since the epoch; the system clock when `None` (a test sets it).
    pub now_ms: Option<fn() -> i64>,
}

struct State {
    size: u64,
    usable: bool,
}

pub struct AppLog {
    file: PathBuf,
    prev: PathBuf,
    redactor: Redactor,
    now_ms: fn() -> i64,
    state: Mutex<State>,
}

/// The text of a system error for the `err` of an [`Event`]: its kind and number, never its message (that names files).
#[allow(dead_code)] // for the callers that log system errors (sync, backup, tray): none yet
pub fn system_error_text(e: &std::io::Error) -> String {
    match e.raw_os_error() {
        Some(n) => format!("{:?} os error {n}", e.kind()),
        None => format!("{:?}", e.kind()),
    }
}

/// Makes `dir` (and its parents), readable by the owner only on Unix.
pub fn make_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Opens `path` for appending (or for writing from scratch when `truncate`); a new file is 0600 on Unix.
pub fn open_private(path: &Path, truncate: bool) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.create(true);
    if truncate {
        options.write(true).truncate(true);
    } else {
        options.append(true);
    }
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Makes a file that already exists readable by the owner only (Unix).
pub fn restrict_file(path: &Path) {
    #[cfg(unix)]
    if path.exists() {
        let _ = std::fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o600));
    }
    #[cfg(not(unix))]
    let _ = path;
}

fn system_now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// The first `n` characters of `text`.
fn first_chars(text: &str, n: usize) -> String {
    text.chars().take(n).collect()
}

/// The line for an entry, the message cut down until it fits in one entry.
pub fn entry_line(mut entry: Map<String, Value>) -> String {
    let mut line = Value::Object(entry.clone()).to_string();
    while line.len() + 1 > ENTRY_BYTES {
        let Some(Value::String(msg)) = entry.get("msg").cloned() else { break };
        if msg.chars().count() <= 16 {
            entry.remove("msg");
        } else {
            entry.insert("msg".into(), Value::String(first_chars(&msg, msg.chars().count() / 2)));
        }
        line = Value::Object(entry.clone()).to_string();
    }
    line + "\n"
}

impl AppLog {
    /// Opens the log: writes the session-start line. Never fails: a log that can't be written is silent.
    pub fn start(options: Options) -> Self {
        let file = options.dir.join("app.log");
        let prev = options.dir.join("app.1.log");
        let usable = make_private_dir(&options.dir).is_ok();
        restrict_file(&file);
        restrict_file(&prev);
        let size = std::fs::metadata(&file).map_or(0, |m| m.len());
        let mut homes = options.homes;
        homes.extend(["HOME", "USERPROFILE"].iter().filter_map(|v| std::env::var(v).ok()));
        let log = Self {
            file,
            prev,
            redactor: Redactor::new(&homes),
            now_ms: options.now_ms.unwrap_or(system_now_ms),
            state: Mutex::new(State { size, usable }),
        };
        let mut start = log.base("info");
        for (k, v) in [
            ("ev", "start"),
            ("v", &options.version),
            ("commit", &options.commit),
            ("os", &options.os),
            ("arch", &options.arch),
            ("lang", &options.lang),
        ] {
            start.insert(k.into(), Value::String(v.into()));
        }
        log.write(&entry_line(start));
        log
    }

    fn base(&self, lvl: &str) -> Map<String, Value> {
        let mut entry = Map::new();
        entry.insert("t".into(), Value::String(kb_session::time::iso((self.now_ms)())));
        entry.insert("lvl".into(), Value::String(lvl.into()));
        entry
    }

    /// Writes one event. Never fails.
    pub fn event(&self, event: Event) {
        let mut entry = self.base(event.lvl.name());
        entry.insert("area".into(), Value::String(event.area.into()));
        if let Some(code) = event.code {
            entry.insert("code".into(), Value::String(error_codes::public(code).into()));
            entry.insert("id".into(), Value::String(first_chars(code, 64)));
        }
        // Only the name of an operation of the contract: anything else could be text of the person.
        if let Some(op) = event.op.filter(|op| kb_core::table::OPS.iter().any(|(name, ..)| name == op)) {
            entry.insert("op".into(), Value::String(first_chars(op, 64)));
        }
        if let Some(err) = event.err {
            entry.insert("msg".into(), Value::String(self.redactor.redact(err, MESSAGE_CHARS)));
        }
        self.write(&entry_line(entry));
    }

    fn write(&self, line: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.usable {
            return;
        }
        if state.size >= ROTATE_BYTES {
            // The old log is kept as app.1.log; the new one starts empty. A file that can't be moved is emptied instead.
            let _ = std::fs::rename(&self.file, &self.prev);
            let _ = open_private(&self.file, true);
            restrict_file(&self.prev);
            state.size = std::fs::metadata(&self.file).map_or(0, |m| m.len());
            // The old file could not be moved away or emptied: stop for this session rather than let it grow.
            if state.size >= ROTATE_BYTES {
                state.usable = false;
                return;
            }
        }
        if open_private(&self.file, false).and_then(|mut f| f.write_all(line.as_bytes())).is_ok() {
            state.size += line.len() as u64;
        }
    }
}

/// A failed operation: a warning for a registered code, an error for `op.failed` and for a code nobody registered.
impl OpLog for AppLog {
    fn failed(&self, op: &str, error: &AppError) {
        // The message goes only into the log, where it is redacted.
        let AppError { code, message, .. } = error;
        let unregistered = error_codes::public(code) == error_codes::UNREGISTERED;
        let lvl = if code == "op.failed" || unregistered { Level::Error } else { Level::Warn };
        self.event(Event { lvl, area: "ipc", code: Some(code), op: Some(op), err: Some(message) });
    }
}

#[cfg(test)]
mod tests;
