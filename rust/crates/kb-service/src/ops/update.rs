//! Service operations: update.status, update.check, update.download, update.install, update.openPage (src/main/update.ts,
//! src/core/update.ts; the pure parts are in `kb-update`). Finora asks GitHub for the latest release of this project (at the
//! person's request), checks the release's signed manifest (`finora-update.txt` and its `.minisig`) against the keys built into
//! the program, downloads the file for this computer, checks it against the SHA-256 the manifest gives, makes a backup and
//! installs it:
//! - Windows: a copy of the helper (`finora-mcp --apply-update`) installs the MSI after Finora closes, then starts Finora;
//! - Linux AppImage: the file is replaced and started again;
//! - Linux .deb and macOS .dmg: the file is opened, and the person finishes the install.
//!
//! This runs downloaded installers, so it is strict. Only https addresses of this repository's release files are fetched, and
//! only from GitHub's own hosts, also across redirects (`HttpRequest::only_hosts`). A file is written to `updates/` as a
//! partial file and renamed only once its SHA-256 is the one the signed manifest gave (GitHub's own record of a file and the
//! SHA256SUMS file are not believed: whoever can upload release files controls both); before anything is installed the file is
//! checked to be a plain release file in that folder, and its checksum is checked again. No shell is involved, and the person's data
//! is never sent anywhere. Only the person runs these operations (they are not in the assistant's table and no service
//! operation runs for another asker).
use super::transfer::write_transfer;
use crate::http::{HttpError, HttpRequest, HttpResponse};
use crate::jobs::{JobCtx, ServiceTable};
use crate::{AppError, AppEvent};
use kb_core::backup_tiers::stamp;
use kb_core::input::{parse_input, Empty};
use kb_crypto::transfer::{TransferKind, TRANSFER_EXTENSION};
use kb_mcp::Exec;
use kb_session::time::iso;
use kb_update::{
    bind, bind_release, build_update_plan, built_in_keys, check_failed, download, download_failure, http_failure, install_kind,
    is_per_machine_install, is_update_file, judge_pending, newer, parse_release, pick_asset, safe_asset_name, signature_failure,
    update_failure, verify, verify_file, wait_for_helper_start, write_private, Asset, Chunk, Download, DownloadError, HelperProbe,
    HelperStart, Key, Kind, Manifest, PlanInput, PlanTexts, Release, SignatureError, UpdateFailure, VerifyError, HELPER_START_LIMIT,
    HELPER_START_POLL, MANIFEST_ASSET, MAX_DOWNLOAD_BYTES, MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES, SIGNATURE_ASSET, WINDOW_OUTCOMES,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The repository, as GitHub spells it.
const REPO: &str = "divemost/Finora";
const LATEST: &str = "https://api.github.com/repos/divemost/Finora/releases/latest";
const RELEASES: &str = "https://github.com/divemost/Finora/releases/latest";
/// The host of the release API.
const API_HOSTS: [&str; 1] = ["api.github.com"];
/// Where a release file download may be sent on: GitHub and the hosts of its release storage.
const FILE_HOSTS: [&str; 4] =
    ["github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com", "github-releases.githubusercontent.com"];
/// The release notes may be long; the answer is read up to this size.
const MAX_RELEASE_JSON: usize = 4 * 1024 * 1024;
/// A release file is fetched in pieces of this size (ranged requests), so that progress is shown while it comes in.
const PIECE: u64 = 4 * 1024 * 1024;
const PROGRESS_EVERY: Duration = Duration::from_millis(250);
/// The name of the copy of the helper that installs the MSI (the MSI replaces the original).
const HELPER_COPY: &str = "finora-update.exe";
/// The logs of the last update are kept here (next to `updates/`) after it went in or failed; each file is cut to its last part.
const LAST_DIR: &str = "updates-last";
const KEPT_LOG_BYTES: usize = 256 * 1024;
const KEPT_LOGS: [&str; 3] = ["install.log", "helper.log", "result.json"];

/// The operation of this file that is outside the contract.
pub(crate) const OWN_OPS: [&str; 1] = ["update.openLogs"];

pub(super) fn register(table: &mut ServiceTable) {
    table.add("update.openLogs", open_logs);
    table.add("update.status", status);
    table.add("update.check", check);
    table.add("update.download", download_update);
    table.add("update.install", install);
    table.add("update.openPage", open_page);
}

/// The release file for this computer, as the last check found it.
#[derive(Clone)]
struct Found {
    name: String,
    url: String,
    /// The size and SHA-256 of the signed manifest's line for the file: the only ones that are believed.
    size: u64,
    sha256: String,
    /// The signed manifest and its signature, as the release has them: the Windows helper checks them again (plan v2).
    manifest: String,
    signature: String,
    /// The version the signed manifest names: the one that gets installed.
    version: String,
}

#[derive(Default)]
struct Inner {
    /// Set at the first operation: the status gets its first value and the note of an earlier update is read.
    started: bool,
    status: Map<String, Value>,
    found: Option<Found>,
    /// The downloaded and checked file.
    file: Option<PathBuf>,
    checking: bool,
    installing: bool,
    /// Kept after a restart where the update didn't install, until it installs.
    failed_install: Option<UpdateFailure>,
    last_sent: Option<Instant>,
}

/// What the updater knows, for one service: the status the screens show (`update.changed`), what the last check found, the
/// downloaded file. One per `CoreService`.
pub(crate) struct UpdateState {
    data_dir: PathBuf,
    current: String,
    /// The keys the manifests must be signed with: the ones built into the program, unless a test gives its own.
    keys: Option<Vec<Key>>,
    inner: Mutex<Inner>,
}

impl UpdateState {
    pub(crate) fn new(data_dir: PathBuf, current: &str, keys: Option<Vec<Key>>) -> Self {
        Self { data_dir, current: current.to_owned(), keys, inner: Mutex::new(Inner::default()) }
    }

    fn keys(&self) -> Result<Vec<Key>, SignatureError> {
        match &self.keys {
            Some(keys) => Ok(keys.clone()),
            None => built_in_keys(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn dir(&self) -> PathBuf {
        self.data_dir.join("updates")
    }

    fn last_dir(&self) -> PathBuf {
        self.data_dir.join(LAST_DIR)
    }

    fn snapshot(&self) -> Value {
        Value::Object(self.lock().status.clone())
    }
}

fn error(code: &str, message: impl Into<String>) -> AppError {
    AppError::new(code, message)
}

/// The status fields of a failure (`None`: no error). `error` is the English message, for the log only: screens show the text of
/// `errorCode` with `errorVars`, and `logDir` is the folder with the logs, when the failure left some.
fn failure_fields(f: Option<&UpdateFailure>, log_dir: Option<&Path>) -> Value {
    json!({
        "error": f.map(|f| f.message.as_str()),
        "errorCode": f.map(|f| f.code),
        "errorVars": f.map(|f| &f.vars),
        "logDir": f.and(log_dir).map(text_of),
    })
}

/// `failure_fields` for an error of an operation (no values for its text).
fn error_fields(e: &AppError, log_dir: Option<&Path>) -> Value {
    json!({ "error": e.message, "errorCode": e.code, "errorVars": {}, "logDir": log_dir.map(text_of) })
}

/// `base` with the fields of `more` added.
fn merged(mut base: Value, more: Value) -> Value {
    if let (Value::Object(b), Value::Object(m)) = (&mut base, more) {
        b.extend(m);
    }
    base
}

fn put(status: &mut Map<String, Value>, patch: Value) {
    if let Value::Object(p) = patch {
        status.extend(p);
    }
}

fn initial_status(current: &str, supported: bool) -> Map<String, Value> {
    let Value::Object(m) = json!({
        "state": "idle", "current": current, "latest": null, "notes": null, "pageUrl": null, "kind": null, "sizeBytes": null,
        "progress": 0, "error": null, "errorCode": null, "errorVars": null, "logDir": null, "lastCheckedAt": null, "supported": supported
    }) else {
        unreachable!("an object literal")
    };
    m
}

/// First use: the status gets its first value, and the note of an update that was started before is read.
fn begin(ctx: &JobCtx, st: &UpdateState) -> Result<(), AppError> {
    let supported = !ctx.mcp()?.env().dev_build;
    let now = ctx.with_core(|w| w.now_ms())?;
    let mut g = st.lock();
    if g.started {
        return Ok(());
    }
    g.started = true;
    g.status = initial_status(&st.current, supported);
    after_restart(st, &mut g, now);
    Ok(())
}

/// After an update: clean up, or tell the person it didn't install (`afterRestart`). Leftovers of a download that never
/// finished go too. Never fails: cleaning up must not stop anything.
fn after_restart(st: &UpdateState, g: &mut Inner, now_ms: i64) {
    let dir = st.dir();
    let pending = dir.join("pending.json");
    let note = std::fs::read(&pending).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    if pending.exists() {
        let verdict = note.as_ref().map(|n| {
            let result = std::fs::read(dir.join("result.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
            judge_pending(n, result.as_ref(), &st.current, now_ms)
        });
        if matches!(verdict, Some(kb_update::Pending::StillRunning)) {
            return;
        }
        // Whatever the update did, its logs outlive the clean-up.
        keep_logs(&dir, &st.last_dir());
        match verdict {
            Some(kb_update::Pending::Failed(failure)) => {
                let latest = note.as_ref().and_then(|n| n.get("version")).cloned().unwrap_or(Value::Null);
                put(&mut g.status, json!({ "state": "error", "latest": latest }));
                put(&mut g.status, failure_fields(Some(&failure), Some(&st.last_dir())));
                g.failed_install = Some(failure);
                let _ = std::fs::remove_file(&pending);
                return;
            }
            _ => clean_dir(&dir),
        }
    }
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".partial")) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Removes the updates folder. The note (`pending.json`) goes last, so an interrupted clean-up is tried again at the next start.
/// The kept logs (`updates-last`) are another folder and stay.
fn clean_dir(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten().filter(|e| e.file_name() != "pending.json") {
            let path = e.path();
            let _ = if e.file_type().is_ok_and(|t| t.is_dir()) { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        }
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Who the logs must not name: the user's profile folder, user name and computer name (from the environment of this program).
#[derive(Default)]
struct Who {
    profile: String,
    user: String,
    computer: String,
}

impl Who {
    fn from_env() -> Self {
        let var = |names: &[&str]| names.iter().find_map(|n| std::env::var(n).ok()).unwrap_or_default();
        Self { profile: var(&["USERPROFILE", "HOME"]), user: var(&["USERNAME", "USER"]), computer: var(&["COMPUTERNAME", "HOSTNAME"]) }
    }
}

/// `text` with every `from` (ASCII case ignored) written as `to`; a `from` shorter than `min` is left alone (a one-letter user name
/// would eat the whole log).
fn replace_ci(text: &str, from: &str, to: &str, min: usize) -> String {
    if from.len() < min {
        return text.to_owned();
    }
    let (lower, needle) = (text.to_ascii_lowercase(), from.to_ascii_lowercase());
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(i) = lower[at..].find(&needle) {
        out.push_str(&text[at..at + i]);
        out.push_str(to);
        at += i + needle.len();
    }
    out.push_str(&text[at..]);
    out
}

/// The profile folder, user name, computer name, the folder name after `\Users\` and Windows account ids (`S-1-5-21-…`) written
/// as placeholders.
fn redact(text: &str, who: &Who) -> String {
    let mut out = replace_ci(text, who.profile.trim_end_matches(['\\', '/']), "<profile>", 4);
    out = replace_ci(&out, &who.computer, "<computer>", 3);
    out = replace_ci(&out, &who.user, "<user>", 3);
    // Whatever profile the log names, not only this one.
    for marker in ["\\users\\", "/users/", "/home/"] {
        let mut done = String::with_capacity(out.len());
        let lower = out.to_ascii_lowercase();
        let mut at = 0;
        while let Some(i) = lower[at..].find(marker) {
            let name_start = at + i + marker.len();
            let name_len = out[name_start..].find(['\\', '/', ' ', '"', '\'', '\r', '\n']).unwrap_or(out.len() - name_start);
            done.push_str(&out[at..name_start]);
            done.push_str(if name_len == 0 { "" } else { "<user>" });
            at = name_start + name_len;
        }
        done.push_str(&out[at..]);
        out = done;
    }
    let mut done = String::with_capacity(out.len());
    let mut rest = out.as_str();
    while let Some(i) = rest.find("S-1-5-21-") {
        done.push_str(&rest[..i]);
        done.push_str("<sid>");
        let tail = &rest[i + 9..];
        rest = &tail[tail.find(|c: char| !(c.is_ascii_digit() || c == '-')).unwrap_or(tail.len())..];
    }
    done.push_str(rest);
    done
}

/// The text of a log file: Windows Installer writes UTF-16, the helper UTF-8.
fn log_text(raw: &[u8]) -> String {
    let wide = raw.starts_with(&[0xFF, 0xFE]) || (raw.len() >= 4 && raw[1] == 0 && raw[3] == 0);
    if !wide {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    String::from_utf16_lossy(units.strip_prefix(&[0xFEFF]).unwrap_or(&units))
}

/// What of Windows Installer's verbose log is kept: the actions, the return values and the errors. Its `Property(` lines (the
/// user's name, profile, computer and account id are among them) and everything else are dropped.
fn keep_install_lines(text: &str) -> String {
    const KEEP: [&str; 7] = ["return value", "action start", "action ended", "error", "fail", "exit code", "installation "];
    let mut out = String::new();
    for line in text.lines().filter(|l| !l.contains("Property(")) {
        let lower = line.to_ascii_lowercase();
        if KEEP.iter().any(|k| lower.contains(k)) {
            out.push_str(line.trim_end());
            out.push('\n');
        }
    }
    out
}

/// The kept form of a log: `install.log` reduced to its action and error lines, then the user's names written as placeholders.
fn kept_text(name: &str, raw: &[u8], who: &Who) -> String {
    let text = log_text(raw);
    redact(&if name == "install.log" { keep_install_lines(&text) } else { text }, who)
}

/// Keeps the logs of the update that just ran in `to` (replaced by every update, each file cut to its last 256 KB), so that a
/// freeze can be looked into after the updates folder is cleaned up or the next try starts. The logs are written to be attached
/// to a problem report, so they are reduced and the user's profile, name, computer name and account id are replaced (see
/// `kept_text`). Never fails: keeping logs is a courtesy.
fn keep_logs(from: &Path, to: &Path) {
    let present: Vec<&str> = KEPT_LOGS.into_iter().filter(|n| from.join(n).is_file()).collect();
    if present.is_empty() {
        return;
    }
    let _ = std::fs::remove_dir_all(to);
    if crate::paths::create_private_dir(to).is_err() {
        return;
    }
    let who = Who::from_env();
    for name in present {
        let Ok(raw) = std::fs::read(from.join(name)) else { continue };
        let text = kept_text(name, &raw, &who);
        let mut start = text.len().saturating_sub(KEPT_LOG_BYTES);
        while !text.is_char_boundary(start) {
            start += 1;
        }
        let _ = write_private(&to.join(name), &text.as_bytes()[start..]);
    }
}

/// Changes the status and tells the screens (`update.changed`). `force` is false for progress, which is sent at most a few
/// times a second.
fn apply(ctx: &JobCtx, st: &UpdateState, patch: Value, force: bool) -> Value {
    let (status, emit) = {
        let mut g = st.lock();
        if let Value::Object(p) = patch {
            for (k, v) in p {
                g.status.insert(k, v);
            }
        }
        let emit = force || g.last_sent.is_none_or(|t| t.elapsed() > PROGRESS_EVERY);
        if emit {
            g.last_sent = Some(Instant::now());
        }
        (Value::Object(g.status.clone()), emit)
    };
    if emit {
        ctx.emit(AppEvent::Other(json!({ "type": "update.changed", "status": status })));
    }
    status
}

fn set(ctx: &JobCtx, st: &UpdateState, patch: Value) -> Value {
    apply(ctx, st, patch, true)
}

fn status(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    let st = ctx.update()?;
    begin(ctx, st)?;
    Ok(st.snapshot())
}

/// What follows `https://github.com/divemost/Finora/` + `tail` in `url`. Only the owner and the repository are compared without
/// regard to case (GitHub's names are case-insensitive and it answers with the repository's own spelling); the rest is exact.
fn strip_repo<'a>(url: &'a str, tail: &str) -> Option<&'a str> {
    let rest = url.strip_prefix("https://github.com/")?;
    let (repo, rest) = (rest.get(..REPO.len())?, &rest[REPO.len()..]);
    repo.eq_ignore_ascii_case(REPO).then_some(())?;
    rest.strip_prefix('/')?.strip_prefix(tail)
}

/// Only plain addresses of this repository's release files: nothing that could climb out of that path or carry another
/// address in it.
fn allowed_download(url: &str) -> bool {
    strip_repo(url, "releases/download/").is_some_and(|rest| {
        !rest.is_empty()
            && !rest.split('/').any(|part| part == "." || part == "..")
            && !rest.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\' || c == '@')
    })
}

/// Why a check stopped: what to tell, or that the job was cancelled (the lock came).
enum Stopped {
    Say(UpdateFailure),
    Cancelled(AppError),
}

fn cancelled(e: AppError) -> Stopped {
    Stopped::Cancelled(e)
}

fn get(ctx: &JobCtx, req: HttpRequest) -> Result<HttpResponse, Stopped> {
    ctx.cancel().check().map_err(cancelled)?;
    ctx.http().send(req).map_err(|e| match e {
        HttpError::Cancelled => cancelled(error("job.cancelled", "The job was cancelled.")),
        _ => Stopped::Say(check_failed()),
    })
}

fn is_ok(status: u16) -> bool {
    (200..300).contains(&status)
}

/// One of the two files of the signed manifest, read whole (up to `max` bytes) from this repository's release files.
fn manifest_file(ctx: &JobCtx, asset: &Asset, max: usize) -> Result<Vec<u8>, Stopped> {
    if !allowed_download(&asset.url) {
        return Err(Stopped::Say(signature_failure(&SignatureError::Invalid("the address of a manifest file is not allowed".into()))));
    }
    let mut req = HttpRequest::get(&asset.url).header("Cache-Control", "no-cache").only_hosts(&FILE_HOSTS);
    req.max_body = max;
    ctx.cancel().check().map_err(cancelled)?;
    match ctx.http().send(req) {
        Ok(res) if is_ok(res.status) => Ok(res.body),
        Ok(res) => Err(Stopped::Say(http_failure(res.status))),
        Err(HttpError::Cancelled) => Err(cancelled(error("job.cancelled", "The job was cancelled."))),
        Err(HttpError::TooLarge) => Err(Stopped::Say(signature_failure(&SignatureError::Invalid("a manifest file is too long".into())))),
        Err(_) => Err(Stopped::Say(check_failed())),
    }
}

/// A manifest that verified, with the exact texts it was read from.
struct Signed {
    manifest: Manifest,
    text: String,
    signature: String,
}

/// The release's signed manifest, verified against the trusted keys and bound to this release (its version is the tag's and is
/// newer than this program's). Nothing of an unverified release is offered: every failure here ends the check as an error.
fn signed_manifest(ctx: &JobCtx, st: &UpdateState, release: &Release, tag_version: &str) -> Result<Signed, Stopped> {
    let say = |e: SignatureError| Stopped::Say(signature_failure(&e));
    let find = |name: &str| release.assets.iter().find(|a| a.name == name);
    let (Some(manifest), Some(signature)) = (find(MANIFEST_ASSET), find(SIGNATURE_ASSET)) else {
        return Err(say(SignatureError::Missing));
    };
    let keys = st.keys().map_err(say)?;
    let text = manifest_file(ctx, manifest, MAX_MANIFEST_BYTES)?;
    let sig = manifest_file(ctx, signature, MAX_SIGNATURE_BYTES)?;
    let verified = verify(&keys, &text, &sig).map_err(say)?;
    bind_release(&verified, tag_version, &st.current).map_err(say)?;
    // Both verified as text (ASCII, lines of LF), so these conversions do not lose anything.
    Ok(Signed {
        manifest: verified,
        text: String::from_utf8_lossy(&text).into_owned(),
        signature: String::from_utf8_lossy(&sig).into_owned(),
    })
}

/// The latest release: `None` when the project has none (404).
fn latest_release(ctx: &JobCtx) -> Result<Option<Value>, Stopped> {
    let mut req = HttpRequest::get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .header("Cache-Control", "no-cache")
        .header("Pragma", "no-cache")
        .only_hosts(&API_HOSTS);
    req.max_body = MAX_RELEASE_JSON;
    let res = get(ctx, req)?;
    if res.status == 404 {
        return Ok(None);
    }
    if !is_ok(res.status) {
        return Err(Stopped::Say(http_failure(res.status)));
    }
    serde_json::from_slice(&res.body).map(Some).map_err(|_| Stopped::Say(check_failed()))
}

/// Whether the program runs from an AppImage (`APPIMAGE` is set).
fn appimage() -> Option<PathBuf> {
    std::env::var_os("APPIMAGE").filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn kind_here(ctx: &JobCtx) -> Result<Option<Kind>, AppError> {
    Ok(install_kind(ctx.mcp()?.env().os, appimage().is_some()))
}

fn check(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    let st = ctx.update()?;
    begin(ctx, st)?;
    let (supported, failed_install, ready_file) = {
        let mut g = st.lock();
        let supported = g.status.get("supported").and_then(Value::as_bool).unwrap_or(false);
        let state = g.status.get("state").and_then(Value::as_str).unwrap_or_default();
        if supported && (g.checking || ["downloading", "preparing", "installing"].contains(&state)) {
            return Ok(Value::Object(g.status.clone()));
        }
        if supported {
            g.checking = true;
        }
        let ready_file = if g.status.get("state") == Some(&json!("ready")) { g.file.clone() } else { None };
        (supported, g.failed_install.clone(), ready_file)
    };
    if !supported {
        return Ok(set(ctx, st, json!({ "state": "idle", "supported": false })));
    }
    struct Done<'a>(&'a UpdateState);
    impl Drop for Done<'_> {
        fn drop(&mut self) {
            self.0.lock().checking = false;
        }
    }
    let _done = Done(st);
    let kept = failure_fields(failed_install.as_ref(), Some(&st.last_dir()));
    set(ctx, st, merged(json!({ "state": "checking" }), kept));
    match run_check(ctx, st, failed_install, ready_file) {
        Ok(status) => Ok(status),
        Err(Stopped::Say(failure)) => {
            let now = ctx.with_core(|w| w.now_ms()).unwrap_or_default();
            // Whatever an earlier check found is forgotten: nothing that is not verified now can be downloaded or installed.
            st.lock().found = None;
            let forgotten = json!({
                "latest": null, "notes": null, "pageUrl": null, "kind": null, "sizeBytes": null, "progress": 0,
                "state": "error", "lastCheckedAt": iso(now)
            });
            Ok(set(ctx, st, merged(forgotten, failure_fields(Some(&failure), None))))
        }
        Err(Stopped::Cancelled(e)) => {
            set(ctx, st, json!({ "state": "idle" }));
            Err(e)
        }
    }
}

/// `ready_file` is the file of an earlier download that was ready (not yet installed), if there is one.
fn run_check(ctx: &JobCtx, st: &UpdateState, failed_install: Option<UpdateFailure>, ready_file: Option<PathBuf>) -> Result<Value, Stopped> {
    let json = latest_release(ctx)?;
    let release = json.as_ref().map(parse_release);
    let last_checked = iso(ctx.with_core(|w| w.now_ms()).map_err(cancelled)?);
    let newer_release = release.as_ref().filter(|r| !r.draft && !r.prerelease && r.tag.as_deref().is_some_and(|t| newer(t, &st.current)));
    let Some(r) = newer_release else {
        st.lock().found = None;
        let latest = release.as_ref().and_then(Release::version).map_or(Value::Null, |v| json!(v));
        let patch = merged(json!({ "state": "none", "latest": latest, "lastCheckedAt": last_checked }), failure_fields(None, None));
        return Ok(set(ctx, st, patch));
    };
    let signed = signed_manifest(ctx, st, r, r.version().unwrap_or_default())?;
    let kind = kind_here(ctx).map_err(cancelled)?;
    let candidate = kind.and_then(|k| pick_asset(&r.assets, |a| a.name.as_str(), k, std::env::consts::ARCH));
    // A file name ends up on disk and in the Windows update plan: refuse anything but plain names.
    let found = match candidate.filter(|a| safe_asset_name(&a.name) && allowed_download(&a.url)) {
        Some(a) => {
            let entry = bind(&signed.manifest, r.version().unwrap_or_default(), &st.current, &a.name)
                .map_err(|e| Stopped::Say(signature_failure(&e)))?;
            Some(Found {
                name: a.name.clone(),
                url: a.url.clone(),
                size: entry.size,
                sha256: entry.sha256.clone(),
                manifest: signed.text.clone(),
                signature: signed.signature.clone(),
                version: signed.manifest.version.clone(),
            })
        }
        None => None,
    };
    // Downloaded before (e.g. "Later" after the download) and still the file of this verified manifest: ready again, no new
    // download. The file is hashed against the manifest of this check, so a changed file is not taken for ready.
    let have = found.as_ref().is_some_and(|f| {
        let path = st.dir().join(&f.name);
        ready_file.as_deref() == Some(path.as_path()) && verify_file(&path, &f.sha256).is_ok()
    });
    // A file that is not the one of this manifest (another name or hash) is dropped, so that it is never taken for ready.
    if !have {
        if let Some(old) = &ready_file {
            let _ = std::fs::remove_file(old);
            st.lock().file = None;
        }
    }
    st.lock().found = found.clone();
    let patch = json!({
        "state": if have { "ready" } else { "available" },
        "latest": r.version(),
        "notes": r.body,
        "pageUrl": r.html_url,
        "kind": found.as_ref().and(kind).map(Kind::as_str),
        "sizeBytes": found.as_ref().map(|f| f.size),
        "progress": if have { 1 } else { 0 },
        "lastCheckedAt": last_checked,
    });
    Ok(set(ctx, st, merged(patch, failure_fields(failed_install.as_ref(), Some(&st.last_dir())))))
}

/// The ranged request for the piece of the file from `offset`. A server that ignores the range and sends the whole file (200) is
/// accepted at the start; it is read up to [`MAX_DOWNLOAD_BYTES`].
fn piece(ctx: &JobCtx, url: &str, offset: u64) -> Result<Chunk, DownloadError> {
    let range = format!("bytes={offset}-{}", offset + PIECE - 1);
    let mut req = HttpRequest::get(url).header("Range", &range).header("Accept", "application/octet-stream").only_hosts(&FILE_HOSTS);
    req.max_body = MAX_DOWNLOAD_BYTES as usize;
    let res = ctx.http().send(req).map_err(|e| match e {
        HttpError::Cancelled => DownloadError::Cancelled,
        HttpError::TooLarge => DownloadError::TooLarge,
        _ => DownloadError::Network,
    })?;
    match res.status {
        206 => {
            // "bytes 0-4194303/104857600"
            let total = res.header("content-range").and_then(|r| r.rsplit_once('/')).and_then(|(_, t)| t.trim().parse().ok());
            Ok(Chunk { total, bytes: res.body })
        }
        200 if offset == 0 => Ok(Chunk { total: Some(res.body.len() as u64), bytes: res.body }),
        200 => Err(DownloadError::Network),
        // Asked for something beyond the end.
        416 => Ok(Chunk { bytes: Vec::new(), total: None }),
        other => Err(DownloadError::Status(other)),
    }
}

fn download_update(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    let st = ctx.update()?;
    begin(ctx, st)?;
    let found = st.lock().found.clone();
    let Some(found) = found else {
        return Err(error("update.none", "There is no update file for this computer in the latest release."));
    };
    let dir = st.dir();
    crate::paths::create_private_dir(&dir).map_err(|_| AppError::failed())?;
    {
        let mut g = st.lock();
        if g.status.get("state") == Some(&json!("downloading")) {
            return Ok(Value::Object(g.status.clone()));
        }
        // Take the state before anyone else can: one download at a time.
        g.status.insert("state".into(), json!("downloading"));
        g.status.insert("progress".into(), json!(0));
        put(&mut g.status, failure_fields(None, None));
    }
    set(ctx, st, json!({}));
    let job = Download { dir: &dir, name: &found.name, sha256: &found.sha256, size: Some(found.size) };
    let done = download(
        &job,
        &mut |offset| piece(ctx, &found.url, offset),
        &mut |done, total| {
            if let Some(total) = total.filter(|t| *t > 0) {
                apply(ctx, st, json!({ "progress": (done as f64 / total as f64).min(1.0) }), false);
            }
        },
        &|| ctx.cancel().is_cancelled(),
    );
    match done {
        Ok(path) => {
            st.lock().file = Some(path);
            Ok(set(ctx, st, json!({ "state": "ready", "progress": 1 })))
        }
        Err(e) => match download_failure(e) {
            Some(failure) => Ok(set(ctx, st, merged(json!({ "state": "error" }), failure_fields(Some(&failure), None)))),
            None => {
                set(ctx, st, json!({ "state": "available", "progress": 0 }));
                Err(error("job.cancelled", "The job was cancelled."))
            }
        },
    }
}

fn install(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    let st = ctx.update()?;
    begin(ctx, st)?;
    // One install at a time: a second click gets the current status. After a start that closes Finora the guard stays on.
    {
        let mut g = st.lock();
        if g.installing {
            return Ok(Value::Object(g.status.clone()));
        }
        g.installing = true;
    }
    let result = run_install(ctx, st);
    if !matches!(&result, Ok(v) if v["state"] == "installing") {
        st.lock().installing = false;
    }
    result
}

fn run_install(ctx: &JobCtx, st: &UpdateState) -> Result<Value, AppError> {
    let (ready, kind, file, found) = {
        let g = st.lock();
        let kind = g.status.get("kind").and_then(Value::as_str).and_then(Kind::parse);
        (g.status.get("state") == Some(&json!("ready")), kind, g.file.clone(), g.found.clone())
    };
    let (Some(kind), Some(file), true) = (kind, file, ready) else { return Err(error("update.not_ready", "Download the update first.")) };
    if !file.exists() {
        return Err(error("update.not_ready", "Download the update first."));
    }
    set(ctx, st, merged(json!({ "state": "preparing" }), failure_fields(None, None)));
    match prepare_and_close(ctx, st, &file, kind, found) {
        Ok(status) => Ok(status),
        Err(e) if e.code == "update.checksum" => {
            // The file is gone: it has to be downloaded again.
            st.lock().file = None;
            set(ctx, st, merged(json!({ "state": "available", "progress": 0 }), error_fields(&e, None)));
            Err(e)
        }
        Err(e) => {
            let logs = helper_logs(&e.code, &st.dir());
            set(ctx, st, merged(json!({ "state": "ready" }), error_fields(&e, logs.as_deref())));
            Err(e)
        }
    }
}

/// The file is the one this installation downloaded, and its checksum is the signed manifest's: a plain release file of the right
/// kind in the updates folder, which still has the SHA-256 the release gave. A file that does not match is deleted.
fn check_file(st: &UpdateState, file: &Path, kind: Kind, found: &Found) -> Result<(), AppError> {
    let named = file.file_name().and_then(|n| n.to_str()) == Some(found.name.as_str());
    if !named || !is_update_file(&st.dir(), file, kind, std::env::consts::ARCH) {
        return Err(error("update.bad_file", "The update file is not where Finora put it, so it was not installed. Download it again."));
    }
    match verify_file(file, &found.sha256) {
        Ok(()) => Ok(()),
        Err(VerifyError::Io) => Err(AppError::failed()),
        Err(_) => {
            let _ = std::fs::remove_file(file);
            Err(error(
                "update.checksum",
                "The update file didn’t match its checksum, so it was not installed and was deleted. Download it again.",
            ))
        }
    }
}

/// Every Program Files folder this Windows has (32-bit, 64-bit and the one for the native processor).
fn program_files() -> [Option<String>; 3] {
    ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"].map(|name| std::env::var(name).ok())
}

/// The installer of a per-machine install needs administrator rights: refused before anything is changed
/// (see `is_per_machine_install`).
fn refuse_per_machine(exe: &Path, program_files: &[Option<String>]) -> Result<(), AppError> {
    if !is_per_machine_install(&text_of(exe), program_files) {
        return Ok(());
    }
    let folder = exe.parent().unwrap_or(exe).display();
    Err(error(
        "update.per_machine",
        format!("Finora is installed for all users of this computer ({folder}), which it can’t update by itself. Download the installer from {RELEASES} and run it."),
    ))
}

fn safety_copy(ctx: &JobCtx) -> Result<(), AppError> {
    let (dir, now) = ctx.with_core(|w| (w.session().paths().safety_dir.clone(), w.now_ms()))?;
    crate::paths::create_private_dir(&dir).map_err(|_| AppError::failed())?;
    let name = format!("before-update-{}.{TRANSFER_EXTENSION}", stamp(now, ctx.backups().zone()));
    write_transfer(ctx, &dir.join(name), TransferKind::Backup)
}

/// The folder with the logs of a helper that did not take over (a missing helper left none), for the status.
fn helper_logs(code: &str, dir: &Path) -> Option<PathBuf> {
    ["update.helper_failed", "update.helper_blocked", "update.helper_exited", "update.helper_timeout"]
        .contains(&code)
        .then(|| dir.to_owned())
}

/// A safety copy that could not be made stops the update with its own code; a job that was cancelled stays cancelled.
fn backup_failed(e: AppError) -> AppError {
    if e.code == "job.cancelled" {
        return e;
    }
    error("update.backup_failed", format!("The safety copy of the data could not be made, so the update was not started ({}).", e.code))
}

fn prepare_and_close(ctx: &JobCtx, st: &UpdateState, file: &Path, kind: Kind, found: Option<Found>) -> Result<Value, AppError> {
    let Some(found) = found else {
        return Err(error("update.none", "There is no update file for this computer in the latest release."));
    };
    check_file(st, file, kind, &found)?;
    if kind == Kind::Msi {
        if let Ok(exe) = std::env::current_exe() {
            // The resolved path: an 8.3 name or a junction into Program Files is still Program Files.
            refuse_per_machine(&std::fs::canonicalize(&exe).unwrap_or(exe), &program_files())?;
        }
    }
    // A copy of the data as it is now, in case the new version needs to be undone.
    if ctx.with_core(|w| w.session().is_unlocked())? {
        safety_copy(ctx).map_err(backup_failed)?;
    }
    ctx.cancel().check()?;
    if matches!(kind, Kind::Dmg | Kind::Deb) {
        check_file(st, file, kind, &found)?;
        if !ctx.desktop().open_path(file) {
            return Err(error("update.open", "The update was downloaded but couldn’t be opened: the system found no program to open it."));
        }
        return Ok(set(ctx, st, json!({ "state": "opened" })));
    }
    // The note lets the next start tell whether the update went in.
    // The version of the signed manifest, not the status's text, is what is installed and what the note says.
    let latest = found.version.clone();
    let now = ctx.with_core(|w| w.now_ms())?;
    let pending = st.dir().join("pending.json");
    write_private(&pending, json!({ "version": &latest, "at": iso(now) }).to_string().as_bytes())
        .map_err(|_| error("update.start_failed", "The update could not be started: the note about it could not be written."))?;
    let started = check_file(st, file, kind, &found).and_then(|()| match kind {
        Kind::Msi => start_helper(ctx, st, file, &found, &latest),
        _ => install_appimage(ctx.mcp()?.exec(), file),
    });
    if let Err(e) = started {
        let _ = std::fs::remove_file(&pending);
        let _ = std::fs::remove_file(st.dir().join("apply.json"));
        return Err(e);
    }
    let status = set(ctx, st, json!({ "state": "installing" }));
    // Finora closes now (the app ends its event loop): the helper waits for it, or the new AppImage is already starting.
    ctx.emit(AppEvent::Other(json!({ "type": "app.quit", "reason": "update", "delayMs": 300 })));
    Ok(status)
}

/// The words of the helper's window, in the person's language (`updateTexts`); `{{version}}` is left in for the helper.
fn helper_texts(language: &str) -> PlanTexts {
    let catalog = kb_i18n::Catalog::new(language);
    let text = |key: &str| catalog.t(&format!("update.helper.{key}"));
    PlanTexts {
        waiting: text("waiting"),
        installing: text("installing"),
        starting: text("starting"),
        failed: text("failed"),
        cancelled: text("cancelled"),
        not_closed: text("notClosed"),
        disconnecting: text("disconnecting"),
        still_working: text("stillWorking"),
        no_progress: text("noProgress"),
        slow: text("slow"),
        failed_next: text("failedNext"),
    }
}

/// The public code of each outcome the helper's window shows a code for, keyed by the outcome's name.
fn window_codes() -> BTreeMap<String, String> {
    WINDOW_OUTCOMES
        .iter()
        .map(|kind| (kind.as_str().to_owned(), kb_core::error_codes::public(update_failure(*kind, "", -1).code).to_owned()))
        .collect()
}

/// A text setting of prefs.json (`theme`, `language`).
fn pref_text(data_dir: &Path, key: &str) -> Option<String> {
    let text = std::fs::read(data_dir.join("prefs.json")).ok()?;
    serde_json::from_slice::<Value>(&text).ok()?.get(key)?.as_str().map(str::to_owned)
}

/// What starting the Windows update helper needs.
struct HelperJob<'a> {
    exec: &'a dyn Exec,
    /// The helper program of the installation.
    helper: &'a Path,
    dir: &'a Path,
    /// Where the logs of an earlier attempt are kept before this one replaces them.
    last_dir: &'a Path,
    msi: &'a Path,
    sha256: &'a str,
    /// The signed manifest and its signature for the plan.
    manifest: &'a str,
    signature: &'a str,
    /// This program and its process id: the helper waits for the process to end, then starts the program again.
    exe: &'a Path,
    pid: u32,
    to_version: &'a str,
    theme: &'a str,
    texts: PlanTexts,
    codes: BTreeMap<String, String>,
    /// How long to wait for the helper's `started` file.
    limit: Duration,
}

struct Probe<'a> {
    started: PathBuf,
    child: &'a mut dyn kb_mcp::Spawned,
    begin: Instant,
}

impl HelperProbe for Probe<'_> {
    fn started(&mut self) -> bool {
        self.started.exists()
    }

    fn exited(&mut self) -> bool {
        self.child.has_ended()
    }

    fn sleep(&mut self, how_long: Duration) {
        std::thread::sleep(how_long);
    }

    fn now(&mut self) -> Duration {
        self.begin.elapsed()
    }
}

fn text_of(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Windows: starts a copy of the finora-mcp helper that waits for Finora to close, installs the MSI and opens Finora again,
/// showing a progress window in the meantime. It runs from a copy because the MSI replaces the original in resources.
///
/// Finora may only quit when the helper is really running: the helper writes `started` once it has checked its plan, and this
/// returns Ok only then. If the helper ends first, or `started` doesn't show up, this fails and Finora stays open (details are
/// in helper.log).
fn run_helper(j: &HelperJob<'_>) -> Result<(), AppError> {
    if !j.helper.exists() {
        return Err(error(
            "update.helper_missing",
            format!(
                "The update helper is missing from this installation. Download the new version from {RELEASES} and install it yourself."
            ),
        ));
    }
    let copy = j.dir.join(HELPER_COPY);
    let plan_file = j.dir.join("apply.json");
    let started = j.dir.join("started");
    let (log, result) = (j.dir.join("install.log"), j.dir.join("result.json"));
    let plan = build_update_plan(PlanInput {
        pid: j.pid,
        exe: &text_of(j.exe),
        args: Vec::new(),
        msi: &text_of(j.msi),
        sha256: j.sha256,
        manifest: j.manifest,
        signature: j.signature,
        log: &text_of(&log),
        result: &text_of(&result),
        updates_dir: &text_of(j.dir),
        to_version: j.to_version,
        theme: j.theme,
        texts: j.texts.clone(),
        codes: j.codes.clone(),
        windows: cfg!(windows),
    })
    .map_err(|m| error("update.plan", m))?;
    if !j.exe.exists() {
        return Err(error("update.plan", "Finora’s program file was not found, so the update was not started. Finora was left open."));
    }
    // The logs of an earlier attempt are kept before this one replaces them.
    keep_logs(j.dir, j.last_dir);
    // Nothing from an earlier attempt may count for this one.
    for f in [started.clone(), j.dir.join("started.tmp"), result] {
        let _ = std::fs::remove_file(f);
    }
    let _ = std::fs::remove_file(&copy);
    let not_prepared = || error("update.helper_failed", "The update helper could not be prepared in the updates folder.");
    std::fs::copy(j.helper, &copy).map_err(|_| not_prepared())?;
    let plan_json = serde_json::to_vec(&plan).map_err(|_| not_prepared())?;
    write_private(&plan_file, &plan_json).map_err(|_| not_prepared())?;
    let log = j.dir.join("helper.log");
    let stays_open = format!("Finora stays open and nothing was changed. Details are in {}.", log.display());
    // Blocked: the helper could not be started at all (security software, a locked folder).
    let Some(mut child) = j.exec.spawn_detached(&copy, &["--apply-update".to_owned(), text_of(&plan_file)]) else {
        return Err(error("update.helper_blocked", format!("The update helper could not be started. {stays_open}")));
    };
    let outcome = wait_for_helper_start(&mut Probe { started, child: &mut *child, begin: Instant::now() }, j.limit, HELPER_START_POLL);
    match outcome {
        HelperStart::Started => {}
        HelperStart::Timeout => {
            child.kill();
            return Err(error("update.helper_timeout", format!("The update helper did not take over in time. {stays_open}")));
        }
        HelperStart::Exited => {
            return Err(error("update.helper_exited", format!("The update helper ended before it took over. {stays_open}")));
        }
    }
    // The helper goes on by itself.
    Ok(())
}

fn start_helper(ctx: &JobCtx, st: &UpdateState, msi: &Path, found: &Found, to_version: &str) -> Result<(), AppError> {
    let mcp = ctx.mcp()?;
    let exe = std::env::current_exe()
        .map_err(|_| error("update.plan", "Finora’s program file was not found, so the update was not started. Finora was left open."))?;
    let language = pref_text(&st.data_dir, "language").unwrap_or_else(|| "en".into());
    let theme = if pref_text(&st.data_dir, "theme").as_deref() == Some("dark") { "dark" } else { "light" };
    run_helper(&HelperJob {
        exec: mcp.exec(),
        helper: &mcp.env().helper,
        dir: &st.dir(),
        last_dir: &st.last_dir(),
        msi,
        sha256: &found.sha256,
        manifest: &found.manifest,
        signature: &found.signature,
        exe: &exe,
        pid: std::process::id(),
        to_version,
        theme,
        texts: helper_texts(&language),
        codes: window_codes(),
        limit: HELPER_START_LIMIT,
    })
}

/// Replaces the running AppImage with the new one and starts it.
fn install_appimage(exec: &dyn Exec, downloaded: &Path) -> Result<(), AppError> {
    let Some(current) = appimage().filter(|c| c.is_absolute() && c.is_file()) else {
        return Err(error(
            "update.not_writable",
            "Finora can’t find the AppImage it runs from. Download the new AppImage from the release page and replace it yourself.",
        ));
    };
    replace_appimage(exec, downloaded, &current)
}

fn replace_appimage(exec: &dyn Exec, downloaded: &Path, current: &Path) -> Result<(), AppError> {
    let name = current.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let next = current.with_file_name(format!(".{name}.new"));
    let put = std::fs::copy(downloaded, &next).and_then(|_| {
        #[cfg(unix)]
        std::fs::set_permissions(&next, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
        std::fs::rename(&next, current)
    });
    if put.is_err() {
        let _ = std::fs::remove_file(&next);
        return Err(error(
            "update.not_writable",
            format!("Finora can’t replace {}. Download the new AppImage from the release page and replace it yourself.", current.display()),
        ));
    }
    if exec.spawn_detached(current, &[]).is_none() {
        return Err(error(
            "update.relaunch_failed",
            "The new version was put in place but could not be started. Start Finora again yourself.",
        ));
    }
    Ok(())
}

fn open_page(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    let st = ctx.update()?;
    begin(ctx, st)?;
    let page = st.lock().status.get("pageUrl").and_then(Value::as_str).map(str::to_owned);
    // Only pages of this project: the address comes from GitHub's answer.
    let url = page
        .filter(|p| strip_repo(p, "").is_some() && !p.chars().any(|c| c.is_control() || c.is_whitespace()))
        .unwrap_or_else(|| RELEASES.to_owned());
    ctx.desktop().open_url(&url);
    Ok(json!({ "ok": true }))
}

/// Opens the folder with the logs of the update: the one the status names (the folder of this try, or the kept logs of the
/// last one), else the first of the two that exists. The caller gives no path.
fn open_logs(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    let st = ctx.update()?;
    let named = st.lock().status.get("logDir").and_then(Value::as_str).map(str::to_owned);
    let folders = [st.dir(), st.last_dir()];
    let dir = folders
        .iter()
        .find(|d| named.as_deref() == Some(text_of(d).as_str()) && d.is_dir())
        .or_else(|| folders.iter().find(|d| d.is_dir()));
    Ok(json!({ "ok": dir.is_some_and(|d| ctx.desktop().open_path(d)) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_mcp::{ExecOutput, FakeExec, Spawned};

    fn texts() -> PlanTexts {
        helper_texts("en")
    }

    /// A helper that is "started" by writing the `started` file next to the plan, like the real one once its plan is checked.
    struct Writes {
        started: bool,
        calls: Mutex<Vec<(PathBuf, Vec<String>)>>,
    }

    struct Running;

    impl Spawned for Running {
        fn has_ended(&mut self) -> bool {
            false
        }

        fn kill(&mut self) {}
    }

    struct Gone;

    impl Spawned for Gone {
        fn has_ended(&mut self) -> bool {
            true
        }

        fn kill(&mut self) {}
    }

    impl Exec for Writes {
        fn run(&self, _file: &Path, _args: &[String], _timeout: Duration) -> ExecOutput {
            ExecOutput::default()
        }

        fn spawn_detached(&self, file: &Path, args: &[String]) -> Option<Box<dyn Spawned>> {
            self.calls.lock().unwrap().push((file.to_owned(), args.to_vec()));
            if self.started {
                let plan = PathBuf::from(&args[1]);
                std::fs::write(plan.with_file_name("started"), b"").unwrap();
                return Some(Box::new(Running));
            }
            Some(Box::new(Gone))
        }
    }

    struct Rig {
        _root: tempfile::TempDir,
        dir: PathBuf,
        last: PathBuf,
        helper: PathBuf,
        exe: PathBuf,
        msi: PathBuf,
    }

    fn rig() -> Rig {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("data").join("updates");
        std::fs::create_dir_all(&dir).unwrap();
        let (helper, exe) = (root.path().join("finora-mcp"), root.path().join("Finora.exe"));
        std::fs::write(&helper, b"helper program").unwrap();
        std::fs::write(&exe, b"finora").unwrap();
        let msi = dir.join("Finora-0.31.0-win-x64.msi");
        std::fs::write(&msi, b"msi").unwrap();
        let last = root.path().join("data").join(LAST_DIR);
        Rig { _root: root, dir, last, helper, exe, msi }
    }

    const MANIFEST_TEXT: &str = "finora-update 1\nversion 0.31.0\n";
    const SIGNATURE_TEXT: &str = "untrusted comment: x\nsignature line\ntrusted comment: y\nglobal line\n";

    fn job<'a>(r: &'a Rig, exec: &'a dyn Exec) -> HelperJob<'a> {
        HelperJob {
            exec,
            helper: &r.helper,
            dir: &r.dir,
            last_dir: &r.last,
            msi: &r.msi,
            sha256: "AB12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12",
            manifest: MANIFEST_TEXT,
            signature: SIGNATURE_TEXT,
            exe: &r.exe,
            pid: 4242,
            to_version: "0.31.0",
            theme: "dark",
            texts: texts(),
            codes: window_codes(),
            limit: Duration::from_millis(400),
        }
    }

    #[test]
    fn only_plain_release_file_addresses_of_this_project_are_downloaded() {
        // GitHub answers with the repository's own spelling; the owner and repository are compared without regard to case.
        assert!(allowed_download("https://github.com/divemost/Finora/releases/download/v0.31.0/Finora-0.31.0-win-x64.msi"));
        assert!(allowed_download("https://github.com/Divemost/finora/releases/download/v0.31.0/a.msi"));
        assert!(!allowed_download("https://github.com/divemost/Finora/RELEASES/download/v0.31.0/a.msi"));
        let ok = "https://github.com/divemost/Finora/releases/download/v0.31.0/Finora-0.31.0-win-x64.msi";
        assert!(allowed_download(ok));
        for bad in [
            "http://github.com/divemost/Finora/releases/download/v0.31.0/a.msi",
            "https://github.com/divemost/other/releases/download/v0.31.0/a.msi",
            "https://github.com.evil.example/divemost/Finora/releases/download/a.msi",
            "https://evil.example/divemost/Finora/releases/download/a.msi",
            "https://github.com/divemost/Finora/releases/download/../../../evil/a.msi",
            "https://github.com/divemost/Finora/releases/download/v1/./a.msi",
            "https://github.com/divemost/Finora/releases/download/v1/a b.msi",
            "https://github.com/divemost/Finora/releases/download/v1/a\\b.msi",
            "https://github.com/divemost/Finora/releases/download/@evil.example/a.msi",
            "https://github.com/divemost/Finora/releases/download/",
            "https://github.com/divemost/Finora/releases/latest",
            "",
        ] {
            assert!(!allowed_download(bad), "{bad}");
        }
    }

    #[test]
    fn the_helper_is_started_from_a_copy_with_a_plan_and_waited_for() {
        let r = rig();
        let exec = Writes { started: true, calls: Mutex::new(Vec::new()) };
        // Leftovers of an earlier attempt must not count.
        std::fs::write(r.dir.join("result.json"), b"{}").unwrap();
        run_helper(&job(&r, &exec)).unwrap();
        let calls = exec.calls.lock().unwrap();
        assert_eq!(calls.len(), 1);
        let (file, args) = &calls[0];
        assert_eq!(file, &r.dir.join(HELPER_COPY));
        assert_eq!(std::fs::read(file).unwrap(), b"helper program");
        assert_eq!(args, &["--apply-update".to_owned(), r.dir.join("apply.json").to_string_lossy().into_owned()]);
        let plan: Value = serde_json::from_slice(&std::fs::read(r.dir.join("apply.json")).unwrap()).unwrap();
        assert_eq!(
            (plan["v"].as_u64(), plan["pid"].as_u64(), plan["toVersion"].as_str(), plan["theme"].as_str()),
            (Some(2), Some(4242), Some("0.31.0"), Some("dark"))
        );
        // Plan v2 carries the exact manifest and signature text, for the helper to check against its own keys.
        assert_eq!((plan["manifest"].as_str(), plan["signature"].as_str()), (Some(MANIFEST_TEXT), Some(SIGNATURE_TEXT)));
        assert_eq!(plan["msi"].as_str(), Some(r.msi.to_string_lossy().as_ref()));
        assert_eq!(plan["exe"].as_str(), Some(r.exe.to_string_lossy().as_ref()));
        assert_eq!(plan["sha256"].as_str(), Some("ab12".repeat(16).as_str()));
        assert_eq!(plan["args"], json!([]));
        assert_eq!(plan["texts"]["installing"], "Installing Finora {{version}}…");
        // The window's last line: its words (with the place for the code) and the public code of each outcome.
        assert!(plan["texts"]["failedNext"].as_str().unwrap().contains("{{code}}"));
        assert_eq!(plan["codes"]["busy"], "UPD-019");
        assert!(!r.dir.join("result.json").exists());
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(r.dir.join("apply.json")).unwrap().permissions()) & 0o777,
            0o600
        );
    }

    #[test]
    fn a_helper_that_cannot_start_ends_first_or_never_says_started_keeps_finora_open() {
        let r = rig();
        // Ended before it took over.
        let gone = Writes { started: false, calls: Mutex::new(Vec::new()) };
        let e = run_helper(&job(&r, &gone)).unwrap_err();
        assert_eq!(e.code, "update.helper_exited");
        assert!(e.message.contains("nothing was changed") && e.message.contains("helper.log"), "{}", e.message);
        // Running, but silent: stopped after the limit.
        let silent = FakeExec::new(vec![ExecOutput { ok: true, ..Default::default() }]);
        let started = Instant::now();
        let e = run_helper(&job(&r, &silent)).unwrap_err();
        assert_eq!(e.code, "update.helper_timeout");
        assert!(e.message.contains("nothing was changed") && e.message.contains("helper.log"), "{}", e.message);
        assert!(started.elapsed() >= Duration::from_millis(400));
        // Could not be started at all (security software, a locked folder).
        let e = run_helper(&job(&r, &FakeExec::new(Vec::new()))).unwrap_err();
        assert_eq!(e.code, "update.helper_blocked");
        assert!(e.message.contains("could not be started"), "{}", e.message);
    }

    #[test]
    fn the_logs_of_an_attempt_survive_the_next_try() {
        let r = rig();
        for (name, text) in [
            ("install.log", "Action start 10:00:00: InstallFiles.\nReturn value 3.\n"),
            ("helper.log", "helper says no"),
            ("result.json", "{\"outcome\":\"busy\"}"),
            ("apply.json", "plan"),
        ] {
            std::fs::write(r.dir.join(name), text).unwrap();
        }
        // The second try replaces result.json and its neighbours, but not what was kept from the first.
        let gone = Writes { started: false, calls: Mutex::new(Vec::new()) };
        assert_eq!(run_helper(&job(&r, &gone)).unwrap_err().code, "update.helper_exited");
        assert!(!r.dir.join("result.json").exists());
        assert_eq!(std::fs::read_to_string(r.last.join("install.log")).unwrap(), "Action start 10:00:00: InstallFiles.\nReturn value 3.\n");
        assert_eq!(std::fs::read_to_string(r.last.join("helper.log")).unwrap(), "helper says no");
        assert_eq!(std::fs::read_to_string(r.last.join("result.json")).unwrap(), "{\"outcome\":\"busy\"}");
        // Only the logs are kept, not the plan.
        assert!(!r.last.join("apply.json").exists());
        // A try that left no logs does not wipe what is kept.
        std::fs::remove_file(r.dir.join("install.log")).unwrap();
        std::fs::remove_file(r.dir.join("helper.log")).unwrap();
        assert_eq!(run_helper(&job(&r, &gone)).unwrap_err().code, "update.helper_exited");
        assert!(std::fs::read_to_string(r.last.join("install.log")).unwrap().contains("Return value 3"));
    }

    /// A Windows Installer log as it is written (UTF-16, with its property dump) keeps its actions and errors and loses what names
    /// the person.
    #[test]
    fn a_kept_install_log_has_no_properties_and_no_names() {
        let r = rig();
        let log = [
            "=== Verbose logging started: 5/12/2026  10:00:00 ===",
            "MSI (s) (A4:B0) [10:00:01:123]: PROPERTY CHANGE: Adding LogonUser property. Property(S): LogonUser = jdoe",
            "Property(C): USERNAME = Jan Jansen",
            "Property(S): ComputerName = JANS-PC",
            "Property(S): UserSID = S-1-5-21-1111111111-2222222222-3333333333-1001",
            "Action start 10:00:02: InstallFiles.",
            "MSI (s) (A4:B0) [10:00:03:000]: Executing op: FileCopy(SourceName=a.dll,DestName=C:\\Users\\jdoe\\AppData\\Local\\Programs\\Finora\\a.dll)",
            "Error 1603. Fatal error during installation. C:\\Users\\jdoe\\AppData\\Roaming\\Finora\\updates\\x.msi on JANS-PC by Jan Jansen",
            "Action ended 10:00:04: InstallFiles. Return value 3.",
        ]
        .join("\r\n");
        let mut raw = vec![0xFF, 0xFE];
        raw.extend(log.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(r.dir.join("install.log"), raw).unwrap();
        let who = Who { profile: "C:\\Users\\jdoe".into(), user: "Jan Jansen".into(), computer: "JANS-PC".into() };
        let kept = kept_text("install.log", &std::fs::read(r.dir.join("install.log")).unwrap(), &who);
        for secret in ["jdoe", "Jan Jansen", "JANS-PC", "S-1-5-21", "1111111111", "Property("] {
            assert!(!kept.contains(secret), "{secret} in {kept}");
        }
        assert!(kept.contains("Action start 10:00:02: InstallFiles.") && kept.contains("Return value 3."), "{kept}");
        assert!(kept.contains("Error 1603") && kept.contains("<user>"), "{kept}");
        assert!(!kept.contains("PROPERTY CHANGE") || !kept.contains("LogonUser = jdoe"), "{kept}");
        // helper.log is not reduced, only its names are replaced.
        assert_eq!(kept_text("helper.log", b"ok for Jan Jansen at S-1-5-21-1-2-3-4", &who), "ok for <user> at <sid>");
        // Through the real function the file on disk holds the same.
        keep_logs(&r.dir, &r.last);
        assert!(!std::fs::read_to_string(r.last.join("install.log")).unwrap().contains("Property("));
    }

    #[test]
    fn kept_logs_are_cut_to_their_end_on_a_character() {
        let r = rig();
        let line = "Return value 3. é\n";
        let long = line.repeat(KEPT_LOG_BYTES / line.len() + 50);
        std::fs::write(r.dir.join("helper.log"), &long).unwrap();
        keep_logs(&r.dir, &r.last);
        let kept = std::fs::read_to_string(r.last.join("helper.log")).unwrap();
        assert!(kept.len() <= KEPT_LOG_BYTES && long.ends_with(&kept));
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(r.last.join("helper.log")).unwrap().permissions()) & 0o777,
            0o600
        );
    }

    #[test]
    fn a_per_machine_install_is_refused_with_its_own_code() {
        let files = [Some("C:\\Program Files".to_owned()), None, None];
        let e = refuse_per_machine(Path::new("C:\\Program Files\\Finora\\Finora.exe"), &files).unwrap_err();
        assert_eq!(e.code, "update.per_machine");
        assert!(e.message.contains("all users"), "{}", e.message);
        assert!(refuse_per_machine(Path::new("C:\\Users\\a\\AppData\\Local\\Programs\\Finora\\Finora.exe"), &files).is_ok());
    }

    #[test]
    fn every_outcome_the_window_shows_has_a_registered_code_and_every_helper_text_has_words() {
        let codes = window_codes();
        assert_eq!(codes.len(), WINDOW_OUTCOMES.len());
        assert!(codes.values().all(|c| c.starts_with("UPD-")), "{codes:?}");
        assert_eq!(
            (codes["cancelled"].as_str(), codes["timeout"].as_str(), codes["no_installer"].as_str()),
            ("UPD-018", "UPD-025", "UPD-024")
        );
        for lang in kb_i18n::LANGUAGES {
            let t = helper_texts(lang);
            for (name, text) in [
                ("waiting", &t.waiting),
                ("installing", &t.installing),
                ("starting", &t.starting),
                ("failed", &t.failed),
                ("cancelled", &t.cancelled),
                ("notClosed", &t.not_closed),
                ("disconnecting", &t.disconnecting),
                ("stillWorking", &t.still_working),
                ("noProgress", &t.no_progress),
                ("slow", &t.slow),
                ("failedNext", &t.failed_next),
            ] {
                assert!(!text.is_empty() && !text.starts_with("update.helper"), "{lang} {name}: {text}");
            }
            assert!(t.failed_next.contains("{{code}}"), "{lang}");
        }
    }

    #[test]
    fn nothing_is_started_when_the_helper_is_missing_or_the_plan_is_refused() {
        let r = rig();
        let exec = Writes { started: true, calls: Mutex::new(Vec::new()) };
        std::fs::remove_file(&r.helper).unwrap();
        assert_eq!(run_helper(&job(&r, &exec)).unwrap_err().code, "update.helper_missing");
        std::fs::write(&r.helper, b"helper program").unwrap();
        // The file to install is outside the updates folder.
        let outside = r.dir.parent().unwrap().join("Finora-0.31.0-win-x64.msi");
        let mut j = job(&r, &exec);
        j.msi = &outside;
        assert_eq!(run_helper(&j).unwrap_err().code, "update.plan");
        // A development run (not Finora.exe) cannot be updated.
        let dev = r.dir.join("..").join("target-debug-electron.exe");
        std::fs::write(&dev, b"x").unwrap();
        let mut j = job(&r, &exec);
        j.exe = &dev;
        assert!(run_helper(&j).unwrap_err().message.contains("development run"));
        // A program file that is gone.
        let mut j = job(&r, &exec);
        let gone = r.dir.join("..").join("Missing").join("Finora.exe");
        j.exe = &gone;
        assert!(run_helper(&j).unwrap_err().message.contains("program file was not found"));
        assert!(exec.calls.lock().unwrap().is_empty());
        assert!(!r.dir.join("apply.json").exists() && !r.dir.join(HELPER_COPY).exists());
    }

    #[test]
    fn the_appimage_is_replaced_whole_and_started() {
        let root = tempfile::tempdir().unwrap();
        let (current, downloaded) = (root.path().join("Finora.AppImage"), root.path().join("new.AppImage"));
        std::fs::write(&current, b"old").unwrap();
        std::fs::write(&downloaded, b"new").unwrap();
        let exec = FakeExec::new(vec![ExecOutput { ok: true, ..Default::default() }]);
        replace_appimage(&exec, &downloaded, &current).unwrap();
        assert_eq!(std::fs::read(&current).unwrap(), b"new");
        assert!(!root.path().join(".Finora.AppImage.new").exists());
        assert_eq!(exec.calls()[0].file, current);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&current).unwrap().permissions()) & 0o777, 0o755);
        // The new version cannot start: said, not hidden.
        let e = replace_appimage(&FakeExec::new(Vec::new()), &downloaded, &current).unwrap_err();
        assert_eq!(e.code, "update.relaunch_failed");
        // The folder cannot be written to: the old file stays.
        let missing = root.path().join("gone").join("Finora.AppImage");
        assert_eq!(replace_appimage(&exec, &downloaded, &missing).unwrap_err().code, "update.not_writable");
    }

    fn state(dir: &Path) -> (UpdateState, Inner) {
        let st = UpdateState::new(dir.to_path_buf(), "0.30.0", None);
        let inner = Inner { status: initial_status("0.30.0", true), ..Inner::default() };
        (st, inner)
    }

    fn note(dir: &Path, version: &str, at: &str) {
        let updates = dir.join("updates");
        std::fs::create_dir_all(&updates).unwrap();
        std::fs::write(updates.join("pending.json"), json!({ "version": version, "at": at }).to_string()).unwrap();
        std::fs::write(updates.join("Finora-0.31.0-win-x64.msi"), b"msi").unwrap();
        std::fs::write(updates.join("old.msi.partial"), b"x").unwrap();
        std::fs::write(updates.join("install.log"), b"Action start 1: X.").unwrap();
    }

    #[test]
    fn after_a_restart_a_failed_update_is_reported_and_a_finished_one_is_cleaned_up() {
        let root = tempfile::tempdir().unwrap();
        let now = kb_update::parse_iso_ms("2026-11-14T10:10:00.000Z").unwrap();
        let updates = root.path().join("updates");
        // The update did not go in and the helper said why.
        note(root.path(), "0.31.0", "2026-11-14T10:00:00.000Z");
        std::fs::write(updates.join("result.json"), json!({ "outcome": "cancelled" }).to_string()).unwrap();
        let (st, mut g) = state(root.path());
        after_restart(&st, &mut g, now);
        assert_eq!(g.status["state"], "error");
        assert_eq!(g.status["latest"], "0.31.0");
        let failure = g.failed_install.clone().unwrap();
        assert_eq!((failure.code, failure.vars["version"].as_str()), ("update.msi_cancelled", "0.31.0"));
        assert_eq!(g.status["errorCode"], "update.msi_cancelled");
        assert_eq!(g.status["errorVars"]["version"], "0.31.0");
        assert_eq!(g.status["logDir"], text_of(&root.path().join(LAST_DIR)));
        assert!(!updates.join("pending.json").exists() && updates.join("Finora-0.31.0-win-x64.msi").exists());
        // The logs are kept for the report and for "Open log folder".
        let kept = root.path().join(LAST_DIR);
        assert_eq!(std::fs::read(kept.join("install.log")).unwrap(), b"Action start 1: X.\n");
        assert!(kept.join("result.json").exists() && !kept.join("pending.json").exists());
        // The next start finds no note: only leftovers of a download that never finished go.
        let (st, mut g) = state(root.path());
        after_restart(&st, &mut g, now);
        assert_eq!(g.status["state"], "idle");
        assert!(!updates.join("old.msi.partial").exists());
        // Still being installed (a young note, no result): nothing is touched.
        note(root.path(), "0.31.0", "2026-11-14T10:08:00.000Z");
        std::fs::remove_file(updates.join("result.json")).unwrap();
        let (st, mut g) = state(root.path());
        after_restart(&st, &mut g, now);
        assert_eq!(g.status["state"], "idle");
        assert!(updates.join("pending.json").exists() && updates.join("old.msi.partial").exists());
        // The new version runs: the folder goes (the note last).
        std::fs::remove_dir_all(&kept).unwrap();
        let mut g = Inner { status: initial_status("0.31.0", true), ..Inner::default() };
        let st = UpdateState::new(root.path().to_path_buf(), "0.31.0", None);
        after_restart(&st, &mut g, now);
        assert!(!updates.exists());
        // ... but the logs of the update that went in outlive the clean-up.
        assert_eq!(std::fs::read(kept.join("install.log")).unwrap(), b"Action start 1: X.\n");
        // An unreadable note is cleaned up too.
        std::fs::create_dir_all(&updates).unwrap();
        std::fs::write(updates.join("pending.json"), b"{broken").unwrap();
        after_restart(&st, &mut g, now);
        assert!(!updates.exists());
    }
}
