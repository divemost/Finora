//! Service operations: update.status, update.check, update.download, update.install, update.openPage (src/main/update.ts,
//! src/core/update.ts; the pure parts are in `kb-update`). Kasboek asks GitHub for the latest release of this project (at the
//! person's request), downloads the file for this computer, checks it against the SHA-256 the release gives, makes a backup and
//! installs it:
//! - Windows: a copy of the helper (`kasboek-mcp --apply-update`) installs the MSI after Kasboek closes, then starts Kasboek;
//! - Linux AppImage: the file is replaced and started again;
//! - Linux .deb and macOS .dmg: the file is opened, and the person finishes the install.
//!
//! This runs downloaded installers, so it is strict. Only https addresses of this repository's release files are fetched, and
//! only from GitHub's own hosts, also across redirects (`HttpRequest::only_hosts`). A file is written to `updates/` as a
//! partial file and renamed only once its SHA-256 is the one the release gave; before anything is installed the file is checked
//! to be a plain release file in that folder, and its checksum is checked again. No shell is involved, and the person's data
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
    build_update_plan, checksum_from_sums, download, install_kind, is_update_file, judge_pending, newer, parse_release, pick_asset,
    safe_asset_name, sums_asset, verify_file, wait_for_helper_start, write_private, Asset, Chunk, Download, DownloadError, HelperProbe,
    HelperStart, Kind, PlanInput, PlanTexts, Release, VerifyError, HELPER_START_LIMIT, HELPER_START_POLL, MAX_DOWNLOAD_BYTES,
    MAX_SUMS_BYTES,
};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

const LATEST: &str = "https://api.github.com/repos/divemost/kasboek/releases/latest";
const RELEASES: &str = "https://github.com/divemost/kasboek/releases/latest";
/// Release pages that may be opened in the browser.
const PAGE_PREFIX: &str = "https://github.com/divemost/kasboek/";
/// The only addresses of release files that are downloaded.
const DOWNLOAD_PREFIX: &str = "https://github.com/divemost/kasboek/releases/download/";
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
const HELPER_COPY: &str = "kasboek-update.exe";
const CHECK_FAILED: &str = "Could not reach GitHub to look for updates.";
const DOWNLOAD_STOPPED: &str = "The download stopped. Check the connection and try again.";
const NO_CHECKSUM: &str =
    "The release has no checksum for this file, so Kasboek won’t install it. Download it from the release page instead.";

pub(super) fn register(table: &mut ServiceTable) {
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
    size: Option<u64>,
    sha256: Option<String>,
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
    failed_install: Option<String>,
    last_sent: Option<Instant>,
}

/// What the updater knows, for one service: the status the screens show (`update.changed`), what the last check found, the
/// downloaded file. One per `CoreService`.
pub(crate) struct UpdateState {
    data_dir: PathBuf,
    current: String,
    inner: Mutex<Inner>,
}

impl UpdateState {
    pub(crate) fn new(data_dir: PathBuf, current: &str) -> Self {
        Self { data_dir, current: current.to_owned(), inner: Mutex::new(Inner::default()) }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn dir(&self) -> PathBuf {
        self.data_dir.join("updates")
    }

    fn snapshot(&self) -> Value {
        Value::Object(self.lock().status.clone())
    }
}

fn error(code: &str, message: impl Into<String>) -> AppError {
    AppError::new(code, message)
}

fn initial_status(current: &str, supported: bool) -> Map<String, Value> {
    let Value::Object(m) = json!({
        "state": "idle", "current": current, "latest": null, "notes": null, "pageUrl": null, "kind": null, "sizeBytes": null,
        "progress": 0, "error": null, "lastCheckedAt": null, "supported": supported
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
        match verdict {
            Some(kb_update::Pending::StillRunning) => return,
            Some(kb_update::Pending::Failed(message)) => {
                g.failed_install = Some(message.clone());
                let latest = note.as_ref().and_then(|n| n.get("version")).cloned().unwrap_or(Value::Null);
                g.status.insert("state".into(), json!("error"));
                g.status.insert("latest".into(), latest);
                g.status.insert("error".into(), json!(message));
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
fn clean_dir(dir: &Path) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten().filter(|e| e.file_name() != "pending.json") {
            let path = e.path();
            let _ = if e.file_type().is_ok_and(|t| t.is_dir()) { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
        }
    }
    let _ = std::fs::remove_dir_all(dir);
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

/// Only plain addresses of this repository's release files: nothing that could climb out of that path or carry another
/// address in it.
fn allowed_download(url: &str) -> bool {
    url.strip_prefix(DOWNLOAD_PREFIX).is_some_and(|rest| {
        !rest.is_empty()
            && !rest.split('/').any(|part| part == "." || part == "..")
            && !rest.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\' || c == '@')
    })
}

/// Why a check stopped: what to tell, or that the job was cancelled (the lock came).
enum Stopped {
    Say(String),
    Cancelled(AppError),
}

fn cancelled(e: AppError) -> Stopped {
    Stopped::Cancelled(e)
}

fn get(ctx: &JobCtx, req: HttpRequest) -> Result<HttpResponse, Stopped> {
    ctx.cancel().check().map_err(cancelled)?;
    ctx.http().send(req).map_err(|e| match e {
        HttpError::Cancelled => cancelled(error("job.cancelled", "The job was cancelled.")),
        _ => Stopped::Say(CHECK_FAILED.into()),
    })
}

fn is_ok(status: u16) -> bool {
    (200..300).contains(&status)
}

/// The checksum from GitHub's own record of the file, else from a SHA256SUMS.txt in the release.
fn checksum(ctx: &JobCtx, assets: &[Asset], name: &str) -> Result<Option<String>, Stopped> {
    if let Some(own) = assets.iter().find(|a| a.name == name).and_then(Asset::digest_sha256) {
        return Ok(Some(own));
    }
    let Some(sums) = sums_asset(assets).filter(|a| allowed_download(&a.url)) else { return Ok(None) };
    let mut req = HttpRequest::get(&sums.url).header("Cache-Control", "no-cache").only_hosts(&FILE_HOSTS);
    req.max_body = MAX_SUMS_BYTES;
    let res = get(ctx, req)?;
    Ok(is_ok(res.status).then(|| checksum_from_sums(&String::from_utf8_lossy(&res.body), name)).flatten())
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
        return Err(Stopped::Say(format!("GitHub answered {}.", res.status)));
    }
    serde_json::from_slice(&res.body).map(Some).map_err(|_| Stopped::Say(CHECK_FAILED.into()))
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
    let (supported, failed_install) = {
        let mut g = st.lock();
        let supported = g.status.get("supported").and_then(Value::as_bool).unwrap_or(false);
        let state = g.status.get("state").and_then(Value::as_str).unwrap_or_default();
        if supported && (g.checking || ["downloading", "preparing", "installing"].contains(&state)) {
            return Ok(Value::Object(g.status.clone()));
        }
        if supported {
            g.checking = true;
        }
        (supported, g.failed_install.clone())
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
    set(ctx, st, json!({ "state": "checking", "error": failed_install }));
    match run_check(ctx, st, failed_install) {
        Ok(status) => Ok(status),
        Err(Stopped::Say(message)) => {
            let now = ctx.with_core(|w| w.now_ms()).unwrap_or_default();
            Ok(set(ctx, st, json!({ "state": "error", "error": message, "lastCheckedAt": iso(now) })))
        }
        Err(Stopped::Cancelled(e)) => {
            set(ctx, st, json!({ "state": "idle" }));
            Err(e)
        }
    }
}

fn run_check(ctx: &JobCtx, st: &UpdateState, failed_install: Option<String>) -> Result<Value, Stopped> {
    let json = latest_release(ctx)?;
    let release = json.as_ref().map(parse_release);
    let last_checked = iso(ctx.with_core(|w| w.now_ms()).map_err(cancelled)?);
    let newer_release = release.as_ref().filter(|r| !r.draft && !r.prerelease && r.tag.as_deref().is_some_and(|t| newer(t, &st.current)));
    let Some(r) = newer_release else {
        st.lock().found = None;
        let latest = release.as_ref().and_then(Release::version).map_or(Value::Null, |v| json!(v));
        return Ok(set(ctx, st, json!({ "state": "none", "error": null, "latest": latest, "lastCheckedAt": last_checked })));
    };
    let kind = kind_here(ctx).map_err(cancelled)?;
    let candidate = kind.and_then(|k| pick_asset(&r.assets, |a| a.name.as_str(), k, std::env::consts::ARCH));
    // A file name ends up on disk and in the Windows update plan: refuse anything but plain names.
    let found = match candidate.filter(|a| safe_asset_name(&a.name) && allowed_download(&a.url)) {
        Some(a) => Some(Found { name: a.name.clone(), url: a.url.clone(), size: a.size, sha256: checksum(ctx, &r.assets, &a.name)? }),
        None => None,
    };
    // Downloaded before (e.g. "Later" after the download): ready again.
    let have = {
        let mut g = st.lock();
        let have = found.as_ref().is_some_and(|f| st.dir().join(&f.name).exists())
            && g.status.get("state") == Some(&json!("ready"))
            && g.file.is_some();
        g.found = found.clone();
        have
    };
    Ok(set(
        ctx,
        st,
        json!({
            "state": if have { "ready" } else { "available" },
            "error": failed_install,
            "latest": r.version(),
            "notes": r.body,
            "pageUrl": r.html_url,
            "kind": found.as_ref().and(kind).map(Kind::as_str),
            "sizeBytes": found.as_ref().and_then(|f| f.size),
            "progress": if have { 1 } else { 0 },
            "lastCheckedAt": last_checked,
        }),
    ))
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
    let Some(sha256) = found.sha256.clone() else { return Err(error("update.no_checksum", NO_CHECKSUM)) };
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
        g.status.insert("error".into(), Value::Null);
    }
    set(ctx, st, json!({}));
    let job = Download { dir: &dir, name: &found.name, sha256: &sha256, size: found.size };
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
        Err(DownloadError::Cancelled) => {
            set(ctx, st, json!({ "state": "available", "progress": 0 }));
            Err(error("job.cancelled", "The job was cancelled."))
        }
        Err(e) => {
            let message = match e {
                DownloadError::Status(s) => format!("The download failed ({s})."),
                DownloadError::Checksum => "The downloaded file doesn’t match its checksum, so it was deleted. Try again later.".to_owned(),
                _ => DOWNLOAD_STOPPED.to_owned(),
            };
            Ok(set(ctx, st, json!({ "state": "error", "error": message })))
        }
    }
}

fn install(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    let st = ctx.update()?;
    begin(ctx, st)?;
    // One install at a time: a second click gets the current status. After a start that closes Kasboek the guard stays on.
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
    set(ctx, st, json!({ "state": "preparing", "error": null }));
    match prepare_and_close(ctx, st, &file, kind, found) {
        Ok(status) => Ok(status),
        Err(e) if e.code == "update.checksum" => {
            // The file is gone: it has to be downloaded again.
            st.lock().file = None;
            set(ctx, st, json!({ "state": "available", "progress": 0, "error": e.message }));
            Err(e)
        }
        Err(e) => {
            set(ctx, st, json!({ "state": "ready", "error": e.message }));
            Err(e)
        }
    }
}

/// The file is the one this installation downloaded, and its checksum is the release's: a plain release file of the right
/// kind in the updates folder, which still has the SHA-256 the release gave. A file that does not match is deleted.
fn check_file(st: &UpdateState, file: &Path, kind: Kind, found: &Found) -> Result<(), AppError> {
    let Some(sha256) = &found.sha256 else { return Err(error("update.no_checksum", NO_CHECKSUM)) };
    let named = file.file_name().and_then(|n| n.to_str()) == Some(found.name.as_str());
    if !named || !is_update_file(&st.dir(), file, kind, std::env::consts::ARCH) {
        return Err(error("update.bad_file", "The update file is not where Kasboek put it, so it was not installed. Download it again."));
    }
    match verify_file(file, sha256) {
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

fn prepare_and_close(ctx: &JobCtx, st: &UpdateState, file: &Path, kind: Kind, found: Option<Found>) -> Result<Value, AppError> {
    let Some(found) = found else { return Err(error("update.no_checksum", NO_CHECKSUM)) };
    check_file(st, file, kind, &found)?;
    // A copy of the data as it is now, in case the new version needs to be undone.
    if ctx.with_core(|w| w.session().is_unlocked())? {
        let (dir, now) = ctx.with_core(|w| (w.session().paths().safety_dir.clone(), w.now_ms()))?;
        crate::paths::create_private_dir(&dir).map_err(|_| AppError::failed())?;
        let name = format!("before-update-{}.{TRANSFER_EXTENSION}", stamp(now, ctx.backups().zone()));
        write_transfer(ctx, &dir.join(name), TransferKind::Backup)?;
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
    let (latest, now) = (st.lock().status.get("latest").cloned().unwrap_or(Value::Null), ctx.with_core(|w| w.now_ms())?);
    let pending = st.dir().join("pending.json");
    write_private(&pending, json!({ "version": latest, "at": iso(now) }).to_string().as_bytes()).map_err(|_| AppError::failed())?;
    let started = check_file(st, file, kind, &found).and_then(|()| match kind {
        Kind::Msi => start_helper(ctx, st, file, &found, latest.as_str().unwrap_or_default()),
        _ => install_appimage(ctx.mcp()?.exec(), file),
    });
    if let Err(e) = started {
        let _ = std::fs::remove_file(&pending);
        let _ = std::fs::remove_file(st.dir().join("apply.json"));
        return Err(e);
    }
    let status = set(ctx, st, json!({ "state": "installing" }));
    // Kasboek closes now (the app ends its event loop): the helper waits for it, or the new AppImage is already starting.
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
    }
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
    msi: &'a Path,
    sha256: &'a str,
    /// This program and its process id: the helper waits for the process to end, then starts the program again.
    exe: &'a Path,
    pid: u32,
    to_version: &'a str,
    theme: &'a str,
    texts: PlanTexts,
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

/// Windows: starts a copy of the kasboek-mcp helper that waits for Kasboek to close, installs the MSI and opens Kasboek again,
/// showing a progress window in the meantime. It runs from a copy because the MSI replaces the original in resources.
///
/// Kasboek may only quit when the helper is really running: the helper writes `started` once it has checked its plan, and this
/// returns Ok only then. If the helper ends first, or `started` doesn't show up, this fails and Kasboek stays open (details are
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
        log: &text_of(&log),
        result: &text_of(&result),
        updates_dir: &text_of(j.dir),
        to_version: j.to_version,
        theme: j.theme,
        texts: j.texts.clone(),
        windows: cfg!(windows),
    })
    .map_err(|m| error("update.plan", m))?;
    if !j.exe.exists() {
        return Err(error("update.plan", "Kasboek’s program file was not found, so the update was not started. Kasboek was left open."));
    }
    // Nothing from an earlier attempt may count for this one.
    for f in [started.clone(), j.dir.join("started.tmp"), result] {
        let _ = std::fs::remove_file(f);
    }
    let _ = std::fs::remove_file(&copy);
    std::fs::copy(j.helper, &copy).map_err(|_| AppError::failed())?;
    let plan_json = serde_json::to_vec(&plan).map_err(|_| AppError::failed())?;
    write_private(&plan_file, &plan_json).map_err(|_| AppError::failed())?;
    let failed = || {
        error(
            "update.helper_failed",
            format!(
                "The update could not be started, so Kasboek stays open and nothing was changed. Details are in {}.",
                j.dir.join("helper.log").display()
            ),
        )
    };
    let Some(mut child) = j.exec.spawn_detached(&copy, &["--apply-update".to_owned(), text_of(&plan_file)]) else { return Err(failed()) };
    let outcome = wait_for_helper_start(&mut Probe { started, child: &mut *child, begin: Instant::now() }, j.limit, HELPER_START_POLL);
    if outcome != HelperStart::Started {
        if outcome == HelperStart::Timeout {
            child.kill();
        }
        return Err(failed());
    }
    // The helper goes on by itself.
    Ok(())
}

fn start_helper(ctx: &JobCtx, st: &UpdateState, msi: &Path, found: &Found, to_version: &str) -> Result<(), AppError> {
    let mcp = ctx.mcp()?;
    let sha256 = found.sha256.as_deref().ok_or_else(|| error("update.no_checksum", NO_CHECKSUM))?;
    let exe = std::env::current_exe()
        .map_err(|_| error("update.plan", "Kasboek’s program file was not found, so the update was not started. Kasboek was left open."))?;
    let language = pref_text(&st.data_dir, "language").unwrap_or_else(|| "en".into());
    let theme = if pref_text(&st.data_dir, "theme").as_deref() == Some("dark") { "dark" } else { "light" };
    run_helper(&HelperJob {
        exec: mcp.exec(),
        helper: &mcp.env().helper,
        dir: &st.dir(),
        msi,
        sha256,
        exe: &exe,
        pid: std::process::id(),
        to_version,
        theme,
        texts: helper_texts(&language),
        limit: HELPER_START_LIMIT,
    })
}

/// Replaces the running AppImage with the new one and starts it.
fn install_appimage(exec: &dyn Exec, downloaded: &Path) -> Result<(), AppError> {
    let Some(current) = appimage().filter(|c| c.is_absolute() && c.is_file()) else {
        return Err(error(
            "update.not_writable",
            "Kasboek can’t find the AppImage it runs from. Download the new AppImage from the release page and replace it yourself.",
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
            format!(
                "Kasboek can’t replace {}. Download the new AppImage from the release page and replace it yourself.",
                current.display()
            ),
        ));
    }
    if exec.spawn_detached(current, &[]).is_none() {
        return Err(error(
            "update.helper_failed",
            "The new version was put in place but could not be started. Start Kasboek again yourself.",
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
        .filter(|p| p.starts_with(PAGE_PREFIX) && !p.chars().any(|c| c.is_control() || c.is_whitespace()))
        .unwrap_or_else(|| RELEASES.to_owned());
    ctx.desktop().open_url(&url);
    Ok(json!({ "ok": true }))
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
        helper: PathBuf,
        exe: PathBuf,
        msi: PathBuf,
    }

    fn rig() -> Rig {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("data").join("updates");
        std::fs::create_dir_all(&dir).unwrap();
        let (helper, exe) = (root.path().join("kasboek-mcp"), root.path().join("Kasboek.exe"));
        std::fs::write(&helper, b"helper program").unwrap();
        std::fs::write(&exe, b"kasboek").unwrap();
        let msi = dir.join("Kasboek-0.31.0-win-x64.msi");
        std::fs::write(&msi, b"msi").unwrap();
        Rig { _root: root, dir, helper, exe, msi }
    }

    fn job<'a>(r: &'a Rig, exec: &'a dyn Exec) -> HelperJob<'a> {
        HelperJob {
            exec,
            helper: &r.helper,
            dir: &r.dir,
            msi: &r.msi,
            sha256: "AB12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12",
            exe: &r.exe,
            pid: 4242,
            to_version: "0.31.0",
            theme: "dark",
            texts: texts(),
            limit: Duration::from_millis(400),
        }
    }

    #[test]
    fn only_plain_release_file_addresses_of_this_project_are_downloaded() {
        let ok = "https://github.com/divemost/kasboek/releases/download/v0.31.0/Kasboek-0.31.0-win-x64.msi";
        assert!(allowed_download(ok));
        for bad in [
            "http://github.com/divemost/kasboek/releases/download/v0.31.0/a.msi",
            "https://github.com/divemost/other/releases/download/v0.31.0/a.msi",
            "https://github.com.evil.example/divemost/kasboek/releases/download/a.msi",
            "https://evil.example/divemost/kasboek/releases/download/a.msi",
            "https://github.com/divemost/kasboek/releases/download/../../../evil/a.msi",
            "https://github.com/divemost/kasboek/releases/download/v1/./a.msi",
            "https://github.com/divemost/kasboek/releases/download/v1/a b.msi",
            "https://github.com/divemost/kasboek/releases/download/v1/a\\b.msi",
            "https://github.com/divemost/kasboek/releases/download/@evil.example/a.msi",
            "https://github.com/divemost/kasboek/releases/download/",
            "https://github.com/divemost/kasboek/releases/latest",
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
            (Some(1), Some(4242), Some("0.31.0"), Some("dark"))
        );
        assert_eq!(plan["msi"].as_str(), Some(r.msi.to_string_lossy().as_ref()));
        assert_eq!(plan["exe"].as_str(), Some(r.exe.to_string_lossy().as_ref()));
        assert_eq!(plan["sha256"].as_str(), Some("ab12".repeat(16).as_str()));
        assert_eq!(plan["args"], json!([]));
        assert_eq!(plan["texts"]["installing"], "Installing Kasboek {{version}}…");
        assert!(!r.dir.join("result.json").exists());
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(r.dir.join("apply.json")).unwrap().permissions()) & 0o777,
            0o600
        );
    }

    #[test]
    fn a_helper_that_ends_first_or_never_says_started_keeps_kasboek_open() {
        let r = rig();
        let gone = Writes { started: false, calls: Mutex::new(Vec::new()) };
        assert_eq!(run_helper(&job(&r, &gone)).unwrap_err().code, "update.helper_failed");
        // Running, but silent: stopped after the limit.
        let silent = FakeExec::new(vec![ExecOutput { ok: true, ..Default::default() }]);
        let started = Instant::now();
        let e = run_helper(&job(&r, &silent)).unwrap_err();
        assert_eq!(e.code, "update.helper_failed");
        assert!(e.message.contains("nothing was changed") && e.message.contains("helper.log"), "{}", e.message);
        assert!(started.elapsed() >= Duration::from_millis(400));
        // Could not be started at all.
        assert_eq!(run_helper(&job(&r, &FakeExec::new(Vec::new()))).unwrap_err().code, "update.helper_failed");
    }

    #[test]
    fn nothing_is_started_when_the_helper_is_missing_or_the_plan_is_refused() {
        let r = rig();
        let exec = Writes { started: true, calls: Mutex::new(Vec::new()) };
        std::fs::remove_file(&r.helper).unwrap();
        assert_eq!(run_helper(&job(&r, &exec)).unwrap_err().code, "update.helper_missing");
        std::fs::write(&r.helper, b"helper program").unwrap();
        // The file to install is outside the updates folder.
        let outside = r.dir.parent().unwrap().join("Kasboek-0.31.0-win-x64.msi");
        let mut j = job(&r, &exec);
        j.msi = &outside;
        assert_eq!(run_helper(&j).unwrap_err().code, "update.plan");
        // A development run (not Kasboek.exe) cannot be updated.
        let dev = r.dir.join("..").join("target-debug-electron.exe");
        std::fs::write(&dev, b"x").unwrap();
        let mut j = job(&r, &exec);
        j.exe = &dev;
        assert!(run_helper(&j).unwrap_err().message.contains("development run"));
        // A program file that is gone.
        let mut j = job(&r, &exec);
        let gone = r.dir.join("..").join("Missing").join("Kasboek.exe");
        j.exe = &gone;
        assert!(run_helper(&j).unwrap_err().message.contains("program file was not found"));
        assert!(exec.calls.lock().unwrap().is_empty());
        assert!(!r.dir.join("apply.json").exists() && !r.dir.join(HELPER_COPY).exists());
    }

    #[test]
    fn the_appimage_is_replaced_whole_and_started() {
        let root = tempfile::tempdir().unwrap();
        let (current, downloaded) = (root.path().join("Kasboek.AppImage"), root.path().join("new.AppImage"));
        std::fs::write(&current, b"old").unwrap();
        std::fs::write(&downloaded, b"new").unwrap();
        let exec = FakeExec::new(vec![ExecOutput { ok: true, ..Default::default() }]);
        replace_appimage(&exec, &downloaded, &current).unwrap();
        assert_eq!(std::fs::read(&current).unwrap(), b"new");
        assert!(!root.path().join(".Kasboek.AppImage.new").exists());
        assert_eq!(exec.calls()[0].file, current);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&current).unwrap().permissions()) & 0o777, 0o755);
        // The new version cannot start: said, not hidden.
        let e = replace_appimage(&FakeExec::new(Vec::new()), &downloaded, &current).unwrap_err();
        assert_eq!(e.code, "update.helper_failed");
        // The folder cannot be written to: the old file stays.
        let missing = root.path().join("gone").join("Kasboek.AppImage");
        assert_eq!(replace_appimage(&exec, &downloaded, &missing).unwrap_err().code, "update.not_writable");
    }

    fn state(dir: &Path) -> (UpdateState, Inner) {
        let st = UpdateState::new(dir.to_path_buf(), "0.30.0");
        let inner = Inner { status: initial_status("0.30.0", true), ..Inner::default() };
        (st, inner)
    }

    fn note(dir: &Path, version: &str, at: &str) {
        let updates = dir.join("updates");
        std::fs::create_dir_all(&updates).unwrap();
        std::fs::write(updates.join("pending.json"), json!({ "version": version, "at": at }).to_string()).unwrap();
        std::fs::write(updates.join("Kasboek-0.31.0-win-x64.msi"), b"msi").unwrap();
        std::fs::write(updates.join("old.msi.partial"), b"x").unwrap();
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
        assert!(g.failed_install.as_deref().is_some_and(|m| m.contains("was cancelled")));
        assert!(!updates.join("pending.json").exists() && updates.join("Kasboek-0.31.0-win-x64.msi").exists());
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
        let mut g = Inner { status: initial_status("0.31.0", true), ..Inner::default() };
        let st = UpdateState::new(root.path().to_path_buf(), "0.31.0");
        after_restart(&st, &mut g, now);
        assert!(!updates.exists());
        // An unreadable note is cleaned up too.
        std::fs::create_dir_all(&updates).unwrap();
        std::fs::write(updates.join("pending.json"), b"{broken").unwrap();
        after_restart(&st, &mut g, now);
        assert!(!updates.exists());
    }
}
