//! Finora's own operations of the log and the problem report: `log.openFolder`, `log.save`, `report.build`, `report.save` and
//! `report.openIssue` (the desktop operations of src/main/ipc.ts for the same buttons). They are not in the contract of the
//! Electron app, so they are not in `kb_core::table::OPS`: the assistant's tools and the MCP server are built from that table and
//! never offer them, and the service refuses them to anyone but the person (`op.denied`). They work while the app is locked,
//! because the error screens need them. None of them takes or returns a path: the folder is known here, the file is chosen in
//! the save dialog, and the address of the issue form is made here and only opened when it is the project's own.
use crate::jobs::{JobCtx, ServiceTable};
use crate::report::{self, Facts, Settings, ISSUES_NEW_URL};
use crate::AppError;
use kb_core::input::{optional, parse_input, Empty};
use kb_core::insight_plan::is_custom_id;
use kb_core::redact::Redactor;
use kb_core::settings::get_settings;
use kb_session::time::iso;
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;

/// The operations of this file, outside the contract.
pub(crate) const OWN_OPS: [&str; 5] = ["log.openFolder", "log.save", "report.build", "report.save", "report.openIssue"];

const TEXT_FILES: [(&str, &[&str]); 1] = [("Text", &["txt"])];
/// What the person may write under "What happened?" (UTF-16 units, as the form of the Electron app counts).
const WHAT_MAX: usize = 2000;

pub(super) fn register(table: &mut ServiceTable) {
    table
        .add("log.openFolder", open_folder)
        .add("log.save", save_log)
        .add("report.build", build)
        .add("report.save", save_report)
        .add("report.openIssue", open_issue);
}

/// `{ errorCode?: "AREA-NNN", what?: string }`, strict.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReportInput {
    #[serde(default, deserialize_with = "optional")]
    error_code: Option<String>,
    #[serde(default, deserialize_with = "optional")]
    what: Option<String>,
}

fn read_input(raw: Value) -> Result<ReportInput, AppError> {
    let input: ReportInput = parse_input(raw)?;
    if input.error_code.as_deref().is_some_and(|c| !report::is_code_shaped(c)) {
        return Err(AppError::invalid_input("Invalid errorCode."));
    }
    if input.what.as_deref().is_some_and(|w| w.encode_utf16().count() > WHAT_MAX) {
        return Err(AppError::invalid_input("Invalid what."));
    }
    Ok(input)
}

/// What the report is made of, read from the session and the data folder (while locked too).
struct Gathered {
    data_dir: PathBuf,
    now_ms: i64,
    version: &'static str,
    os_release: String,
    language: String,
    settings: Settings,
    read_failure: Option<(String, String)>,
}

impl Gathered {
    fn facts(&self) -> Facts<'_> {
        Facts {
            data_dir: &self.data_dir,
            version: self.version,
            commit: "native",
            platform: std::env::consts::OS,
            arch: report::arch_name(),
            os_release: &self.os_release,
            language: &self.language,
            now_ms: self.now_ms,
            settings: &self.settings,
            read_failure: self.read_failure.as_ref().map(|(c, s)| (c.as_str(), s.as_str())),
        }
    }
}

/// Which sync place this computer uses, from the small file next to the data (it works while locked); never the folder or address.
fn sync_kind(data_dir: &std::path::Path) -> &'static str {
    let local: Value =
        std::fs::read_to_string(data_dir.join("sync.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    if local["webdav"].is_object() {
        "webdav"
    } else if local["folder"].as_str().is_some_and(|f| !f.is_empty()) {
        "folder"
    } else {
        "off"
    }
}

/// The interface language of `prefs.json`, when it looks like one.
fn language(data_dir: &std::path::Path) -> String {
    let prefs: Value =
        std::fs::read_to_string(data_dir.join("prefs.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or(Value::Null);
    match prefs["language"].as_str() {
        Some(l) if (2..=10).contains(&l.len()) && l.bytes().all(|b| b.is_ascii_alphabetic() || b == b'-') => l.to_owned(),
        _ => "unknown".to_owned(),
    }
}

fn gather(ctx: &JobCtx) -> Result<Gathered, AppError> {
    let (data_dir, now_ms, status, assistant) = ctx.with_core(|w| {
        let now_ms = w.now_ms();
        let session = w.session();
        let data_dir = session.paths().data_dir.clone();
        let status = session.status();
        // The settings live in the encrypted database: only known while unlocked.
        let assistant = if status.state == "unlocked" {
            w.core().db().and_then(get_settings).ok().map(|s| {
                let on = s.get("assistantEnabled").and_then(Value::as_bool).unwrap_or(false);
                let id = s.get("aiProvider").and_then(Value::as_str).unwrap_or("");
                (
                    on,
                    if is_custom_id(id) {
                        "custom"
                    } else if id == "anthropic" {
                        "anthropic"
                    } else {
                        "openai"
                    },
                )
            })
        } else {
            None
        };
        (data_dir, now_ms, status, assistant)
    })?;
    let on_off = |on: bool| if on { "on" } else { "off" };
    let settings = Settings {
        assistant: assistant.map_or("unknown", |(on, _)| on_off(on)),
        provider: assistant.map_or("unknown", |(on, kind)| if on { kind } else { "none" }),
        sync: sync_kind(&data_dir),
        two_factor: if status.state == "setup" { "unknown" } else { on_off(status.two_factor) },
        device_unlock: match status.mode {
            None => "unknown",
            Some(mode) => on_off(mode == "device"),
        },
    };
    Ok(Gathered {
        language: language(&data_dir),
        data_dir,
        now_ms,
        version: report::app_version(),
        os_release: report::os_release(),
        settings,
        read_failure: status.error.map(|e| (e.code, status.key_protection.to_owned())),
    })
}

fn redactor() -> Redactor {
    let homes: Vec<String> = ["HOME", "USERPROFILE"].iter().filter_map(|v| std::env::var(v).ok()).collect();
    Redactor::new(&homes)
}

fn open_folder(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    let data_dir = ctx.with_core(|w| w.session().paths().data_dir.clone())?;
    Ok(json!({ "ok": ctx.desktop().open_path(&data_dir.join("logs")) }))
}

/// Writes `text` where the person chose in the save dialog; `false` when they cancelled.
fn save_text(ctx: &JobCtx, title: &str, default_name: String, text: &str) -> Result<Value, AppError> {
    let Some(file) = ctx.desktop().save_file(title, &default_name, &TEXT_FILES) else { return Ok(json!({ "saved": false })) };
    std::fs::write(file, text).map_err(|_| AppError::failed())?;
    Ok(json!({ "saved": true }))
}

fn day(now_ms: i64) -> String {
    iso(now_ms)[..10].to_owned()
}

fn save_log(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    let gathered = gather(ctx)?;
    let text = report::build_log_text(&redactor(), &gathered.facts());
    save_text(ctx, "Save log", format!("log-{}.txt", day(gathered.now_ms)), &text)
}

fn build(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let input = read_input(input)?;
    let gathered = gather(ctx)?;
    let text = report::build_report(&redactor(), &gathered.facts(), input.error_code.as_deref(), input.what.as_deref().unwrap_or(""));
    Ok(json!({ "text": text }))
}

fn save_report(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let input = read_input(input)?;
    let gathered = gather(ctx)?;
    let text = report::build_report(&redactor(), &gathered.facts(), input.error_code.as_deref(), input.what.as_deref().unwrap_or(""));
    save_text(ctx, "Save report", format!("problem-report-{}.txt", day(gathered.now_ms)), &text)
}

/// Opens the project's issue form with the short facts filled in. What the person wrote is not part of it.
fn open_issue(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let input = read_input(input)?;
    let gathered = gather(ctx)?;
    let url = report::build_issue_url(&gathered.facts(), input.error_code.as_deref());
    // Only the project's own issue page, however the address was made.
    if !url.starts_with(&format!("{ISSUES_NEW_URL}?")) {
        return Ok(json!({ "ok": false }));
    }
    Ok(json!({ "ok": ctx.desktop().open_url(&url) }))
}
