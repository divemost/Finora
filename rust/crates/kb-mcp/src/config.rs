//! Adding Kasboek to (or removing it from) Claude Desktop's claude_desktop_config.json without touching anything else in it
//! (src/core/mcp-config.ts). Pure functions on the text of the file, apart from the search for the file: the caller reads,
//! backs up and writes it. The text written is the text the TypeScript app writes: two-space indent, a closing newline, every
//! other key and its place kept.
use crate::jsjson;
use serde_json::{Map, Value};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// A failure with the code the screens know (`mcp.config_invalid`, `mcp.no_desktop`, ...) and its English text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpError {
    pub code: &'static str,
    pub message: String,
}

impl McpError {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}

/// What Claude is told to start: the helper program and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerEntry {
    pub command: String,
    pub args: Vec<String>,
}

impl ServerEntry {
    /// `{"command", "args"}`, in this order: the order decides whether an entry is the current one.
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("command".into(), Value::String(self.command.clone()));
        map.insert("args".into(), Value::Array(self.args.iter().cloned().map(Value::String).collect()));
        Value::Object(map)
    }
}

/// Whether Claude Desktop or Claude Code has Kasboek, and with this installation's helper and data folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryState {
    Absent,
    Current,
    Outdated,
}

impl EntryState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Absent => "absent",
            Self::Current => "current",
            Self::Outdated => "outdated",
        }
    }
}

fn invalid(message: &str) -> McpError {
    McpError::new("mcp.config_invalid", message)
}

/// `String.prototype.trim` of JavaScript: its white space includes the byte order mark and leaves out U+0085.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}')
}

fn parse(text: Option<&str>) -> Result<Map<String, Value>, McpError> {
    let Some(text) = text.filter(|t| !js_trim(t).is_empty()) else { return Ok(Map::new()) };
    let data: Value = serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).map_err(|_| {
        invalid("Claude Desktop’s config file isn’t valid JSON, so Kasboek left it alone. Fix or remove it, then try again.")
    })?;
    match data {
        Value::Object(map) => Ok(map),
        _ => Err(invalid("Claude Desktop’s config file has an unexpected shape, so Kasboek left it alone.")),
    }
}

fn servers(config: &Map<String, Value>) -> Result<Map<String, Value>, McpError> {
    match config.get("mcpServers") {
        None => Ok(Map::new()),
        Some(Value::Object(map)) => Ok(map.clone()),
        Some(_) => Err(invalid("“mcpServers” in Claude Desktop’s config isn’t a list of servers, so Kasboek left it alone.")),
    }
}

/// JavaScript truthiness of a parsed JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// Whether the file text has `mcpServers.kasboek`, and whether it is `entry` (the same text, key order included). A file that
/// cannot be read as a config counts as absent.
pub fn desktop_entry_state(text: Option<&str>, entry: &ServerEntry) -> EntryState {
    let Ok(config) = parse(text) else { return EntryState::Absent };
    let Ok(map) = servers(&config) else { return EntryState::Absent };
    let Some(current) = map.get("kasboek").filter(|v| truthy(v)) else { return EntryState::Absent };
    if jsjson::stringify(current, None) == jsjson::stringify(&entry.to_value(), None) {
        EntryState::Current
    } else {
        EntryState::Outdated
    }
}

/// Claude Code: whether `claude mcp get kasboek` succeeded (`ok`) and whether what it prints names this installation's helper
/// and data folder. Paths are compared ignoring case and slash direction.
pub fn code_entry_state(ok: bool, out: &str, entry: &ServerEntry) -> EntryState {
    if !ok {
        return EntryState::Absent;
    }
    let norm = |s: &str| s.replace('\\', "/").to_lowercase();
    let text = norm(out);
    if std::iter::once(&entry.command).chain(&entry.args).all(|part| text.contains(&norm(part))) {
        EntryState::Current
    } else {
        EntryState::Outdated
    }
}

/// Windows: whether a running claude.exe is Claude Desktop. Claude Code's own command is also called claude.exe, so the folder
/// decides: Claude Code lives in ~\.local\bin (or an npm folder), Claude Desktop in its app folder (AnthropicClaude, the
/// Store's WindowsApps, ...). An unknown path (no permission to read it) counts as Claude Desktop: the person then gets a
/// warning they can skip.
pub fn is_claude_desktop_process(path: Option<&str>) -> bool {
    let Some(path) = path.filter(|p| !p.is_empty()) else { return true };
    let p = path.replace('/', "\\").to_lowercase();
    !["\\.local\\bin\\", "\\npm\\", "\\node_modules\\", "\\.claude\\"].iter().any(|part| p.contains(part))
}

fn pretty(config: Map<String, Value>) -> String {
    jsjson::stringify(&Value::Object(config), Some(2)) + "\n"
}

/// The new file text with `mcpServers.kasboek` set; everything else is kept as it was.
pub fn with_kasboek(text: Option<&str>, entry: &ServerEntry) -> Result<String, McpError> {
    let mut config = parse(text)?;
    let mut map = servers(&config)?;
    map.insert("kasboek".into(), entry.to_value());
    config.insert("mcpServers".into(), Value::Object(map));
    Ok(pretty(config))
}

/// The new file text without `mcpServers.kasboek` (an empty `mcpServers` is added when there was none).
pub fn without_kasboek(text: Option<&str>) -> Result<String, McpError> {
    let mut config = parse(text)?;
    let mut map = servers(&config)?;
    map.shift_remove("kasboek");
    config.insert("mcpServers".into(), Value::Object(map));
    Ok(pretty(config))
}

const CONFIG: &str = "claude_desktop_config.json";

/// Subfolders of `dir` whose name matches, or none when `dir` can't be read.
fn subdirs(dir: &Path, name: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    read.filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| e.file_name().to_str().is_some_and(&name))
        .map(|e| e.path())
        .collect()
}

/// Claude Desktop's config files; the first is the one it reads. On Windows the location depends on how Claude Desktop was
/// installed: newer versions keep their data in %LOCALAPPDATA%\Claude-Data\claude_<id>, an app-package (MSIX) install in its
/// private copy of AppData (%LOCALAPPDATA%\Packages\Claude_<id>\LocalCache\Roaming\Claude), older versions in %APPDATA%\Claude.
/// Every copy that exists is updated, so whichever one Claude reads has Kasboek. Linux has no official Claude Desktop; offered
/// only if the folder exists. `os` is `std::env::consts::OS`.
pub fn claude_desktop_config_paths(os: &str, var: impl Fn(&str) -> Option<OsString>, home: &Path) -> Vec<PathBuf> {
    match os {
        "windows" => {
            let local = var("LOCALAPPDATA").map_or_else(|| home.join("AppData").join("Local"), PathBuf::from);
            let roaming = var("APPDATA").map_or_else(|| home.join("AppData").join("Roaming"), PathBuf::from).join("Claude").join(CONFIG);
            let starts = |name: &str, prefix: &str| name.to_ascii_lowercase().starts_with(prefix);
            let data_dirs =
                subdirs(&local.join("Claude-Data"), |n| starts(n, "claude")).into_iter().flat_map(|d| [d.clone(), d.join("Claude")]);
            let package_dirs = subdirs(&local.join("Packages"), |n| starts(n, "claude_") || starts(n, "anthropic.claude_"))
                .into_iter()
                .map(|d| d.join("LocalCache").join("Roaming").join("Claude"));
            let mut found: Vec<(PathBuf, std::time::SystemTime)> = data_dirs
                .chain(package_dirs)
                .map(|d| d.join(CONFIG))
                .filter(|f| f.exists())
                .map(|f| {
                    let modified = std::fs::metadata(&f).and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
                    (f, modified)
                })
                .collect();
            // The most recently changed file first: that is the copy Claude Desktop uses.
            found.sort_by_key(|f| std::cmp::Reverse(f.1));
            let mut all: Vec<PathBuf> = Vec::new();
            for path in found.into_iter().map(|(f, _)| f).chain(std::iter::once(roaming)) {
                if !all.contains(&path) {
                    all.push(path);
                }
            }
            all
        }
        "macos" => vec![home.join("Library").join("Application Support").join("Claude").join(CONFIG)],
        _ => {
            let dir = var("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from).join("Claude");
            if dir.exists() {
                vec![dir.join(CONFIG)]
            } else {
                Vec::new()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry() -> ServerEntry {
        ServerEntry { command: "/opt/Kasboek/resources/kasboek-mcp".into(), args: vec!["--data-dir".into(), "/data".into()] }
    }

    #[test]
    fn adding_keeps_every_other_key_and_the_order() {
        let before = "{\n  \"theme\": \"dark\",\n  \"mcpServers\": {\n    \"other\": {\n      \"command\": \"x\"\n    }\n  },\n  \"last\": [1, 2]\n}";
        let after = with_kasboek(Some(before), &entry()).unwrap();
        assert_eq!(
            after,
            "{\n  \"theme\": \"dark\",\n  \"mcpServers\": {\n    \"other\": {\n      \"command\": \"x\"\n    },\n    \"kasboek\": {\n      \"command\": \"/opt/Kasboek/resources/kasboek-mcp\",\n      \"args\": [\n        \"--data-dir\",\n        \"/data\"\n      ]\n    }\n  },\n  \"last\": [\n    1,\n    2\n  ]\n}\n"
        );
    }

    #[test]
    fn adding_to_nothing_or_an_empty_file_makes_a_new_config() {
        for text in [None, Some(""), Some("  \n"), Some("\u{feff}")] {
            let after = with_kasboek(text, &entry()).unwrap();
            assert!(after.starts_with("{\n  \"mcpServers\": {\n    \"kasboek\": {"), "{text:?}");
        }
        assert_eq!(without_kasboek(None).unwrap(), "{\n  \"mcpServers\": {}\n}\n");
    }

    #[test]
    fn adding_twice_gives_the_same_text_and_an_old_entry_keeps_its_place() {
        let once = with_kasboek(Some("{\"mcpServers\":{\"kasboek\":{\"command\":\"old\"},\"b\":1},\"z\":0}"), &entry()).unwrap();
        assert!(once.find("\"kasboek\"").unwrap() < once.find("\"b\"").unwrap());
        assert_eq!(with_kasboek(Some(&once), &entry()).unwrap(), once);
    }

    #[test]
    fn removing_keeps_the_order_of_the_rest() {
        let text = "{\"mcpServers\":{\"a\":1,\"kasboek\":{},\"b\":2},\"x\":true}";
        assert_eq!(without_kasboek(Some(text)).unwrap(), "{\n  \"mcpServers\": {\n    \"a\": 1,\n    \"b\": 2\n  },\n  \"x\": true\n}\n");
    }

    #[test]
    fn a_byte_order_mark_is_dropped_and_other_shapes_are_refused() {
        assert!(with_kasboek(Some("\u{feff}{\"a\":1}"), &entry()).unwrap().starts_with("{\n  \"a\": 1,"));
        for bad in ["{nope", "[]", "null", "3", "\"x\""] {
            assert_eq!(with_kasboek(Some(bad), &entry()).unwrap_err().code, "mcp.config_invalid", "{bad}");
        }
        for bad in ["{\"mcpServers\":null}", "{\"mcpServers\":[]}", "{\"mcpServers\":\"x\"}", "{\"mcpServers\":0}"] {
            assert_eq!(without_kasboek(Some(bad)).unwrap_err().code, "mcp.config_invalid", "{bad}");
        }
    }

    #[test]
    fn the_state_of_the_desktop_entry() {
        let e = entry();
        let current = with_kasboek(None, &e).unwrap();
        assert_eq!(desktop_entry_state(Some(&current), &e), EntryState::Current);
        assert_eq!(desktop_entry_state(None, &e), EntryState::Absent);
        assert_eq!(desktop_entry_state(Some("{broken"), &e), EntryState::Absent);
        assert_eq!(desktop_entry_state(Some("{\"mcpServers\":{\"kasboek\":null}}"), &e), EntryState::Absent);
        assert_eq!(desktop_entry_state(Some("{\"mcpServers\":{\"kasboek\":{\"command\":\"x\",\"args\":[]}}}"), &e), EntryState::Outdated);
        // The same facts in another key order are another text, so not the current entry.
        let swapped =
            "{\"mcpServers\":{\"kasboek\":{\"args\":[\"--data-dir\",\"/data\"],\"command\":\"/opt/Kasboek/resources/kasboek-mcp\"}}}";
        assert_eq!(desktop_entry_state(Some(swapped), &e), EntryState::Outdated);
    }

    #[test]
    fn the_state_of_the_code_entry_ignores_case_and_slash_direction() {
        let e = ServerEntry { command: "C:\\Kasboek\\kasboek-mcp.exe".into(), args: vec!["--data-dir".into(), "D:\\Data".into()] };
        assert_eq!(code_entry_state(false, "", &e), EntryState::Absent);
        assert_eq!(code_entry_state(true, "Command: c:/kasboek/KASBOEK-MCP.exe --data-dir d:/data", &e), EntryState::Current);
        assert_eq!(code_entry_state(true, "Command: c:/other/kasboek-mcp.exe --data-dir d:/data", &e), EntryState::Outdated);
    }

    #[test]
    fn claude_code_is_not_claude_desktop() {
        assert!(!is_claude_desktop_process(Some("C:\\Users\\a\\.local\\bin\\claude.exe")));
        assert!(!is_claude_desktop_process(Some("C:/Users/a/AppData/Roaming/npm/claude.exe")));
        assert!(is_claude_desktop_process(Some("C:\\Users\\a\\AppData\\Local\\AnthropicClaude\\claude.exe")));
        assert!(is_claude_desktop_process(None));
        assert!(is_claude_desktop_process(Some("")));
    }

    #[test]
    fn the_config_paths_of_each_system() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let none = |_: &str| None;
        // Linux: only when the folder exists.
        assert!(claude_desktop_config_paths("linux", none, home).is_empty());
        std::fs::create_dir_all(home.join(".config").join("Claude")).unwrap();
        assert_eq!(claude_desktop_config_paths("linux", none, home), [home.join(".config").join("Claude").join(CONFIG)]);
        assert_eq!(
            claude_desktop_config_paths("macos", none, home),
            [home.join("Library").join("Application Support").join("Claude").join(CONFIG)]
        );
        // Windows: every copy that exists, the newest first, then the classic place.
        let local = home.join("AppData").join("Local");
        let old = local.join("Claude-Data").join("claude_a");
        let new = local.join("Packages").join("Claude_b").join("LocalCache").join("Roaming").join("Claude");
        for d in [&old, &new] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(old.join(CONFIG), "{}").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(new.join(CONFIG), "{}").unwrap();
        let roaming = home.join("AppData").join("Roaming").join("Claude").join(CONFIG);
        assert_eq!(claude_desktop_config_paths("windows", none, home), [new.join(CONFIG), old.join(CONFIG), roaming]);
    }
}
