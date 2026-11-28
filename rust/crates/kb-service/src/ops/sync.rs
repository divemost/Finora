//! Service operations: sync.* (src/main/sync/service.ts through `kb-sync`; the contract is in src/shared/contract.ts). They run on
//! job threads: the database steps go to the worker through `JobCtx::with_core`, the folder and the WebDAV server are used from the
//! thread of the job, and a lock cancels the job. The WebDAV password and the sync key stay in the `secrets` table of the encrypted
//! database; here the password is only ever in a `Zeroizing` string on its way there, and nothing of it is in a result, an event or
//! an error. The assistant can never reach these operations (`op.denied`: they are service operations).
use super::transfer::{describe, encode_current_leaving_out, refuse_when_locked};
use crate::http::{HttpError, HttpRequest};
use crate::jobs::{JobCtx, ServiceTable};
use crate::{AppError, AppEvent};
use kb_core::jsstr::js_trim;
use kb_crypto::transfer::TransferKind;
use kb_db::SqliteStore;
use kb_sync::webdav::{DavRequest, DavResponse, Transport, TransportError};
use kb_sync::{Host, SyncError, SyncResult, SyncService, WebDavInput};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use zeroize::{Zeroize, Zeroizing};

pub(super) fn register(table: &mut ServiceTable) {
    table
        .add("sync.status", status)
        .add("sync.start", start)
        .add("sync.pickJoin", pick_join)
        .add("sync.cancelJoin", cancel_join)
        .add("sync.attach", attach)
        .add("sync.now", now)
        .add("sync.stop", stop)
        .add("sync.dismissConflicts", dismiss_conflicts);
}

/// The tables whose rows stay on their own computer: a computer that joins starts without the assistant's memory, the hidden tips
/// and the tips the assistant wrote.
const LEAVE_OUT: [&str; 3] = ["memories", "insight_feedback", "insights"];

/// The sync service of each data folder (a service of its own per folder, like the picked files of `transfer.rs`).
static SERVICES: LazyLock<Mutex<HashMap<PathBuf, Arc<SyncService>>>> = LazyLock::new(Mutex::default);

pub(crate) fn service_for(data_dir: &Path) -> Arc<SyncService> {
    let mut all = SERVICES.lock().unwrap_or_else(|e| e.into_inner());
    all.entry(data_dir.to_owned()).or_insert_with(|| Arc::new(SyncService::new(data_dir))).clone()
}

fn app_error(e: SyncError) -> AppError {
    AppError::new(&e.code, e.message)
}

fn sync_error(e: AppError) -> SyncError {
    SyncError::new(&e.code, e.message)
}

/// The HTTP client of the app as the WebDAV store sees it: every request and redirect is limited to the host the person entered
/// (a redirect elsewhere is refused), and the client drops the `Authorization` header of a redirect to another origin.
struct HttpTransport<'a>(&'a dyn crate::http::Http);

impl Transport for HttpTransport<'_> {
    fn send(&self, req: DavRequest) -> Result<DavResponse, TransportError> {
        let mut request = HttpRequest::new(&req.method, &req.url).only_hosts(&[req.host.as_str()]);
        request.headers = req.headers;
        request.body = req.body;
        request.max_body = req.max_body;
        match self.0.send(request) {
            Ok(answer) => Ok(DavResponse { status: answer.status, body: answer.body }),
            Err(HttpError::TooLarge) => Err(TransportError::TooLarge),
            Err(HttpError::Cancelled) => Err(TransportError::Cancelled),
            Err(HttpError::Timeout) => Err(TransportError::Network("the request timed out".into())),
            Err(HttpError::Network(why) | HttpError::Unexpected(why)) => Err(TransportError::Network(why)),
        }
    }
}

/// What the sync service needs, from the context of one job.
pub(crate) struct CtxHost<'a> {
    ctx: &'a JobCtx,
    data_dir: PathBuf,
    transport: HttpTransport<'a>,
}

impl<'a> CtxHost<'a> {
    pub(crate) fn new(ctx: &'a JobCtx) -> Result<Self, AppError> {
        let data_dir = ctx.with_core(|w| w.session().paths().data_dir.clone())?;
        Ok(Self { ctx, data_dir, transport: HttpTransport(ctx.http()) })
    }
}

impl Host for CtxHost<'_> {
    fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    fn with_db<R: Send + 'static>(&self, f: impl FnOnce(&SqliteStore) -> SyncResult<R> + Send + 'static) -> SyncResult<R> {
        self.ctx.with_core(move |w| f(w.core().db().map_err(sync_error)?)).map_err(sync_error)?
    }

    fn now_ms(&self) -> SyncResult<i64> {
        self.ctx.with_core(|w| w.now_ms()).map_err(sync_error)
    }

    fn transport(&self) -> &dyn Transport {
        &self.transport
    }

    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        self.ctx.desktop().pick_folder(title)
    }

    fn export_snapshot(&self) -> SyncResult<Vec<u8>> {
        let encoded = self.ctx.with_core(|w| encode_current_leaving_out(w, TransferKind::Export, &LEAVE_OUT)).map_err(sync_error)?;
        Ok(encoded.map_err(sync_error)?.bytes)
    }

    fn describe_join(&self, file: &Path) -> SyncResult<Value> {
        describe(self.ctx, file).map_err(sync_error)
    }

    fn cancelled(&self) -> bool {
        self.ctx.cancel().is_cancelled()
    }

    fn publish(&self, status: &Value) {
        self.ctx.emit(AppEvent::Other(json!({ "type": "sync.updated", "status": status })));
    }

    fn remote_changes(&self) {
        self.ctx.emit(AppEvent::DataChanged { actor: "system".into() });
    }
}

/// After an import of a snapshot that was being joined: from now on this computer syncs with that place too.
pub(crate) fn after_import(ctx: &JobCtx, service: &SyncService, token: &str) {
    let Ok(host) = CtxHost::new(ctx) else { return };
    if let Err(e) = service.after_import(&host, token) {
        service.join_failed(&host, &e);
    }
}

/// Runs one round of sync as a job (the timers of the scheduler). A problem is kept in the status, not returned.
pub(crate) fn run_round(ctx: &JobCtx) {
    if let Ok(host) = CtxHost::new(ctx) {
        service_for(host.data_dir()).run_sync(&host, false);
    }
}

/* ---------- Input ---------- */

/// Strings are wiped when the input is dropped, the ones that were not moved out of it included.
struct Wipe(Value);

impl Drop for Wipe {
    fn drop(&mut self) {
        fn wipe(v: &mut Value) {
            match v {
                Value::String(s) => s.zeroize(),
                Value::Array(items) => items.iter_mut().for_each(wipe),
                Value::Object(map) => map.values_mut().for_each(wipe),
                _ => {}
            }
        }
        wipe(&mut self.0);
    }
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `z.object({}).strict()`.
fn no_input(input: Value) -> Result<(), AppError> {
    match Wipe(input).0 {
        Value::Null => Ok(()),
        Value::Object(ref map) if map.is_empty() => Ok(()),
        Value::Object(_) => Err(AppError::invalid_input("Unrecognized key")),
        _ => Err(AppError::invalid_input("Invalid input: expected object")),
    }
}

/// `syncPlace` of the contract: nothing (a folder, chosen in a dialog) or `{webdav: {url, user, password}}`, strict.
fn place_input(input: Value) -> Result<Option<WebDavInput>, AppError> {
    let mut input = Wipe(input);
    let map = match &mut input.0 {
        Value::Null => return Ok(None),
        Value::Object(map) => map,
        _ => return Err(AppError::invalid_input("Invalid input: expected object")),
    };
    if let Some(key) = map.keys().find(|k| k.as_str() != "webdav") {
        return Err(AppError::invalid_input(format!("Unrecognized key: {key}")));
    }
    let Some(webdav) = map.get_mut("webdav") else { return Ok(None) };
    let Value::Object(fields) = webdav else { return Err(AppError::invalid_input("Invalid webdav.")) };
    if let Some(key) = fields.keys().find(|k| !["url", "user", "password"].contains(&k.as_str())) {
        return Err(AppError::invalid_input(format!("Unrecognized key: {key}")));
    }
    let mut text = |key: &str, max: usize| -> Result<Zeroizing<String>, AppError> {
        match fields.get_mut(key) {
            Some(Value::String(s)) => {
                let s = Zeroizing::new(std::mem::take(s));
                let shown = if key == "url" { js_trim(&s).to_owned() } else { s.to_string() };
                if utf16_len(&shown) > max || (key == "url" && shown.is_empty()) {
                    return Err(AppError::invalid_input(format!("Invalid {key}.")));
                }
                Ok(if key == "url" { Zeroizing::new(shown) } else { s })
            }
            _ => Err(AppError::invalid_input(format!("Invalid {key}."))),
        }
    };
    let (url, user, password) = (text("url", 500)?, text("user", 200)?, text("password", 500)?);
    Ok(Some(WebDavInput { url: url.to_string(), user: user.to_string(), password }))
}

/* ---------- Operations ---------- */

fn status(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    no_input(input)?;
    let host = CtxHost::new(ctx)?;
    Ok(service_for(host.data_dir()).status(&host))
}

fn start(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let webdav = place_input(input)?;
    let host = CtxHost::new(ctx)?;
    service_for(host.data_dir()).start(&host, webdav).map_err(app_error)
}

fn pick_join(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let webdav = place_input(input)?;
    // The same rule as transfer.pick: not on the lock screen. At first setup (no account yet) and once logged in it works.
    refuse_when_locked(ctx)?;
    let host = CtxHost::new(ctx)?;
    service_for(host.data_dir()).pick_join(&host, webdav).map_err(app_error)
}

fn cancel_join(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let token = {
        let input = Wipe(input);
        let Value::Object(map) = &input.0 else { return Err(AppError::invalid_input("Invalid input: expected object")) };
        if let Some(key) = map.keys().find(|k| k.as_str() != "token") {
            return Err(AppError::invalid_input(format!("Unrecognized key: {key}")));
        }
        match map.get("token") {
            Some(Value::String(t)) if !t.is_empty() && utf16_len(t) <= 100 => t.clone(),
            _ => return Err(AppError::invalid_input("Invalid token.")),
        }
    };
    let host = CtxHost::new(ctx)?;
    service_for(host.data_dir()).cancel_join(&token);
    Ok(json!({ "ok": true }))
}

fn attach(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let webdav = place_input(input)?;
    let host = CtxHost::new(ctx)?;
    service_for(host.data_dir()).attach(&host, webdav).map_err(app_error)
}

fn now(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    no_input(input)?;
    let host = CtxHost::new(ctx)?;
    let service = service_for(host.data_dir());
    service.run_sync(&host, false);
    Ok(service.status(&host))
}

fn stop(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    no_input(input)?;
    let host = CtxHost::new(ctx)?;
    service_for(host.data_dir()).stop(&host).map_err(app_error)
}

fn dismiss_conflicts(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    no_input(input)?;
    let host = CtxHost::new(ctx)?;
    service_for(host.data_dir()).dismiss_conflicts(&host).map_err(app_error)
}
