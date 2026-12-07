//! `kb-cli scenario file.json`: runs a scenario through `kb_core::dispatch` on a fresh encrypted database, and prints every
//! step's result plus a dump of all tables. The TypeScript runner (rust/parity/scenario-runner.ts) does the same through
//! the app's own `dispatch`, and the parity suite compares the two outputs.
//!
//! Scenario: `{"name", "clock": "2026-11-14T10:00:00Z", "languages": ["en"], "prefs": "<prefs.json text>" | null,
//! "steps": [{"op", "input", "actor"?}], "service"?, "dialogs"?, "http"?, "readFiles"?}`. Steps whose op starts with `@` are harness steps: `@lock` and `@unlock` (the
//! session), `@sql` (`{"sql"}`: seed invented rows), `@fxReload` (after `@sql` changed `fx_rates`) and
//! `@resetImportedSettings` (`{"keepSyncKey"?, "assistantOff"?}`).
//!
//! Masked in the output, because they are random or depend on the wall clock: `uid` values (32 hex digits), every column
//! named `at` or ending in `_at`, and the keys `createdAt` / `updatedAt` / `committedAt` and `sessionId` of results. A string
//! `"$session"` in the input of a step stands for the `sessionId` the latest result had (the id of the open import), `"$token"`
//! for the `token` of the latest result that had one (a picked file), and `"$totp"` for the 6-digit code, at the scenario's
//! clock, of the `secret` the latest result had (`auth.totpBegin`; Rust side only). A `token` of a result is printed as
//! `<token>`. `"$custom"` stands for the id of the latest custom AI provider a result named in `aiProvider`; that random id (`custom-` and
//! 12 hex digits) is printed as `custom-<id>`. `"$confirm"` stands for the id of the change the assistant's chat is waiting on (the latest
//! `confirm` message with the state `pending` a result showed); the ids of the chat's messages are printed as `<id>`. The step
//! A step with `"quiet": true` has only its success compared (its answer depends on how far the assistant's turn on another thread has got).
//! `@settle {"until"?: "text"}` waits until the assistant's answer is over, or waits for approval, or (`until: text`) has some text; a recorded
//! answer with `"hang": true` keeps its stream open after its events until it is cancelled. The step `@clock {"at": "2026-11-14T10:00:00Z"}` moves the clock of a service scenario. The random `transfer_pair` keys are
//! numbered in order of first appearance (`<pair 1>`), so which rows share a pair is still compared.
//!
//! Desktop and network (plan section 11, O0), served identically by the TypeScript runner: `"service": true` runs the steps
//! through a `kb_service::CoreService` (service operations on job threads, then `auth.*`, then kb-core) instead of a bare
//! `Core`; `"dialogs": [path | null, ...]` answers the file dialogs in the order they are opened (`null` cancels);
//! `"http": [{"url", "status"?, "body"? | "sse"? | "bodyBase64"?}, ...]` answers the requests in order (a request for another URL fails), and
//! the requests seen are printed as `requests` (`method`, `url`, `body`); `"readFiles": [path, ...]` prints those files as
//! `files` (null when missing). `"exec": [{"ok"?, "out"?, "err"?}, ...]` answers the programs the MCP setup runs (`claude`, in order; an
//! empty list runs nothing), the runs seen are printed as `commands` (`file`, `args`), and it puts the scenario on an invented
//! computer: the home folder is `$tmp/home`, no `PATH`, the helper program is `$tmp/resources/finora-mcp`, and the app counts as
//! installed. The harness step `@writeFile {"path", "text"}` writes (or, with a null `text`, deletes) a file, to set up Claude's
//! files. `"platform": "linux"` and `"arch": "x64"` are read by the TypeScript spec only (the scenario runs on that system and processor alone). In every string of the scenario `$tmp` is the scenario's temporary folder, and in every string
//! of a result that folder is printed as `$tmp` again. A service scenario runs `@lock` and `@unlock` as `auth.lock` and
//! `auth.unlock`, and every step as the person (`actor` is refused); `lastAuth` is left out of the printed prefs.json.
use crate::commands::CliError;
use kb_core::backup_tiers::{FixedZone, LocalZone};
use kb_core::{Actor, Core, CoreConfig, FixedClock, SeededRng};
use kb_db::{Cell, DbKey, OpenOptions, SqliteStore, Store};
use kb_service::{
    block_on, AppService, CoreService, ExecOutput, FakeDesktop, FakeExec, FakeHttp, McpEnv, McpSetup, OsZone, Recorded, DEMO_PASSWORD,
};
use kb_session::time::ManualClock;
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// An invented key that protects nothing.
const KEY_HEX: &str = "5a5a5a5a5a5a5a5a00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff";

fn fail<T>(message: impl ToString) -> Result<T, CliError> {
    Err(CliError { code: "scenario".into(), message: message.to_string() })
}

/// `2026-11-14T10:00:00Z` to milliseconds since the epoch.
fn parse_clock(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    let num = |from: usize, to: usize| text.get(from..to)?.parse::<i64>().ok();
    if b.len() != 20 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'Z' {
        return None;
    }
    let (y, m, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + num(11, 13)?) * 60 + num(14, 16)?) * 60_000 + num(17, 19)? * 1000)
}

fn actor(name: Option<&str>) -> Result<Actor, CliError> {
    match name {
        None | Some("user") => Ok(Actor::User),
        Some("assistant") => Ok(Actor::Assistant),
        Some("system") => Ok(Actor::System),
        Some(other) => fail(format!("unknown actor {other}")),
    }
}

/// Replaces every run of exactly `len` lower-case hex digits by `label`.
fn mask_run(text: &str, len: usize, label: &str) -> String {
    let is_hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for c in text.chars().chain(std::iter::once('\0')) {
        if is_hex(c) {
            run.push(c);
            continue;
        }
        out.push_str(if run.len() == len { label } else { &run });
        run.clear();
        out.push(c);
    }
    out.pop();
    out
}

/// Replaces every run of exactly 32 lower-case hex digits by `<uid>`.
fn mask_uid(text: &str) -> String {
    mask_run(text, 32, "<uid>")
}

/// The sync tables and the secrets hold the random id of this computer (16 hex digits) and the sync key (64): masked there.
fn mask_sync(text: &str) -> String {
    mask_run(&mask_run(text, 16, "<device>"), 64, "<key>")
}

/// The id of a custom AI provider is random (`custom-` and 12 hex digits): printed as `custom-<id>`.
fn mask_custom(text: &str) -> String {
    let is_hex = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("custom-") {
        let (before, tail) = rest.split_at(at + "custom-".len());
        let hex = tail.chars().take_while(|c| is_hex(*c)).count();
        out.push_str(before);
        if hex == 12 {
            out.push_str("<id>");
            rest = &tail[12..];
        } else {
            rest = tail;
        }
    }
    out.push_str(rest);
    out
}

fn is_time_column(name: &str) -> bool {
    name == "at" || name.ends_with("_at")
}

fn cell_json(cell: &Cell, column: &str) -> Value {
    match cell {
        Cell::Null => Value::Null,
        Cell::Int(_) | Cell::Real(_) | Cell::Blob(_) if is_time_column(column) => json!("<time>"),
        Cell::Int(i) => json!(i),
        Cell::Real(r) => kb_core::numbers::js_number(*r),
        Cell::Text(_) if is_time_column(column) => json!("<time>"),
        Cell::Text(t) => json!(mask_custom(&mask_uid(t))),
        Cell::Blob(b) => json!(hex::encode(b)),
    }
}

/// `createdAt`, `updatedAt` and `committedAt` of a result are wall-clock times, and a `sessionId` is random.
fn mask_result(value: &mut Value) {
    match value {
        Value::Object(map) => {
            // The keys too: `aiProviders` is keyed by the (random) id of a custom provider.
            let old = std::mem::take(map);
            // The id of a message of the assistant's chat is random.
            let is_message = old.get("role").is_some_and(Value::is_string);
            for (key, mut v) in old {
                if key == "id" && is_message && v.is_string() {
                    v = json!("<id>");
                } else if (key == "createdAt" || key == "updatedAt" || key == "committedAt") && v.is_string() {
                    v = json!("<time>");
                } else if key == "sessionId" && v.is_string() {
                    v = json!("<session>");
                } else if key == "token" && v.is_string() {
                    v = json!("<token>");
                } else {
                    mask_result(&mut v);
                }
                map.insert(mask_custom(&key), v);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(mask_result),
        Value::String(text) => {
            *text = if text.len() == 16 && mask_run(text, 16, "").is_empty() { "<device>".to_owned() } else { mask_custom(text) };
        }
        _ => {}
    }
}

/// What a later step can name of an earlier result: the open import (`"$session"`), the file a transfer pick or backup pick
/// handed back (`"$token"`), the latest custom AI provider a result named in `aiProvider` (`"$custom"`) and the 6-digit code of
/// the latest 2FA secret at the scenario's clock (`"$totp"`).
#[derive(Default)]
struct Vars {
    session: Option<String>,
    token: Option<String>,
    custom: Option<String>,
    confirm: Option<String>,
    totp_secret: Option<String>,
    now_ms: i64,
}

impl Vars {
    /// Takes what the result of a step offers.
    fn learn(&mut self, data: &Value) {
        let text = |key: &str| data.get(key).and_then(Value::as_str).map(str::to_owned);
        self.session = text("sessionId").or(self.session.take());
        self.token = text("token").or(self.token.take());
        let provider = text("aiProvider").filter(|p| mask_custom(p) != *p);
        self.custom = provider.or(self.custom.take());
        let pending = data.get("messages").and_then(Value::as_array).and_then(|all| {
            all.iter().rev().find(|m| m["role"] == "confirm" && m["state"] == "pending").and_then(|m| m["id"].as_str().map(str::to_owned))
        });
        self.confirm = pending.or(self.confirm.take());
        self.totp_secret = text("secret").map(|s| s.replace(' ', "")).or(self.totp_secret.take());
    }

    fn totp(&self) -> Option<String> {
        kb_crypto::totp::totp_at(self.totp_secret.as_deref()?, self.now_ms.div_euclid(1000), 6).ok()
    }
}

/// Replaces the strings `"$session"`, `"$token"`, `"$custom"` and `"$totp"` anywhere in an input.
fn with_vars(value: &mut Value, vars: &Vars) {
    let text = |v: &Option<String>| v.as_ref().map_or(Value::Null, |t| json!(t));
    match value {
        Value::String(s) if s == "$session" => *value = text(&vars.session),
        Value::String(s) if s == "$token" => *value = text(&vars.token),
        Value::String(s) if s == "$custom" => *value = text(&vars.custom),
        Value::String(s) if s == "$confirm" => *value = text(&vars.confirm),
        Value::String(s) if s == "$totp" => *value = text(&vars.totp()),
        Value::Array(items) => items.iter_mut().for_each(|v| with_vars(v, vars)),
        Value::Object(map) => map.values_mut().for_each(|v| with_vars(v, vars)),
        _ => {}
    }
}

fn result_json(result: Result<Value, kb_core::AppError>) -> Value {
    match result {
        Ok(mut data) => {
            mask_result(&mut data);
            json!({ "ok": true, "data": data })
        }
        Err(e) => json!({ "ok": false, "error": e.to_json() }),
    }
}

fn dump(store: &SqliteStore) -> Result<Value, CliError> {
    let mut tables = Map::new();
    for t in store.dump_tables()? {
        let mut pairs: Vec<&str> = Vec::new();
        let rows: Vec<Value> = t
            .rows
            .iter()
            .map(|row| {
                Value::Array(
                    row.iter()
                        .zip(&t.columns)
                        .map(|(cell, column)| match cell {
                            Cell::Text(key) if t.name == "transactions" && column == "transfer_pair" => {
                                let at = pairs.iter().position(|k| k == key).unwrap_or_else(|| {
                                    pairs.push(key);
                                    pairs.len() - 1
                                });
                                json!(format!("<pair {}>", at + 1))
                            }
                            Cell::Text(_) if t.name == "secrets" || t.name.starts_with("sync_") => match cell_json(cell, column) {
                                Value::String(text) => json!(mask_sync(&text)),
                                other => other,
                            },
                            _ => cell_json(cell, column),
                        })
                        .collect(),
                )
            })
            .collect();
        tables.insert(t.name, json!({ "columns": t.columns, "rows": rows }));
    }
    Ok(Value::Object(tables))
}

pub fn run(file: &str) -> Result<String, CliError> {
    let scenario: Value = serde_json::from_str(&std::fs::read_to_string(file)?)?;
    let clock_ms = match scenario.get("clock").and_then(Value::as_str) {
        None => 1_794_650_400_000,
        Some(text) => parse_clock(text).ok_or_else(|| CliError { code: "scenario".into(), message: format!("bad clock {text}") })?,
    };
    let languages = scenario
        .get("languages")
        .and_then(Value::as_array)
        .map(|l| l.iter().filter_map(|s| s.as_str().map(str::to_owned)).collect())
        .unwrap_or_else(|| vec!["en".to_owned()]);

    let dir = std::env::temp_dir().join(format!("kb-scenario-{}-{}", std::process::id(), clock_ms));
    std::fs::create_dir_all(&dir)?;
    let outcome = run_in(&dir, &scenario, clock_ms, languages);
    let _ = std::fs::remove_dir_all(&dir);
    outcome
}

/// Replaces `$tmp` in every string of `value` by `dir`.
fn with_tmp(value: &mut Value, dir: &str) {
    match value {
        Value::String(s) if s.contains("$tmp") => *s = s.replace("$tmp", dir),
        Value::Array(items) => items.iter_mut().for_each(|v| with_tmp(v, dir)),
        Value::Object(map) => map.values_mut().for_each(|v| with_tmp(v, dir)),
        _ => {}
    }
}

/// The spellings of the scenario folder a result may hold: as given and resolved (on Windows the temporary folder may be
/// spelled with 8.3 short names, `RUNNER~1`, and the resolved form is the long one), each with `\` as is, as `/` and doubled
/// (a path inside a JSON text, such as a settings value). Longest first.
fn tmp_roots(dir: &Path) -> Vec<String> {
    let mut named = vec![dir.to_string_lossy().into_owned()];
    if let Ok(real) = std::fs::canonicalize(dir) {
        let real = real.to_string_lossy().into_owned();
        named.push(real.strip_prefix(r"\\?\").map_or(real.clone(), str::to_owned));
    }
    let mut roots = Vec::new();
    for name in named {
        roots.push(name.replace('\\', "/"));
        roots.push(name.replace('\\', "\\\\"));
        roots.push(name);
    }
    roots.sort_by(|a, b| b.len().cmp(&a.len()).then(a.cmp(b)));
    roots.dedup();
    roots
}

/// The reverse of `with_tmp`, for the results (the folder differs between the two sides).
fn mask_tmp(value: &mut Value, roots: &[String]) {
    match value {
        Value::String(s) => *s = mask_dir(s, roots),
        Value::Array(items) => items.iter_mut().for_each(|v| mask_tmp(v, roots)),
        Value::Object(map) => map.values_mut().for_each(|v| mask_tmp(v, roots)),
        _ => {}
    }
}

/// The scenario folder in `text` as `$tmp`. On Windows the paths compare without regard to case, the TypeScript app joins them
/// with `\` and this side keeps the `/` a scenario wrote, so there the separators of the path after `$tmp` (`\`, a doubled
/// `\` or `/`) are all printed as `/` (mirrored in scenario-runner.ts `maskDir`).
fn mask_dir(text: &str, roots: &[String]) -> String {
    let windows = cfg!(windows);
    let haystack = if windows { text.to_ascii_lowercase() } else { text.to_owned() };
    let needles: Vec<String> = roots.iter().map(|r| if windows { r.to_ascii_lowercase() } else { r.clone() }).collect();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some((start, len)) = (at..haystack.len()).find_map(|i| {
        haystack.is_char_boundary(i).then(|| needles.iter().find(|n| haystack[i..].starts_with(n.as_str())).map(|n| (i, n.len()))).flatten()
    }) {
        out.push_str(&text[at..start]);
        out.push_str("$tmp");
        at = start + len;
        if !windows {
            continue;
        }
        loop {
            let rest = &text[at..];
            let sep = ["\\\\", "\\", "/"].into_iter().find(|s| rest.starts_with(s)).map_or(0, str::len);
            let segment = rest[sep..].find(|c: char| c.is_whitespace() || "\\/\"'<>|:*?".contains(c)).unwrap_or(rest.len() - sep);
            if sep == 0 || segment == 0 {
                break;
            }
            out.push('/');
            out.push_str(&rest[sep..sep + segment]);
            at += sep + segment;
        }
    }
    out.push_str(&text[at..]);
    out
}

/// The time zone of the names of backup files. The TypeScript side runs with `TZ` set (the specs set `UTC`) and Node honours it
/// on every system; chrono's local time honours it everywhere but on Windows, where it is the system's zone. So there `TZ` is read
/// here: `UTC` (also `GMT`, `Etc/UTC`, empty) is supported and anything else fails, rather than silently using another zone.
fn backup_zone() -> Result<Arc<dyn LocalZone>, CliError> {
    match std::env::var("TZ") {
        Ok(tz) if cfg!(windows) => match tz.trim_start_matches(':') {
            "" | "UTC" | "GMT" | "Etc/UTC" | "Etc/GMT" | "Z" => Ok(Arc::new(FixedZone(0))),
            other => Err(CliError { code: "scenario".into(), message: format!("TZ={other} is not supported on Windows (only UTC)") }),
        },
        _ => Ok(Arc::new(OsZone)),
    }
}

/// What the steps run against: a bare `Core`, or the service with the fake desktop and network of the scenario.
enum Backend {
    Core(Box<Core<SqliteStore>>),
    Service { service: Box<CoreService>, http: Arc<FakeHttp>, exec: Arc<FakeExec>, clock: Arc<ManualClock> },
}

impl Backend {
    fn dispatch(&self, op: &str, input: Value, actor: Actor) -> Result<Value, kb_core::AppError> {
        match self {
            Self::Core(core) => core.dispatch(op, input, actor),
            Self::Service { service, .. } if actor == Actor::User => block_on(service.invoke(op, input)),
            Self::Service { .. } => Err(kb_core::AppError::new("scenario", "a service scenario runs every step as the person")),
        }
    }

    /// Runs `f` on the database, wherever it lives.
    fn with_db<R: Send + 'static>(
        &self,
        f: impl FnOnce(&SqliteStore) -> Result<R, kb_core::AppError> + Send + 'static,
    ) -> Result<R, kb_core::AppError> {
        match self {
            Self::Core(core) => f(core.db()?),
            Self::Service { service, .. } => service.with_core(move |worker| f(worker.core().db()?))?,
        }
    }
}

/// `@settle`: waits (at most 10 seconds) until the assistant's answer is over, waits for the person's approval, or, when `text` is
/// set, has some text.
fn settle(service: &CoreService, text: bool) -> Result<(), kb_core::AppError> {
    for _ in 0..400 {
        // Switched off or locked: nothing is going on.
        let Ok(status) = block_on(service.invoke("assistant.status", json!({}))) else { return Ok(()) };
        let activity = status["activity"]["kind"].as_str();
        let has_text = status["messages"]
            .as_array()
            .is_some_and(|all| all.iter().any(|m| m["role"] == "assistant" && m["text"].as_str().is_some_and(|t| !t.is_empty())));
        if status["busy"] != true || activity == Some("approval") || (text && has_text) {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    Err(kb_core::AppError::new("scenario", "@settle: the assistant did not settle"))
}

/// `@writeFile`: `{"path", "text"}` writes the file (and the folders above it), a null `text` deletes it.
fn write_file(input: &Value) -> Result<(), kb_core::AppError> {
    let fail = |e: std::io::Error| kb_core::AppError::new("scenario", e.to_string());
    let path =
        Path::new(input.get("path").and_then(Value::as_str).ok_or_else(|| kb_core::AppError::new("scenario", "@writeFile needs a path"))?);
    match input.get("text").and_then(Value::as_str) {
        Some(text) => {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(fail)?;
            }
            std::fs::write(path, text).map_err(fail)
        }
        None => std::fs::remove_file(path).map_err(fail),
    }
}

/// The service keeps the facts of the Lock screen (`lastAuth`) in prefs.json, which the TypeScript app keeps in the account
/// file: leave them out, and an empty file is no file.
fn without_last_auth(text: String) -> Option<String> {
    let Ok(Value::Object(mut prefs)) = serde_json::from_str::<Value>(&text) else { return Some(text) };
    prefs.remove("lastAuth");
    (!prefs.is_empty()).then(|| serde_json::to_string_pretty(&Value::Object(prefs)).unwrap_or(text))
}

fn run_in(dir: &Path, original: &Value, clock_ms: i64, languages: Vec<String>) -> Result<String, CliError> {
    let dir_text = dir.to_string_lossy().into_owned();
    let mut substituted = original.clone();
    with_tmp(&mut substituted, &dir_text);
    let roots = tmp_roots(dir);
    let scenario = &substituted;
    let prefs_file = dir.join("prefs.json");
    if let Some(text) = scenario.get("prefs").and_then(Value::as_str) {
        std::fs::write(&prefs_file, text)?;
    }
    let dialogs: Vec<Option<PathBuf>> = scenario
        .get("dialogs")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|v| v.as_str().map(PathBuf::from)).collect())
        .unwrap_or_default();
    let recorded: Vec<Recorded> =
        scenario.get("http").and_then(Value::as_array).map(|a| a.iter().filter_map(Recorded::from_json).collect()).unwrap_or_default();
    let fake_http = Arc::new(FakeHttp::new(recorded));
    let exec_answers: Vec<ExecOutput> = scenario
        .get("exec")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|e| {
                    let text = |key: &str| e.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
                    ExecOutput { ok: e.get("ok").and_then(Value::as_bool).unwrap_or(false), stdout: text("out"), stderr: text("err") }
                })
                .collect()
        })
        .unwrap_or_default();
    let fake_exec = Arc::new(FakeExec::new(exec_answers));
    let mut backend = if scenario.get("service").and_then(Value::as_bool).unwrap_or(false) {
        let clock = Arc::new(ManualClock::new(clock_ms));
        let env = McpEnv {
            os: std::env::consts::OS,
            home: dir.join("home"),
            vars: Default::default(),
            helper: dir.join("resources").join("finora-mcp"),
            dev_build: false,
        };
        let mcp = Arc::new(McpSetup::new(env, fake_exec.clone(), dir.to_owned()));
        let service = CoreService::scenario_with_mcp(
            dir.to_owned(),
            clock.clone(),
            Arc::new(FakeDesktop::new(dialogs)),
            fake_http.clone(),
            mcp,
            backup_zone()?,
            None,
        )?;
        Backend::Service { service: Box::new(service), http: fake_http, exec: fake_exec.clone(), clock }
    } else {
        let store = SqliteStore::open(&dir.join("finora.db"), &DbKey::from_hex(KEY_HEX)?, OpenOptions::default())?;
        Backend::Core(Box::new(Core::new(
            Some(store),
            Box::new(FixedClock { ms: clock_ms, utc_offset_minutes: 0 }),
            Box::new(SeededRng::new(1)),
            CoreConfig { prefs_file: Some(prefs_file.clone()), system_languages: languages },
        )))
    };

    let steps =
        scenario.get("steps").and_then(Value::as_array).ok_or_else(|| CliError { code: "scenario".into(), message: "no steps".into() })?;
    let mut results = Vec::with_capacity(steps.len());
    let mut vars = Vars { now_ms: clock_ms, ..Vars::default() };
    for step in steps {
        let op = step
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| CliError { code: "scenario".into(), message: "step without op".into() })?;
        let mut input = step.get("input").cloned().unwrap_or(Value::Null);
        with_vars(&mut input, &vars);
        let result = match op {
            "@lock" => match &mut backend {
                Backend::Core(core) => {
                    core.set_unlocked(false);
                    Ok(Value::Null)
                }
                Backend::Service { service, .. } => block_on(service.invoke("auth.lock", json!({}))).map(|_| Value::Null),
            },
            "@unlock" => match &mut backend {
                Backend::Core(core) => {
                    core.set_unlocked(true);
                    Ok(Value::Null)
                }
                Backend::Service { service, .. } => {
                    block_on(service.invoke("auth.unlock", json!({ "password": DEMO_PASSWORD }))).map(|_| Value::Null)
                }
            },
            "@clock" => match (&backend, input.get("at").and_then(Value::as_str).and_then(parse_clock)) {
                (Backend::Service { clock, .. }, Some(ms)) => {
                    clock.set(ms);
                    vars.now_ms = ms;
                    Ok(Value::Null)
                }
                _ => Err(kb_core::AppError::new("scenario", "@clock needs a service scenario and an `at` like 2026-11-14T10:00:00Z")),
            },
            "@writeFile" => write_file(&input).map(|()| Value::Null),
            "@settle" => match &backend {
                Backend::Service { service, .. } => {
                    settle(service, input.get("until").and_then(Value::as_str) == Some("text")).map(|()| Value::Null)
                }
                Backend::Core(_) => Err(kb_core::AppError::new("scenario", "@settle needs a service scenario")),
            },
            "@sql" => {
                let sql = input.get("sql").and_then(Value::as_str).unwrap_or_default().to_owned();
                backend.with_db(move |db| Ok(db.execute_script(&sql)?)).map(|()| Value::Null)
            }
            "@fxReload" => backend.with_db(|db| Ok(db.reload_fx_rates()?)).map(|()| Value::Null),
            "@resetImportedSettings" => {
                let keep = input.get("keepSyncKey").and_then(Value::as_bool).unwrap_or(false);
                let assistant_off = input.get("assistantOff").and_then(Value::as_bool).unwrap_or(false);
                backend.with_db(move |db| kb_core::settings::reset_imported_settings(db, keep, assistant_off)).map(|found| json!(found))
            }
            _ => backend.dispatch(op, input, actor(step.get("actor").and_then(Value::as_str))?),
        };
        if let Ok(data) = &result {
            vars.learn(data);
        }
        let quiet = step.get("quiet").and_then(Value::as_bool).unwrap_or(false);
        let mut result = result_json(result);
        // A step marked `quiet` has an answer that depends on timing (what an assistant turn on another thread has done by then):
        // only whether it worked is compared.
        if quiet && result["ok"] == true {
            result["data"] = json!("<quiet>");
        }
        mask_tmp(&mut result, &roots);
        results.push(result);
    }
    let mut tables = backend
        .with_db(|db| dump(db).map_err(|e| kb_core::AppError::new(&e.code, e.message)))
        .map_err(|e| CliError { code: e.code, message: e.message })?;
    mask_tmp(&mut tables, &roots);
    let mut prefs_text = std::fs::read_to_string(&prefs_file).ok();
    if matches!(backend, Backend::Service { .. }) {
        prefs_text = prefs_text.and_then(without_last_auth);
    }
    let mut outcome = json!({ "results": results, "dump": tables, "prefsFile": prefs_text });
    if let Backend::Service { exec, .. } = &backend {
        let runs: Vec<Value> = exec.calls().iter().map(|c| json!({ "file": c.file.to_string_lossy(), "args": c.args })).collect();
        if !runs.is_empty() {
            let mut runs = Value::Array(runs);
            mask_tmp(&mut runs, &roots);
            outcome["commands"] = runs;
        }
    }
    if let Backend::Service { http, .. } = &backend {
        let seen: Vec<Value> = http
            .requests()
            .iter()
            .map(|r| json!({ "method": r.method, "url": r.url, "body": r.body.as_ref().map(|b| String::from_utf8_lossy(b).into_owned()) }))
            .collect();
        if !seen.is_empty() {
            let mut seen = Value::Array(seen);
            mask_tmp(&mut seen, &roots);
            outcome["requests"] = seen;
        }
    }
    if let Some(wanted) = scenario.get("readFiles").and_then(Value::as_array) {
        let mut files = Map::new();
        let keys = original.get("readFiles").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
        for (path, key) in wanted.iter().filter_map(Value::as_str).zip(keys) {
            let text = std::fs::read(path).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
            files.insert(key.to_owned(), json!(text));
        }
        let mut files = Value::Object(files);
        mask_tmp(&mut files, &roots);
        outcome["files"] = files;
    }
    Ok(outcome.to_string())
}
