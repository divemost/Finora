//! The sync service: what this computer does to stay in step with the others. Port of src/main/sync/service.ts.
//!
//! Sync goes through a store the person chooses, a folder a cloud app keeps in step or a WebDAV server. Kasboek has no server; the
//! store only ever sees encrypted files:
//!
//! ```text
//! Kasboek sync/group.json                 which sync group this is (no secrets)
//! Kasboek sync/<device>/c-<seq>.kbsync     one computer's changes, in order
//! Kasboek sync/<device>/state.kbsync       that computer's name, last seen, progress
//! Kasboek sync/<device>/snapshot.kasboek   its latest full copy, to join from
//! ```
//!
//! Change and state files are AES-256-GCM encrypted with a random sync key that lives inside the encrypted database (so it reaches
//! a new computer only through a snapshot, which opens only with the password and 2FA code or the recovery key). The file header
//! is authenticated too, so a file can't be moved to another computer's place or renumbered. The sync key and the WebDAV password
//! live in the `secrets` table only; in memory they are `Zeroizing`, and no result, event or error text holds them.
//!
//! New change files are written to a local outbox first (synchronously, inside the database transaction, so nothing is lost when
//! Kasboek locks), and uploaded to the store after that.
//!
//! The database is the app's: it lives on one worker thread, so every step that needs it goes through [`Host::with_db`], and the
//! network and the files are used from the thread of the job. A lock cancels the job ([`Host::cancelled`]).
use crate::engine::{self, Change};
use crate::error::{SyncError, SyncResult};
use crate::jsjson;
use crate::store::{FolderStore, SyncStore, SYNC_DIR};
use crate::time::{iso, parse_ms};
use crate::webdav::{normalize_url, Transport, WebDavConfig, WebDavStore};
use kb_crypto::encoding::{hex_decode, hex_encode};
use kb_crypto::random_bytes;
use kb_crypto::syncfile::{open_sync_file, seal_sync_file};
use kb_db::queries::assistant::AssistantQueries;
use kb_db::queries::sync::SyncQueries;
use kb_db::{SqliteStore, Store};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use zeroize::Zeroizing;

const SNAPSHOT_EVERY_MS: i64 = 24 * 3_600_000;
const ACTIVE_DAYS: i64 = 90;
const HOUR_MS: i64 = 3_600_000;
/// What a file of the store may weigh before it is not read (the largest a real change file or state file comes to is a few MiB).
const MAX_SMALL_FILE: u64 = 64 * 1024 * 1024;
const MAX_GROUP_FILE: u64 = 64 * 1024;
/// A snapshot is a whole database: the limit of an import.
const MAX_SNAPSHOT: u64 = 1024 * 1024 * 1024;

/// What the service needs from the app. The app's implementation runs the database steps on its worker thread, shows the
/// folder picker, and so on; a test supplies its own.
pub trait Host {
    /// The data folder: `sync.json` (this computer's id and place), the outbox and downloaded snapshots live there.
    fn data_dir(&self) -> &Path;
    /// Runs `f` with the database. `auth.locked` (or `job.cancelled`) when the app is locked.
    fn with_db<R: Send + 'static>(&self, f: impl FnOnce(&SqliteStore) -> SyncResult<R> + Send + 'static) -> SyncResult<R>;
    fn now_ms(&self) -> SyncResult<i64>;
    /// The one HTTP client of the app, for a WebDAV store.
    fn transport(&self) -> &dyn Transport;
    /// The folder picker; `None` when the person cancelled.
    fn pick_folder(&self, title: &str) -> Option<PathBuf>;
    /// A `.kasboek` export of the live data without the assistant's memory and tips, which stay on this computer.
    fn export_snapshot(&self) -> SyncResult<Vec<u8>>;
    /// Reads the header of a snapshot for Import and hands back the `PickedTransfer` (with a token for the file).
    fn describe_join(&self, file: &Path) -> SyncResult<Value>;
    /// Set when the lock (or the person) cancelled the job.
    fn cancelled(&self) -> bool;
    /// `sync.updated`: the status changed.
    fn publish(&self, status: &Value);
    /// Changes from another computer were applied: the open pages must refresh.
    fn remote_changes(&self);
}

fn check<H: Host>(host: &H) -> SyncResult<()> {
    if host.cancelled() {
        Err(SyncError::new("job.cancelled", "The job was cancelled."))
    } else {
        Ok(())
    }
}

/// Where this computer syncs: a folder, or a WebDAV server (its password is in the encrypted database).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    Folder(String),
    WebDav { url: String, user: String },
}

impl Place {
    fn label(&self) -> &str {
        match self {
            Self::Folder(folder) => folder,
            Self::WebDav { url, .. } => url,
        }
    }

    fn kind(&self) -> &'static str {
        match self {
            Self::Folder(_) => "folder",
            Self::WebDav { .. } => "webdav",
        }
    }
}

/// What the person enters for a WebDAV server.
pub struct WebDavInput {
    pub url: String,
    pub user: String,
    pub password: Zeroizing<String>,
}

/* ---------- This computer ---------- */

/// `sync.json`: this computer's sync identity and folder (paths differ per computer, so not in the database).
struct Local {
    device_id: String,
    /// The folder, for a folder store (kept under this name for files written by 0.13 and earlier).
    folder: Option<String>,
    webdav: Option<(String, String)>,
}

fn is_device_id(id: &str) -> bool {
    (8..=40).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

fn new_device_id() -> String {
    hex_encode(random_bytes::<8>())
}

fn sync_file(dir: &Path) -> PathBuf {
    dir.join("sync.json")
}

fn outbox_dir(dir: &Path) -> PathBuf {
    dir.join("sync-outbox")
}

fn read_local(dir: &Path) -> Local {
    let parsed = fs::read_to_string(sync_file(dir)).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok());
    if let Some(l) = parsed {
        if let Some(id) = l["deviceId"].as_str().filter(|id| is_device_id(id)) {
            let webdav = match (l["webdav"]["url"].as_str(), l["webdav"]["user"].as_str()) {
                (Some(url), Some(user)) => Some((url.to_owned(), user.to_owned())),
                _ => None,
            };
            return Local { device_id: id.to_owned(), folder: l["folder"].as_str().map(str::to_owned), webdav };
        }
    }
    Local { device_id: new_device_id(), folder: None, webdav: None }
}

fn write_local(dir: &Path, l: &Local) -> SyncResult<()> {
    let webdav = l.webdav.as_ref().map_or(Value::Null, |(url, user)| json!({ "url": url, "user": user }));
    let text = jsjson::stringify(&json!({ "deviceId": l.device_id, "folder": l.folder, "webdav": webdav }), Some(2));
    let tmp = dir.join("sync.json.tmp");
    fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, sync_file(dir))).map_err(crate::store::io_failure)
}

fn place_of(l: &Local) -> Option<Place> {
    match (&l.webdav, &l.folder) {
        (Some((url, user)), _) => Some(Place::WebDav { url: url.clone(), user: user.clone() }),
        (None, Some(folder)) => Some(Place::Folder(folder.clone())),
        _ => None,
    }
}

fn set_place(dir: &Path, place: &Place, device_id: Option<&str>) -> SyncResult<()> {
    let l = read_local(dir);
    write_local(
        dir,
        &Local {
            device_id: device_id.map_or(l.device_id, str::to_owned),
            folder: if let Place::Folder(f) = place { Some(f.clone()) } else { None },
            webdav: if let Place::WebDav { url, user } = place { Some((url.clone(), user.clone())) } else { None },
        },
    )
}

/* ---------- Secrets ---------- */

fn get_secret(db: &SqliteStore, key: &str) -> SyncResult<Option<Zeroizing<String>>> {
    Ok(db.secret_get(key)?.map(Zeroizing::new))
}

fn set_secret(db: &SqliteStore, key: &str, value: Option<&str>) -> SyncResult<()> {
    match value {
        Some(v) => Ok(db.secret_set(key, v)?),
        None => Ok(db.secret_delete(key)?),
    }
}

fn sync_key(db: &SqliteStore) -> SyncResult<Zeroizing<[u8; 32]>> {
    let no_key = || SyncError::new("sync.no_key", "The sync key is missing from this data. Stop syncing and start again.");
    let hex = get_secret(db, "syncKey")?.filter(|h| !h.is_empty()).ok_or_else(no_key)?;
    let bytes = Zeroizing::new(hex_decode(hex.as_str()).map_err(|_| no_key())?);
    let key: [u8; 32] = bytes.as_slice().try_into().map_err(|_| no_key())?;
    Ok(Zeroizing::new(key))
}

/* ---------- Names, files of the store ---------- */

fn change_name(seq: i64) -> String {
    format!("c-{seq:010}.kbsync")
}

fn change_path(device: &str, seq: i64) -> String {
    format!("{device}/{}", change_name(seq))
}

fn seq_of(name: &str) -> Option<i64> {
    let digits = name.strip_prefix("c-")?.strip_suffix(".kbsync")?;
    (digits.len() == 10 && digits.bytes().all(|b| b.is_ascii_digit())).then(|| digits.parse().ok()).flatten()
}

fn seqs_of<'a>(names: impl Iterator<Item = &'a str>) -> Vec<i64> {
    let mut seqs: Vec<i64> = names.filter_map(seq_of).collect();
    seqs.sort_unstable();
    seqs
}

fn list_seqs(store: &dyn SyncStore, device: &str) -> SyncResult<Vec<i64>> {
    let entries = store.list(device)?;
    Ok(seqs_of(entries.iter().map(|e| e.name.as_str())))
}

fn list_devices(store: &dyn SyncStore) -> SyncResult<Vec<String>> {
    Ok(store.list("")?.into_iter().filter(|e| e.dir && is_device_id(&e.name)).map(|e| e.name).collect())
}

/// `group.json`'s group id, `None` when the place holds no sync data. A server that can't be reached or refuses the login is an
/// error: say so instead of "no sync data here".
fn read_group(store: &dyn SyncStore) -> SyncResult<Option<String>> {
    let raw = match store.read("group.json", MAX_GROUP_FILE) {
        Ok(Some(raw)) => raw,
        Ok(None) => return Ok(None),
        Err(e) if e.is_store_error() => return Err(e),
        Err(_) => return Ok(None),
    };
    let Ok(g) = serde_json::from_slice::<Value>(&raw) else { return Ok(None) };
    Ok((g["format"] == 1).then(|| g["groupId"].as_str().map(str::to_owned)).flatten())
}

/// One computer's state file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct DeviceState {
    device_id: String,
    label: String,
    last_seen: String,
    seq: i64,
    applied: Map<String, Value>,
    /// What the latest snapshot of this device includes; files it needs must be kept.
    snapshot_applied: Map<String, Value>,
    snapshot_at: Option<String>,
    /// This device's files up to here were removed after everyone had them.
    floor: i64,
}

fn header(kind: &str, group_id: &str, device: &str, seq: Option<i64>) -> Map<String, Value> {
    let mut h = Map::new();
    h.insert("kind".into(), kind.into());
    h.insert("groupId".into(), group_id.into());
    h.insert("device".into(), device.into());
    if let Some(seq) = seq {
        h.insert("seq".into(), seq.into());
    }
    h
}

fn read_state(store: &dyn SyncStore, key: &[u8; 32], group_id: &str, device: &str) -> SyncResult<Option<DeviceState>> {
    let raw = match store.read(&format!("{device}/state.kbsync"), MAX_SMALL_FILE) {
        Ok(Some(raw)) => raw,
        Ok(None) => return Ok(None),
        Err(e) if e.is_store_error() => return Err(e),
        Err(_) => return Ok(None),
    };
    let opened = open_sync_file::<Value>(key, &raw, &header("state", group_id, device, None));
    Ok(opened.ok().and_then(|mut v| {
        jsjson::normalize(&mut v);
        serde_json::from_value(v).ok()
    }))
}

/* ---------- Outbox: change files not yet in the store ---------- */

fn outbox_seqs(dir: &Path) -> Vec<i64> {
    let Ok(entries) = fs::read_dir(outbox_dir(dir)) else { return Vec::new() };
    let names: Vec<String> = entries.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    seqs_of(names.iter().map(String::as_str))
}

fn write_outbox(dir: &Path, seq: i64, data: &[u8]) -> SyncResult<()> {
    let folder = outbox_dir(dir);
    fs::create_dir_all(&folder).map_err(crate::store::io_failure)?;
    let file = folder.join(change_name(seq));
    let partial = folder.join(format!("{}.partial", change_name(seq)));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
        .open(&partial)
        .and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all()))
        .and_then(|()| fs::rename(&partial, &file))
        .map_err(crate::store::io_failure)
}

/// Uploads waiting change files in order; stops at the first failure (the rest goes next time).
fn flush_outbox<H: Host>(host: &H, store: &dyn SyncStore, me: &str) -> SyncResult<()> {
    let dir = host.data_dir();
    for seq in outbox_seqs(dir) {
        check(host)?;
        let file = outbox_dir(dir).join(change_name(seq));
        let data = fs::read(&file).map_err(crate::store::io_failure)?;
        store.write(&change_path(me, seq), &data)?;
        let _ = fs::remove_file(&file);
    }
    Ok(())
}

/// Writes this computer's pending changes as the next numbered file, into the outbox. Synchronous, so it can run right before
/// locking. The file is written inside the transaction: if writing fails, the changes stay pending.
fn push_changes(db: &SqliteStore, dir: &Path, key: &[u8; 32], group_id: &str, me: &str, now_ms: i64) -> SyncResult<usize> {
    db.transaction::<_, SyncError, _>(|db| {
        let changes = engine::flush(db, me, now_ms)?;
        if changes.is_empty() {
            return Ok(0);
        }
        let seq = engine::get_meta(db, "seq")?.and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0) + 1;
        let payload = Value::Array(changes.iter().map(Change::to_value).collect());
        write_outbox(dir, seq, &seal_sync_file(key, &header("changes", group_id, me, Some(seq)), &payload))?;
        engine::set_meta(db, "seq", Some(&seq.to_string()))?;
        Ok(changes.len())
    })
}

/// What this computer's sync settings come to when it syncs and the database is open (no store access).
struct Context {
    key: Zeroizing<[u8; 32]>,
    group_id: String,
    place: Place,
    device_id: String,
}

fn local_context(db: &SqliteStore, dir: &Path) -> SyncResult<Option<Context>> {
    let group_id = engine::get_meta(db, "groupId")?.filter(|g| !g.is_empty());
    let Some(group_id) = group_id.filter(|_| engine::is_enabled(db).unwrap_or(false)) else { return Ok(None) };
    let local = read_local(dir);
    let Some(place) = place_of(&local) else { return Ok(None) };
    Ok(Some(Context { key: sync_key(db)?, group_id, place, device_id: local.device_id }))
}

/// Right before the database closes (a lock, quitting): writes out what changed into the outbox; it goes up at the next sync. Only
/// under this computer's own id; a database from elsewhere gets its id at the next sync. Runs on the thread that owns the database.
pub fn push_before_lock(db: &SqliteStore, dir: &Path, now_ms: i64) -> SyncResult<()> {
    let Some(ctx) = local_context(db, dir)? else { return Ok(()) };
    let me = engine::get_meta(db, "deviceId")?;
    if let Some(me) = me.filter(|m| *m == ctx.device_id) {
        push_changes(db, dir, &ctx.key, &ctx.group_id, &me, now_ms)?;
    }
    Ok(())
}

/// After an import switched sync off in the new database: removes the place file and the outbox, as `stop` does. Each removal that
/// fails is skipped; the import has already succeeded.
pub fn remove_sync_leftovers(dir: &Path) {
    let _ = fs::remove_file(sync_file(dir));
    let _ = fs::remove_dir_all(outbox_dir(dir));
}

/// Downloaded snapshots left behind by an earlier run that stopped half-way.
fn remove_join_leftovers(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let middle = name.strip_prefix("join-").and_then(|n| n.strip_suffix(".kasboek"));
        if middle.is_some_and(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase() || b == b'-')) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// A random version 4 UUID, the way `randomUUID` writes it.
fn uuid() -> String {
    let mut b = random_bytes::<16>();
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h = hex_encode(b);
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/* ---------- The service ---------- */

#[derive(Clone)]
struct Device {
    id: String,
    label: String,
    last_seen: Option<String>,
    this_computer: bool,
}

/// From the last sync: the computers in the group (reading the store for every status would be slow over WebDAV).
struct Known {
    group_id: String,
    place: String,
    devices: Vec<Device>,
}

/// A join that waits for its snapshot to be imported: the place (and a WebDAV password) is kept here until then.
struct PendingJoin {
    place: Place,
    password: Option<Zeroizing<String>>,
    tmp: Option<PathBuf>,
}

#[derive(Default)]
struct State {
    busy: bool,
    last_sync_at: Option<String>,
    last_error: Option<String>,
    known: Option<Known>,
    joins: HashMap<String, PendingJoin>,
}

/// The sync of one data folder: its status between calls and the joins in progress.
#[derive(Default)]
pub struct SyncService {
    state: Mutex<State>,
}

/// The place the person chose, with its store; a WebDAV password they typed stays with it until it is saved.
struct Chosen<'a> {
    store: Box<dyn SyncStore + 'a>,
    place: Place,
    password: Option<Zeroizing<String>>,
}

fn sync_failure(err: &SyncError) -> String {
    if err.code.starts_with("db.") {
        format!("Sync failed: {}. Kasboek will try again.", err.message)
    } else {
        err.message.clone()
    }
}

impl SyncService {
    /// Starts the service of a data folder, and removes what an earlier run left behind.
    pub fn new(data_dir: &Path) -> Self {
        remove_join_leftovers(data_dir);
        Self::default()
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /* ----- Status ----- */

    /// `SyncStatus`; `None` while the app is locked.
    fn status_open<H: Host>(&self, host: &H) -> Option<Value> {
        let st = self.state();
        let (last_sync_at, error, busy) = (st.last_sync_at.clone(), st.last_error.clone(), st.busy);
        let known = st.known.as_ref().map(|k| (k.group_id.clone(), k.place.clone(), k.devices.clone()));
        drop(st);
        let base = |state: &str, folder: Value, kind: Value, devices: Vec<Device>, conflicts: Vec<Value>| {
            let devices: Vec<Value> = devices
                .into_iter()
                .map(|d| json!({ "id": d.id, "label": d.label, "lastSeen": d.last_seen, "thisComputer": d.this_computer }))
                .collect();
            json!({ "state": state, "folder": folder, "kind": kind, "devices": devices, "lastSyncAt": last_sync_at, "error": error,
                    "conflicts": conflicts, "busy": busy })
        };
        let dir = host.data_dir().to_owned();
        let (group_id, enabled, conflicts) = host
            .with_db(|db| {
                let conflicts: Vec<Value> =
                    engine::list_conflicts(db)?.into_iter().map(|c| json!({ "id": c.id, "at": c.at, "summary": c.summary })).collect();
                Ok((engine::get_meta(db, "groupId")?, engine::is_enabled(db)?, conflicts))
            })
            .ok()?;
        let Some(group_id) = group_id.filter(|g| enabled && !g.is_empty()) else {
            return Some(base("off", Value::Null, Value::Null, Vec::new(), Vec::new()));
        };
        let Some(place) = place_of(&read_local(&dir)) else {
            return Some(base("detached", Value::Null, Value::Null, Vec::new(), conflicts));
        };
        let devices = known.filter(|(g, p, _)| *g == group_id && p == place.label()).map(|(_, _, d)| d).unwrap_or_default();
        Some(base("on", json!(place.label()), json!(place.kind()), devices, conflicts))
    }

    /// `sync.status`.
    pub fn status<H: Host>(&self, host: &H) -> Value {
        self.status_open(host).unwrap_or_else(|| {
            let st = self.state();
            json!({ "state": "off", "folder": null, "kind": null, "devices": [], "lastSyncAt": st.last_sync_at, "error": st.last_error,
                    "conflicts": [], "busy": st.busy })
        })
    }

    fn publish<H: Host>(&self, host: &H) {
        if let Some(status) = self.status_open(host) {
            host.publish(&status);
        }
    }

    fn set_error(&self, message: Option<String>) {
        self.state().last_error = message;
    }

    /* ----- Stores ----- */

    /// The store for this computer's place; a WebDAV store needs its password from the unlocked database.
    fn store_for<'a, H: Host>(&self, host: &'a H, place: &Place) -> SyncResult<Box<dyn SyncStore + 'a>> {
        match place {
            Place::Folder(folder) => Ok(Box::new(FolderStore::new(Path::new(folder)))),
            Place::WebDav { url, user } => {
                let password = host.with_db(|db| get_secret(db, "webdavPassword"))?.ok_or_else(|| {
                    SyncError::new("webdav.no_password", "The WebDAV password is missing on this computer. Choose the server again.")
                })?;
                let config = WebDavConfig { url: url.clone(), user: user.clone(), password };
                Ok(Box::new(WebDavStore::new(&config, host.transport())?))
            }
        }
    }

    /// A folder from the dialog (or its parent, when the "Kasboek sync" folder itself was picked), or the WebDAV server entered.
    fn choose_place<'a, H: Host>(&self, host: &'a H, title: &str, webdav: Option<WebDavInput>) -> SyncResult<Option<Chosen<'a>>> {
        if let Some(input) = webdav {
            let url = normalize_url(&input.url)?;
            let user = input.user.trim_matches(is_js_space).to_owned();
            let config = WebDavConfig { url: url.clone(), user: user.clone(), password: input.password.clone() };
            let store = Box::new(WebDavStore::new(&config, host.transport())?);
            return Ok(Some(Chosen { store, place: Place::WebDav { url, user }, password: Some(input.password) }));
        }
        let Some(picked) = host.pick_folder(title) else { return Ok(None) };
        if picked.to_string_lossy().ends_with(SYNC_DIR) {
            if let Some(parent) = picked.parent() {
                let store = FolderStore::new(parent);
                if read_group(&store)?.is_some() {
                    return Ok(Some(Chosen {
                        store: Box::new(store),
                        place: Place::Folder(parent.to_string_lossy().into_owned()),
                        password: None,
                    }));
                }
            }
        }
        let store = Box::new(FolderStore::new(&picked));
        Ok(Some(Chosen { store, place: Place::Folder(picked.to_string_lossy().into_owned()), password: None }))
    }

    /* ----- Identity ----- */

    /// Makes sure this database speaks for this computer under an id nobody else uses. A database that came from elsewhere (joining,
    /// an import, a restored backup) gets a fresh id; what it already contains from its old id is remembered as applied.
    fn ensure_identity<H: Host>(&self, host: &H, store: &dyn SyncStore) -> SyncResult<String> {
        let dir = host.data_dir().to_owned();
        let local = read_local(&dir);
        let (db_device, db_seq) = host.with_db(|db| {
            let seq = engine::get_meta(db, "seq")?.and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
            Ok((engine::get_meta(db, "deviceId")?.filter(|d| !d.is_empty()), seq))
        })?;
        let foreign = db_device.as_deref() != Some(local.device_id.as_str());
        let behind = match (&db_device, foreign) {
            (Some(device), false) => {
                let newest = list_seqs(store, device)?.last().copied().unwrap_or(0);
                newest > db_seq.max(outbox_seqs(&dir).last().copied().unwrap_or(0))
            }
            _ => false,
        };
        if let (Some(device), false) = (&db_device, foreign || behind) {
            return Ok(device.clone());
        }
        let id = new_device_id();
        {
            let (id, old) = (id.clone(), db_device.clone());
            host.with_db(move |db| {
                db.transaction::<_, SyncError, _>(|db| {
                    if let Some(old) = &old {
                        engine::set_cursor(db, old, db_seq)?;
                    }
                    engine::set_meta(db, "deviceId", Some(&id))?;
                    engine::set_meta(db, "seq", Some("0"))?;
                    engine::set_meta(db, "snapshotAt", None)?;
                    engine::set_meta(db, "snapshotApplied", None)
                })
            })?;
        }
        // Change files of the old id that never left this computer: that id's numbering stops here.
        let _ = fs::remove_dir_all(outbox_dir(&dir));
        write_local(&dir, &Local { device_id: id.clone(), ..local })?;
        Ok(id)
    }

    /* ----- Starting, joining, stopping ----- */

    /// `sync.start`: starts syncing this computer's data through a place the person chooses.
    pub fn start<H: Host>(&self, host: &H, webdav: Option<WebDavInput>) -> SyncResult<Value> {
        let already = host.with_db(|db| Ok(engine::is_enabled(db)? && engine::get_meta(db, "groupId")?.is_some_and(|g| !g.is_empty())))?;
        if already {
            return Err(SyncError::new("sync.already", "This computer already syncs."));
        }
        let Some(chosen) = self.choose_place(host, "Choose a folder to sync through", webdav)? else { return Ok(self.status(host)) };
        let Chosen { store, place, password } = chosen;
        if read_group(&*store)?.is_some() {
            return Err(SyncError::new("sync.exists", "This place already holds Kasboek sync data. Use “Join” to sync with it."));
        }
        let group_id = hex_encode(random_bytes::<16>());
        let device_id = new_device_id();
        check(host)?;
        let now = host.now_ms()?;
        store.mkdir(&device_id)?;
        let group = jsjson::stringify(&json!({ "format": 1, "groupId": group_id, "createdAt": iso(now) }), Some(2));
        store.write("group.json", group.as_bytes())?;
        {
            let (group_id, device_id) = (group_id.clone(), device_id.clone());
            host.with_db(move |db| {
                db.transaction::<_, SyncError, _>(|db| {
                    let key = Zeroizing::new(hex_encode(random_bytes::<32>()));
                    set_secret(db, "syncKey", Some(key.as_str()))?;
                    set_secret(db, "webdavPassword", password.as_ref().map(|p| p.as_str()))?;
                    engine::set_meta(db, "groupId", Some(&group_id))?;
                    engine::set_meta(db, "deviceId", Some(&device_id))?;
                    engine::set_meta(db, "seq", Some("0"))?;
                    engine::set_meta(db, "cursors", Some("{}"))?;
                    engine::enable(db, &device_id, now)
                })
            })?;
        }
        let dir = host.data_dir();
        let _ = fs::remove_dir_all(outbox_dir(dir));
        set_place(dir, &place, Some(&device_id))?;
        drop(store);
        self.run_sync(host, true);
        Ok(self.status(host))
    }

    /// `sync.pickJoin`: chooses an existing sync place to join and returns its newest snapshot to open with Import.
    pub fn pick_join<H: Host>(&self, host: &H, webdav: Option<WebDavInput>) -> SyncResult<Value> {
        // Choosing again replaces an earlier, unfinished join.
        let tokens: Vec<String> = self.state().joins.keys().cloned().collect();
        for token in tokens {
            self.cancel_join(&token);
        }
        let Some(Chosen { store, place, password }) = self.choose_place(host, "Choose the sync folder to join", webdav)? else {
            return Err(SyncError::new("sync.cancelled", "No folder chosen."));
        };
        if read_group(&*store)?.is_none() {
            return Err(SyncError::new(
                "sync.not_group",
                match place {
                    Place::Folder(_) => "This folder holds no Kasboek sync data. Choose the folder you sync through on the other computer.",
                    Place::WebDav { .. } => {
                        "This WebDAV folder holds no Kasboek sync data. Enter the address the other computer syncs through."
                    }
                },
            ));
        }
        // The newest snapshot of any computer in the group.
        let mut best: Option<(String, f64)> = None;
        for device in list_devices(&*store)? {
            check(host)?;
            if let Some(snap) = store.list(&device)?.into_iter().find(|e| e.name == "snapshot.kasboek") {
                if best.as_ref().is_none_or(|(_, time)| snap.mtime > *time) {
                    best = Some((device, snap.mtime));
                }
            }
        }
        let no_snapshot =
            || SyncError::new("sync.no_snapshot", "No computer has finished its first sync here yet. Wait for it to sync, then try again.");
        let (device, _) = best.ok_or_else(no_snapshot)?;
        // Import reads a file: a folder's snapshot directly, a downloaded one from a temporary copy.
        let (file, tmp) = match &place {
            Place::Folder(folder) => (Path::new(folder).join(SYNC_DIR).join(&device).join("snapshot.kasboek"), None),
            Place::WebDav { .. } => {
                let data = store.read(&format!("{device}/snapshot.kasboek"), MAX_SNAPSHOT)?.ok_or_else(no_snapshot)?;
                let file = host.data_dir().join(format!("join-{}.kasboek", uuid()));
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
                let written = options.open(&file).and_then(|mut f| f.write_all(&data).and_then(|()| f.sync_all()));
                if let Err(e) = written {
                    let _ = fs::remove_file(&file);
                    return Err(crate::store::io_failure(e));
                }
                (file.clone(), Some(file))
            }
        };
        match host.describe_join(&file) {
            Ok(info) => {
                if let Some(token) = info["token"].as_str() {
                    self.state().joins.insert(token.to_owned(), PendingJoin { place, password, tmp });
                }
                Ok(info)
            }
            Err(e) => {
                if let Some(tmp) = tmp {
                    let _ = fs::remove_file(tmp);
                }
                Err(e)
            }
        }
    }

    /// Whether this picked file is a sync folder's snapshot being joined (it keeps its sync key on import).
    pub fn is_pending_join(&self, token: &str) -> bool {
        self.state().joins.contains_key(token)
    }

    /// `sync.cancelJoin`: forgets a join that was not completed and removes its downloaded copy of the snapshot.
    pub fn cancel_join(&self, token: &str) {
        let pending = self.state().joins.remove(token);
        if let Some(tmp) = pending.and_then(|p| p.tmp) {
            let _ = fs::remove_file(tmp);
        }
    }

    /// After an import: when it was a join, start syncing from that place on this computer.
    pub fn after_import<H: Host>(&self, host: &H, token: &str) -> SyncResult<()> {
        let Some(pending) = self.state().joins.remove(token) else { return Ok(()) };
        if let Some(tmp) = &pending.tmp {
            let _ = fs::remove_file(tmp);
        }
        let password = pending.password;
        host.with_db(move |db| set_secret(db, "webdavPassword", password.as_ref().map(|p| p.as_str())))?;
        self.attach_place(host, &pending.place)?;
        self.run_sync(host, true);
        Ok(())
    }

    /// Remembers a failed join where the person sees it: the import itself has already worked.
    pub fn join_failed<H: Host>(&self, host: &H, err: &SyncError) {
        self.set_error(Some(sync_failure(err)));
        self.publish(host);
    }

    fn attach_place<H: Host>(&self, host: &H, place: &Place) -> SyncResult<()> {
        let group_id = host
            .with_db(|db| {
                Ok(engine::get_meta(db, "groupId")?.filter(|g| !g.is_empty()).filter(|_| engine::is_enabled(db).unwrap_or(false)))
            })?
            .ok_or_else(|| SyncError::new("sync.off", "This data doesn’t sync."))?;
        let store = self.store_for(host, place)?;
        if read_group(&*store)?.as_deref() != Some(group_id.as_str()) {
            return Err(SyncError::new(
                "sync.other_group",
                "This place belongs to a different Kasboek sync. Choose the one this data syncs through.",
            ));
        }
        set_place(host.data_dir(), place, None)?;
        self.ensure_identity(host, &*store)?;
        self.set_error(None);
        Ok(())
    }

    /// `sync.attach`: for data that syncs, chooses where the sync place is on this computer.
    pub fn attach<H: Host>(&self, host: &H, webdav: Option<WebDavInput>) -> SyncResult<Value> {
        let Some(chosen) = self.choose_place(host, "Choose the sync folder on this computer", webdav)? else {
            return Ok(self.status(host));
        };
        let Chosen { place, password, store } = chosen;
        drop(store);
        if let Some(password) = password {
            host.with_db(move |db| set_secret(db, "webdavPassword", Some(password.as_str())))?;
        }
        self.attach_place(host, &place)?;
        self.run_sync(host, true);
        Ok(self.status(host))
    }

    /// `sync.stop`: stops syncing on this computer. The store and the other computers are left as they are.
    pub fn stop<H: Host>(&self, host: &H) -> SyncResult<Value> {
        host.with_db(|db| {
            db.transaction::<_, SyncError, _>(|db| {
                engine::disable(db)?;
                for key in ["groupId", "deviceId", "seq", "cursors", "snapshotAt", "snapshotApplied", "clock"] {
                    engine::set_meta(db, key, None)?;
                }
                db.sync_forget_rows()?;
                set_secret(db, "syncKey", None)?;
                set_secret(db, "webdavPassword", None)
            })
        })?;
        let dir = host.data_dir();
        let _ = fs::remove_file(sync_file(dir));
        let _ = fs::remove_dir_all(outbox_dir(dir));
        {
            let mut st = self.state();
            st.known = None;
            st.last_error = None;
        }
        self.publish(host);
        Ok(self.status(host))
    }

    /// After an import switched sync off in the new database: forgets what the service knew.
    pub fn forget_leftovers(&self, dir: &Path) {
        remove_sync_leftovers(dir);
        let mut st = self.state();
        st.known = None;
        st.last_error = None;
    }

    /// `sync.dismissConflicts`.
    pub fn dismiss_conflicts<H: Host>(&self, host: &H) -> SyncResult<Value> {
        host.with_db(engine::dismiss_conflicts)?;
        self.publish(host);
        Ok(self.status(host))
    }

    /* ----- The sync cycle ----- */

    /// `sync.now` and the timers: one round of sending and receiving. A problem is kept as the status's `error`, not returned.
    /// Does nothing when a sync is running already or when this data doesn't sync.
    pub fn run_sync<H: Host>(&self, host: &H, force_snapshot: bool) {
        if self.state().busy {
            return;
        }
        let dir = host.data_dir().to_owned();
        let ctx = match host.with_db(move |db| local_context(db, &dir)) {
            Ok(Some(ctx)) => ctx,
            // Locked, or this data doesn't sync.
            Ok(None) => return,
            Err(e) if e.code == "auth.locked" || e.is_cancelled() => return,
            Err(e) => {
                // E.g. the sync key is missing: show it as the sync problem.
                self.set_error(Some(sync_failure(&e)));
                self.publish(host);
                return;
            }
        };
        {
            let mut st = self.state();
            if st.busy {
                return;
            }
            st.busy = true;
        }
        self.publish(host);
        let mut received = 0;
        let outcome = self.cycle(host, &ctx, force_snapshot, &mut received);
        match outcome {
            Ok(()) => {}
            Err(e) if e.is_cancelled() => {}
            Err(e) => self.set_error(Some(sync_failure(&e))),
        }
        self.state().busy = false;
        self.publish(host);
        if received > 0 {
            host.remote_changes();
        }
    }

    fn cycle<H: Host>(&self, host: &H, ctx: &Context, force_snapshot: bool, received: &mut usize) -> SyncResult<()> {
        let dir = host.data_dir().to_owned();
        let (key, group_id) = (&ctx.key, ctx.group_id.as_str());
        let place = &ctx.place;
        let mut problems: Vec<String> = Vec::new();
        let store = self.store_for(host, place)?;
        if read_group(&*store)?.as_deref() != Some(group_id) {
            return Err(SyncError::new(
                "sync.other_group",
                match place {
                    Place::Folder(_) => "The sync folder can’t be found, or holds a different Kasboek sync. Choose the folder again.",
                    Place::WebDav { .. } => "The WebDAV folder holds no sync data for this Kasboek, or a different one.",
                },
            ));
        }
        let me = self.ensure_identity(host, &*store)?;
        let pushed = {
            let (dir, key, group_id, me) = (dir.clone(), key.clone(), group_id.to_owned(), me.clone());
            let now = host.now_ms()?;
            host.with_db(move |db| push_changes(db, &dir, &key, &group_id, &me, now))?
        };
        store.mkdir(&me)?;
        flush_outbox(host, &*store, &me)?;

        // Other computers' files, strictly in order per computer.
        let mut states: Vec<(String, DeviceState)> = Vec::new();
        for device in list_devices(&*store)? {
            check(host)?;
            if device == me {
                continue;
            }
            let st = read_state(&*store, key, group_id, &device)?;
            if let Some(st) = &st {
                states.push((device.clone(), st.clone()));
            }
            let from = {
                let device = device.clone();
                host.with_db(move |db| engine::cursor_of(db, &device))?
            };
            let seqs: Vec<i64> = list_seqs(&*store, &device)?.into_iter().filter(|s| *s > from).collect();
            let mut next = from + 1;
            for seq in seqs {
                check(host)?;
                if seq != next {
                    // A missing file: still on its way, or removed long ago because this computer was away.
                    if let Some(st) = st.as_ref().filter(|s| s.floor >= next) {
                        problems.push(format!(
                            "This computer was away too long to catch up with {}. Stop syncing here and join again.",
                            st.label
                        ));
                    }
                    break;
                }
                let changes = match read_changes(&*store, key, group_id, &device, seq) {
                    Ok(Some(changes)) => changes,
                    Ok(None) => break,
                    Err(e) if e.is_store_error() => return Err(e),
                    // Probably still being downloaded by the cloud app; try again next time.
                    Err(_) => break,
                };
                let applied = {
                    let (me, device) = (me.clone(), device.clone());
                    host.with_db(move |db| {
                        db.transaction::<_, SyncError, _>(|db| {
                            let r = engine::apply(db, &me, &device, changes)?;
                            engine::set_cursor(db, &device, seq)?;
                            Ok(r.applied)
                        })
                    })?
                };
                *received += applied;
                next = seq + 1;
            }
        }

        // A fresh snapshot now and then, for computers that join later.
        let (seq, snapshot_at, cursors) = host.with_db(|db| {
            let seq = engine::get_meta(db, "seq")?.and_then(|s| s.trim().parse::<i64>().ok()).unwrap_or(0);
            Ok((seq, engine::get_meta(db, "snapshotAt")?, engine::cursors(db)?))
        })?;
        let now = host.now_ms()?;
        let due =
            snapshot_at.as_deref().filter(|s| !s.is_empty()).is_none_or(|s| parse_ms(s).is_some_and(|at| now - at > SNAPSHOT_EVERY_MS));
        let mut snapshotted = false;
        if force_snapshot || due {
            check(host)?;
            // The assistant’s memory, the hidden tips and the tips the assistant wrote stay on this computer: a computer that joins
            // starts without them.
            let bytes = host.export_snapshot()?;
            store.write(&format!("{me}/snapshot.kasboek"), &bytes)?;
            drop(bytes);
            let mut applied = cursors.clone();
            applied.insert(me.clone(), Value::from(seq));
            let now = host.now_ms()?;
            host.with_db(move |db| {
                engine::set_meta(db, "snapshotAt", Some(&iso(now)))?;
                engine::set_meta(db, "snapshotApplied", Some(&jsjson::stringify(&Value::Object(applied), None)))
            })?;
            snapshotted = true;
        }
        let (snapshot_at, snapshot_applied) = host.with_db(|db| {
            let applied = engine::get_meta(db, "snapshotApplied")?.and_then(|t| jsjson::parse(&t).ok());
            Ok((engine::get_meta(db, "snapshotAt")?, if let Some(Value::Object(m)) = applied { m } else { Map::new() }))
        })?;

        // Remove own change files every active computer and every snapshot already has.
        let prev_state = read_state(&*store, key, group_id, &me)?;
        let mut floor = prev_state.as_ref().map_or(0, |p| p.floor);
        let cutoff = now - ACTIVE_DAYS * 86_400_000;
        let number = |m: &Map<String, Value>, k: &str| m.get(k).and_then(Value::as_i64).unwrap_or(0);
        let mut safe = seq.min(number(&snapshot_applied, &me));
        for (_, s) in states.iter().filter(|(_, s)| parse_ms(&s.last_seen).is_some_and(|at| at > cutoff)) {
            safe = safe.min(number(&s.applied, &me).min(number(&s.snapshot_applied, &me)));
        }
        for s in list_seqs(&*store, &me)? {
            if s > safe {
                break;
            }
            check(host)?;
            store.remove(&change_path(&me, s))?;
            floor = floor.max(s);
        }

        let label = match gethostname::gethostname().to_string_lossy().into_owned() {
            name if name.is_empty() => "Computer".to_owned(),
            name => name,
        };
        let mut others: Vec<Device> = states
            .iter()
            .map(|(id, s)| Device { id: id.clone(), label: s.label.clone(), last_seen: Some(s.last_seen.clone()), this_computer: false })
            .collect();
        // `(b.lastSeen ?? '').localeCompare(a.lastSeen ?? '')`: newest first.
        others.sort_by(|a, b| b.last_seen.cmp(&a.last_seen));
        let mut devices = vec![Device { id: me.clone(), label: label.clone(), last_seen: Some(iso(now)), this_computer: true }];
        devices.extend(others);
        self.state().known = Some(Known { group_id: group_id.to_owned(), place: place.label().to_owned(), devices });

        // The state file only changes when there is news, or hourly to show this computer is still around.
        let current_cursors = host.with_db(engine::cursors)?;
        let stale = prev_state.as_ref().is_none_or(|p| parse_ms(&p.last_seen).is_some_and(|at| now - at > HOUR_MS));
        let unchanged = prev_state.as_ref().is_some_and(|p| p.floor == floor && p.applied == current_cursors);
        if pushed == 0 && *received == 0 && !snapshotted && !stale && unchanged {
            let mut st = self.state();
            st.last_sync_at = Some(iso(now));
            st.last_error = problems.into_iter().next();
            return Ok(());
        }
        let state = DeviceState {
            device_id: me.clone(),
            label,
            last_seen: iso(now),
            seq,
            applied: current_cursors,
            snapshot_applied,
            snapshot_at,
            floor,
        };
        let payload = serde_json::to_value(&state).map_err(crate::store::io_failure)?;
        store.write(&format!("{me}/state.kbsync"), &seal_sync_file(key, &header("state", group_id, &me, None), &payload))?;
        let mut st = self.state();
        st.last_sync_at = Some(state.last_seen);
        st.last_error = problems.into_iter().next();
        Ok(())
    }
}

/// One change file of another computer, opened. `None` when it isn't there (yet).
fn read_changes(store: &dyn SyncStore, key: &[u8; 32], group_id: &str, device: &str, seq: i64) -> SyncResult<Option<Vec<Change>>> {
    let Some(raw) = store.read(&change_path(device, seq), MAX_SMALL_FILE)? else { return Ok(None) };
    let mut expect = header("changes", group_id, device, Some(seq));
    expect.insert("seq".into(), Value::from(seq));
    let opened: Value = open_sync_file(key, &raw, &expect).map_err(|e| SyncError::new("sync.bad_file", e.to_string()))?;
    let Value::Array(items) = opened else { return Err(SyncError::new("sync.bad_file", "not a list of changes")) };
    items.into_iter().map(Change::from_value).collect::<SyncResult<Vec<_>>>().map(Some)
}

/// JavaScript's `trim` whitespace.
fn is_js_space(c: char) -> bool {
    kb_crypto::encoding::is_js_space(c)
}
