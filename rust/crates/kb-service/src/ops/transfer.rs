//! Service operations: transfer.export, transfer.pick and transfer.import (src/main/transfer/service.ts), and the file code
//! the backups share: writing an export, reading one for Import.
//!
//! An export holds the key material of the whole database (the master key and the vault, sealed with a key derived from the
//! master key) and the password and recovery slots, so every secret here is a `Zeroizing` value, the file is written readable
//! by its owner only, and no error or audit entry carries a secret. The page never sends a path: it gets a token for a file the
//! person picked (or for a backup of the backup folder) and sends that back.
use crate::jobs::{Cancel, JobCtx, ServiceTable};
use crate::AppError;
use kb_core::backup_tiers::{stamp, LocalZone};
use kb_core::settings;
use kb_crypto::aead::Sealed;
use kb_crypto::encoding::base64_encode;
use kb_crypto::slot::{exceeds_import_cost, make_slot_with, Argon2Cost, SlotKind};
use kb_crypto::transfer::{
    encode_transfer, open_transfer, read_transfer_header, AuthMode as FileMode, Credential, TransferContents, TransferError,
    TransferHeader, TransferInput, TransferKind, TRANSFER_EXTENSION,
};
use kb_db::{DbKey, OpenOptions, Queries, SqliteStore, Store, SCHEMA_VERSION};
use kb_session::account::{AccountData, Attempts, AuthMode, Slots};
use kb_session::password::check_password;
use kb_session::time::iso;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};
use zeroize::{Zeroize, Zeroizing};

const FILTER: [(&str, &[&str]); 1] = [("Finora export", &[TRANSFER_EXTENSION])];
const WEAK_PASSWORD: &str = "This password doesn’t meet the requirements: at least 12 characters, three kinds of characters, and not a common or predictable password.";

pub(super) fn register(table: &mut ServiceTable) {
    table.add("transfer.export", export).add("transfer.pick", pick).add("transfer.import", import);
}

/// An export is a database and its keys: nothing bigger than this is read (a real one is megabytes).
const MAX_IMPORT_FILE: u64 = 1024 * 1024 * 1024;
/// The readable part of a file: the magic and the length (12 bytes), the longest header, and the tag after it.
const HEAD_LEN: u64 = 12 + 64 * 1024 + 16;
/// How long a picked file may wait for its import, and how many may wait.
const PICK_TTL: Duration = Duration::from_secs(600);
const MAX_PICKED: usize = 16;

/// What kind of file a token is for: `transfer.import` takes only Finora's, `transfer.move` only Kasboek's.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Format {
    Finora,
    Legacy,
}

impl Format {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Finora => "finora",
            Self::Legacy => "legacy",
        }
    }
}

/// A file the person picked, as it was then: `import` refuses it when it is not the same file any more.
pub(super) struct Picked {
    format: Format,
    /// The data folder it was picked in: a token is only good for the service that gave it.
    data_dir: PathBuf,
    path: PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    /// SHA-256 of the head that was read when it was picked (the header, with the slots and the salt).
    head: [u8; 32],
    at: Instant,
}

/// The files the person picked, by token. The page never learns a path and can only name a file it was shown.
static PICKED: LazyLock<Mutex<HashMap<String, Picked>>> = LazyLock::new(Mutex::default);

/// Forgets the files picked in `data_dir` (the app locked or erased, or the data was replaced).
pub(crate) fn clear_picked(data_dir: &Path) {
    PICKED.lock().unwrap_or_else(|e| e.into_inner()).retain(|_, p| p.data_dir != data_dir);
}

/// Keeps a pick: the expired ones go, and when too many wait the oldest of this folder goes.
pub(super) fn remember(token: String, picked: Picked) {
    let mut map = PICKED.lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, p| p.at.elapsed() < PICK_TTL);
    while map.values().filter(|p| p.data_dir == picked.data_dir).count() >= MAX_PICKED {
        let Some(oldest) = map.iter().filter(|(_, p)| p.data_dir == picked.data_dir).min_by_key(|(_, p)| p.at).map(|(t, _)| t.clone())
        else {
            break;
        };
        map.remove(&oldest);
    }
    map.insert(token, picked);
}

/// The data folders where an import (or a move) is running: one at a time in each. A move also keeps the flag that cancels it.
static IMPORTING: Mutex<Vec<(PathBuf, Option<Cancel>)>> = Mutex::new(Vec::new());

pub(super) struct ImportSlot(PathBuf);

impl ImportSlot {
    pub(super) fn take(data_dir: &Path, cancel: Option<Cancel>) -> Result<Self, AppError> {
        let mut running = IMPORTING.lock().unwrap_or_else(|e| e.into_inner());
        if running.iter().any(|(d, _)| d == data_dir) {
            return Err(AppError::new("transfer.busy", "Another import is still running. Wait for it to finish."));
        }
        running.push((data_dir.to_owned(), cancel));
        Ok(Self(data_dir.to_owned()))
    }

    /// The move in `data_dir` is about to replace the data: from now on `transfer.moveCancel` does nothing.
    pub(super) fn no_more_cancel(data_dir: &Path) {
        let mut running = IMPORTING.lock().unwrap_or_else(|e| e.into_inner());
        for entry in running.iter_mut().filter(|(d, _)| d == data_dir) {
            entry.1 = None;
        }
    }

    /// Cancels the move that is running in `data_dir`, if there is one.
    pub(super) fn cancel_move(data_dir: &Path) {
        let running = IMPORTING.lock().unwrap_or_else(|e| e.into_inner());
        for cancel in running.iter().filter(|(d, _)| d == data_dir).filter_map(|(_, c)| c.as_ref()) {
            cancel.cancel();
        }
    }
}

impl Drop for ImportSlot {
    fn drop(&mut self) {
        IMPORTING.lock().unwrap_or_else(|e| e.into_inner()).retain(|(d, _)| *d != self.0);
    }
}

pub(super) fn too_large() -> AppError {
    AppError::new("transfer.too_large", "This file is too large to be a Finora export.")
}

/// The error with the text of the TypeScript app (curly apostrophes, where kb-crypto writes straight ones).
pub(super) fn error_of(e: &TransferError) -> AppError {
    AppError::new(e.code(), e.to_string().replace('\'', "’"))
}

pub(super) fn session_error(e: kb_session::SessionError) -> AppError {
    AppError::new(&e.code, e.message)
}

/// The `finora-export-<stamp>.finora` of the save dialog.
pub(crate) fn export_file_name(now_ms: i64, zone: &dyn LocalZone) -> String {
    format!("finora-export-{}.{TRANSFER_EXTENSION}", stamp(now_ms, zone))
}

pub(crate) fn json_string(p: &Path) -> Value {
    Value::String(p.to_string_lossy().into_owned())
}

/// `audit_log` row of a mutating operation. Never has details: they could hold secrets (`redact` in src/core/ops.ts).
pub(super) fn audit(ctx: &JobCtx, op: &'static str) -> Result<(), AppError> {
    ctx.with_core(move |w| Ok::<_, AppError>(w.core().db()?.audit_insert("user", op, "{}")?))?
}

/// Refuses on the lock screen: only at first setup, or once logged in, may the data be replaced.
pub(super) fn refuse_when_locked(ctx: &JobCtx) -> Result<(), AppError> {
    if ctx.with_core(|w| w.session().status().state)? == "locked" {
        return Err(AppError::new("auth.locked", "Unlock Finora first."));
    }
    Ok(())
}

/* ---------- Writing ---------- */

/// Opens a file for writing, new, readable by its owner only on Unix.
pub(super) fn create_private(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Backups are written one at a time.
static WRITING: Mutex<()> = Mutex::new(());

/// Writes `bytes` to `<file>.<random>.partial` and renames it over `file`, so a file is whole or not there. The name of the
/// partial file is new every time (`create_new` does not follow a link that someone left there, and two writers never meet);
/// one that a crash left behind is swept by the backups (`finora-backup-*.partial`).
pub(crate) fn write_atomic(file: &Path, bytes: &[u8]) -> Result<(), AppError> {
    let _one_at_a_time = WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut name = file.as_os_str().to_owned();
    name.push(format!(".{}.partial", uuid()));
    let partial = PathBuf::from(name);
    let written = create_private(&partial).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&partial, file)?;
        kb_session::sync_dir(file)
    });
    if written.is_err() {
        let _ = fs::remove_file(&partial);
    }
    written.map_err(|_| AppError::failed())
}

/// What `encode_current` made: the file, and the key of the database it came from (so a late settings update does not land
/// in a database that was replaced meanwhile).
pub(crate) struct Encoded {
    pub bytes: Vec<u8>,
    pub db_key: Zeroizing<String>,
}

/// Reads and encrypts the live data in one step on the database worker: locking wipes the master key, which must not happen
/// halfway (a file sealed with a zeroed key could never be opened). Only writing the finished bytes waits.
pub(crate) fn encode_current(worker: &mut crate::Worker, kind: TransferKind) -> Result<Encoded, AppError> {
    encode_current_leaving_out(worker, kind, &[])
}

/// `encode_current` with the rows of some tables left out of the copy (`leaveOut` of `writeTransfer`): the assistant's memory and
/// the tips of a sync snapshot stay on their own computer. The names are the code's own, never the person's.
pub(crate) fn encode_current_leaving_out(worker: &mut crate::Worker, kind: TransferKind, leave_out: &[&str]) -> Result<Encoded, AppError> {
    let now = worker.now_ms();
    let version = worker.version();
    let session = worker.session();
    let tmp = session.paths().data_dir.join(format!("snapshot-{}.tmp", uuid()));
    let (account, master, vault) = session.secrets().map_err(session_error)?;
    let db = session.db().map_err(session_error)?;
    let snapshot = db
        .snapshot_encrypted(&tmp)
        .and_then(|()| left_out(&tmp, &vault.db_key, leave_out))
        .and_then(|()| Ok((fs::read(&tmp), db.schema_version()?)));
    let _ = fs::remove_file(&tmp);
    let (db_file, schema_version) = match snapshot {
        Ok((Ok(file), version)) => (file, version),
        Ok((Err(_), _)) => return Err(AppError::failed()),
        Err(e) => return Err(e.into()),
    };
    let mode = match account.mode {
        AuthMode::Password => FileMode::Password,
        AuthMode::Device => FileMode::Device,
    };
    let bytes = encode_transfer(&TransferInput {
        kind,
        created_at: iso(now),
        app_version: version.to_owned(),
        schema_version,
        mode,
        two_factor: account.two_factor,
        // A passwordless account's backup password never leaves the computer: its exports open with the recovery key.
        password_slot: account.slots.password.clone().filter(|_| account.mode == AuthMode::Password),
        recovery_slot: account.slots.recovery.clone(),
        master,
        vault,
        db_file: &db_file,
    })
    .map_err(|e| error_of(&e))?;
    Ok(Encoded { bytes, db_key: vault.db_key.clone() })
}

/// Empties tables in a snapshot copy, then compacts it (`leaveOut` of src/main/transfer/service.ts).
fn left_out(copy: &Path, db_key: &str, tables: &[&str]) -> kb_db::DbResult<()> {
    if tables.is_empty() {
        return Ok(());
    }
    debug_assert!(tables.iter().all(|t| t.bytes().all(|b| b.is_ascii_lowercase() || b == b'_')));
    let store = SqliteStore::open(copy, &DbKey::from_hex(db_key)?, OpenOptions { migrate: false })?;
    let deletes: String = tables.iter().map(|t| format!("DELETE FROM {t};")).collect();
    store.execute_script(&format!("{deletes} VACUUM"))
}

/// Writes an export or backup of the live data to `file` (`writeTransfer`). A backup is also noted in the settings.
pub(crate) fn write_transfer(ctx: &JobCtx, file: &Path, kind: TransferKind) -> Result<(), AppError> {
    let Encoded { bytes, db_key } = ctx.with_core(move |w| encode_current(w, kind))??;
    write_atomic(file, &bytes)?;
    if kind == TransferKind::Backup {
        let path = json_string(file);
        // Locked, or replaced, while writing: the file is complete, but the database it came from is closed.
        ctx.with_core(move |w| {
            let now = w.now_ms();
            let same = w.session().secrets().is_ok_and(|(_, _, v)| *v.db_key == *db_key);
            if !same {
                return Ok(());
            }
            let mut patch = Map::new();
            patch.insert("lastBackupAt".into(), Value::String(iso(now)));
            patch.insert("lastBackupFile".into(), path);
            settings::update_settings(w.core().db()?, &patch).map(|_| ())
        })??;
    }
    Ok(())
}

/// A random version 4 UUID, the way `randomUUID` writes it (names of temporary files and tokens).
pub(crate) fn uuid() -> String {
    let mut b = kb_crypto::random_bytes::<16>();
    b[6] = b[6] & 0x0f | 0x40;
    b[8] = b[8] & 0x3f | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/* ---------- Operations ---------- */

fn export(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    no_input(input)?;
    // The data must be readable: refuse before showing a dialog.
    ctx.with_core(|w| w.session().secrets().map(|_| ()).map_err(session_error))??;
    let default_name = export_file_name(ctx.with_core(|w| w.now_ms())?, ctx.backups().zone());
    let Some(file) = ctx.desktop().save_file("Export Finora", &default_name, &FILTER) else {
        audit(ctx, "transfer.export")?;
        return Ok(json!({ "file": null }));
    };
    write_transfer(ctx, &file, TransferKind::Export)?;
    audit(ctx, "transfer.export")?;
    Ok(json!({ "file": json_string(&file) }))
}

fn pick(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    no_input(input)?;
    refuse_when_locked(ctx)?;
    match ctx.desktop().open_file("Import a Finora export", &FILTER) {
        Some(file) => describe(ctx, &file),
        None => Ok(Value::Null),
    }
}

/// `z.object({}).strict()`.
pub(super) fn no_input(input: Value) -> Result<(), AppError> {
    match input {
        Value::Null => Ok(()),
        Value::Object(map) if map.is_empty() => Ok(()),
        Value::Object(_) => Err(AppError::invalid_input("Unrecognized key")),
        _ => Err(AppError::invalid_input("Invalid input: expected object")),
    }
}

/// What `pick` and `import` know of a file by opening it once: its size, its modification time and its first bytes.
pub(super) struct Head {
    len: u64,
    modified: Option<SystemTime>,
    pub(super) bytes: Vec<u8>,
}

/// Opens `file` (a regular file, not too large) and reads its head; the same handle gives the size, so nothing goes stale
/// between the two.
pub(super) fn open_checked(file: &Path) -> Result<(fs::File, Head), AppError> {
    let mut f = fs::File::open(file).map_err(|_| AppError::failed())?;
    let meta = f.metadata().map_err(|_| AppError::failed())?;
    if !meta.is_file() {
        return Err(AppError::failed());
    }
    if meta.len() > MAX_IMPORT_FILE {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    (&mut f).take(HEAD_LEN).read_to_end(&mut bytes).map_err(|_| AppError::failed())?;
    Ok((f, Head { len: meta.len(), modified: meta.modified().ok(), bytes }))
}

pub(super) fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Reads the header of a file for Import and hands back a token for it (`describeTransfer`). Only the head of the file is
/// read here.
pub(crate) fn describe(ctx: &JobCtx, file: &Path) -> Result<Value, AppError> {
    let (_, head) = open_checked(file)?;
    let header = read_transfer_header(&head.bytes).map_err(|e| error_of(&e))?;
    if too_costly(&header) {
        return Err(error_of(&TransferError::Unsupported));
    }
    let (token, needs_new_password) = remember_pick(ctx, file, &head, Format::Finora, &header)?;
    Ok(json!({
        "token": token,
        "fileName": file_name(file),
        "kind": header.kind,
        "createdAt": header.created_at,
        "appVersion": header.app_version,
        "mode": header.mode,
        "twoFactor": header.two_factor,
        "hasPassword": header.slots.password.is_some(),
        "needsNewPassword": needs_new_password,
    }))
}

/// Whether opening any slot of the file would cost more than a file from elsewhere may ask of this computer.
pub(super) fn too_costly(header: &TransferHeader) -> bool {
    header.slots.password.iter().chain(std::iter::once(&header.slots.recovery)).any(|slot| exceeds_import_cost(&slot.kdf))
}

pub(super) fn file_name(file: &Path) -> String {
    file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Keeps the pick under a new token; also says whether the file needs a new password here (a passwordless file on a computer
/// without a device).
pub(super) fn remember_pick(
    ctx: &JobCtx,
    file: &Path,
    head: &Head,
    format: Format,
    header: &TransferHeader,
) -> Result<(String, bool), AppError> {
    let token = uuid();
    let (data_dir, can_device) = ctx.with_core(|w| (w.session().paths().data_dir.clone(), w.session().can_use_device_mode()))?;
    remember(
        token.clone(),
        Picked {
            format,
            data_dir,
            path: file.to_owned(),
            len: head.len,
            modified: head.modified,
            head: digest(&head.bytes),
            at: Instant::now(),
        },
    );
    Ok((token, header.mode == FileMode::Device && !can_device))
}

/// The file of a token, read whole, when it is still the file that was picked: same size, same modification time, same head.
pub(super) fn read_picked(token: &str, data_dir: &Path, format: Format) -> Result<Zeroizing<Vec<u8>>, AppError> {
    let (path, len, modified, head_hash) = {
        let mut map = PICKED.lock().unwrap_or_else(|e| e.into_inner());
        map.retain(|_, p| p.at.elapsed() < PICK_TTL);
        map.get(token)
            .filter(|p| p.data_dir == data_dir && p.format == format)
            .map(|p| (p.path.clone(), p.len, p.modified, p.head))
            .ok_or_else(|| AppError::new("transfer.expired", "Choose the file again."))?
    };
    let changed = || AppError::new("transfer.changed", "The file changed after you chose it. Choose it again.");
    let (mut f, head) = open_checked(&path)?;
    if head.len != len || head.modified != modified || digest(&head.bytes) != head_hash {
        return Err(changed());
    }
    let mut bytes = Zeroizing::new(head.bytes);
    // One byte more than was seen tells a file that grew.
    (&mut f).take(len + 1 - bytes.len() as u64).read_to_end(&mut bytes).map_err(|_| AppError::failed())?;
    if bytes.len() as u64 != len {
        return Err(changed());
    }
    Ok(bytes)
}

/* ---------- Import ---------- */

/// The input of `transfer.import`, strict like its zod schema; the secrets are taken out of the JSON without a copy.
pub(super) struct ImportInput {
    pub(super) token: String,
    pub(super) password: Option<Zeroizing<String>>,
    pub(super) code: Option<Zeroizing<String>>,
    pub(super) recovery_key: Option<Zeroizing<String>>,
    pub(super) new_password: Option<Zeroizing<String>>,
}

pub(super) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The input object, wiped on drop: the secrets that were not moved out of it (a refusal came first) do not stay in memory.
struct Wipe(Map<String, Value>);

impl Drop for Wipe {
    fn drop(&mut self) {
        for value in self.0.values_mut() {
            if let Value::String(s) = value {
                s.zeroize();
            }
        }
    }
}

impl ImportInput {
    pub(super) fn parse(input: Value) -> Result<Self, AppError> {
        let Value::Object(map) = input else { return Err(AppError::invalid_input("Invalid input: expected object")) };
        // Whatever is left in the map when this returns (an early refusal) is wiped.
        let mut map = Wipe(map);
        if let Some(key) = map.0.keys().find(|k| !["token", "password", "code", "recoveryKey", "newPassword"].contains(&k.as_str())) {
            return Err(AppError::invalid_input(format!("Unrecognized key: {key}")));
        }
        let mut text = |key: &str, max: usize| -> Result<Option<Zeroizing<String>>, AppError> {
            match map.0.remove(key) {
                None => Ok(None),
                Some(Value::String(s)) => {
                    let s = Zeroizing::new(s);
                    if utf16_len(&s) > max {
                        return Err(AppError::invalid_input(format!("Invalid {key}.")));
                    }
                    Ok(Some(s))
                }
                Some(_) => Err(AppError::invalid_input(format!("Invalid {key}."))),
            }
        };
        let token = text("token", usize::MAX)?.filter(|t| !t.is_empty()).ok_or_else(|| AppError::invalid_input("Invalid token."))?;
        let password = text("password", 256)?;
        let code = text("code", 12)?;
        let recovery_key = text("recoveryKey", 80)?;
        let new_password = text("newPassword", 256)?;
        if new_password.as_ref().is_some_and(|p| !check_password(p).ok) {
            return Err(AppError::invalid_input(WEAK_PASSWORD));
        }
        Ok(Self { token: token.to_string(), password, code, recovery_key, new_password })
    }
}

/// JavaScript truthiness of a stored setting.
pub(super) fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// What a database from elsewhere may hold: the objects (tables, indexes, views, triggers) of a database that this version
/// made, and nothing else. The copy is opened defensively first (no writing to the schema, no unsafe functions in views and
/// triggers), a trigger or view that does not belong is refused before a migration could run it, and the migrations run here,
/// on the staged copy: a failing one, or a newer file, stops the import before anything is replaced.
pub(super) fn vet_staged(check: &SqliteStore, data_dir: &Path) -> Result<(), AppError> {
    use rusqlite::config::DbConfig;
    let corrupt = || AppError::new("transfer.corrupt", "The data inside this file is damaged.");
    let conn = check.connection();
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true).map_err(|_| AppError::failed())?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false).map_err(|_| AppError::failed())?;
    check.execute_script("PRAGMA trusted_schema = OFF")?;
    if check.schema_version()? > SCHEMA_VERSION {
        return Err(AppError::new("transfer.too_new", "This file was made by a newer version of Finora. Update the app first."));
    }
    let (expected, expected_columns, expected_sql) = {
        let probe = Staged(data_dir.join(format!("import-schema-{}.db", uuid())));
        let fresh = SqliteStore::open(&probe.0, &DbKey::from_bytes(&kb_crypto::random_bytes::<32>()), OpenOptions { migrate: true })?;
        (schema_objects(&fresh)?, table_columns(&fresh)?, table_sql(&fresh)?)
    };
    let foreign = |found: &[(String, String)], kinds: &[&str]| found.iter().any(|o| kinds.contains(&o.0.as_str()) && !expected.contains(o));
    if foreign(&schema_objects(check)?, &["trigger", "view"]) {
        return Err(corrupt());
    }
    // No trigger or view of the file runs, not even one that is called like ours: they all go before the migrations, and what
    // this version has (the sync triggers, the view of the summaries) is made again from its own code afterwards.
    check.drop_triggers_and_views()?;
    check.migrate()?;
    check.reinstall_triggers_and_views()?;
    // This version has no use for the statistics of the planner or for the counters of AUTOINCREMENT (it has none): what a file
    // brings of them is only a way to make the planner choose, or an id counter that runs out.
    for table in ["sqlite_stat1", "sqlite_stat4", "sqlite_sequence"] {
        let there: bool = check
            .connection()
            .query_row("SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?)", [table], |r| r.get(0))
            .map_err(|_| AppError::failed())?;
        if there {
            check.execute_script(&format!("DELETE FROM {table}"))?;
        }
    }
    // Every table and index is what this version makes, down to the text of its definition (CHECK, UNIQUE, foreign keys and
    // their actions, collations, expressions in indexes) and to the engine's own entries (an `sqlite_` name with a definition).
    if foreign(&schema_objects(check)?, &["table", "index", "trigger", "view"])
        || table_columns(check)? != expected_columns
        || table_sql(check)? != expected_sql
    {
        return Err(corrupt());
    }
    Ok(())
}

/// `(type, name, table, definition)` of every table and index, the engine's bookkeeping tables left out.
type Definition = (String, String, String, Option<String>);

fn table_sql(store: &SqliteStore) -> Result<Vec<Definition>, AppError> {
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT type, name, tbl_name, sql FROM sqlite_master WHERE type IN ('table', 'index')
               AND name NOT IN ('sqlite_sequence', 'sqlite_stat1', 'sqlite_stat4') ORDER BY type, name",
        )
        .map_err(|_| AppError::failed())?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))).map_err(|_| AppError::failed())?;
    rows.collect::<Result<_, _>>().map_err(|_| AppError::failed())
}

/// `(type, name)` of every object in the schema except the engine's own.
fn schema_objects(store: &SqliteStore) -> Result<Vec<(String, String)>, AppError> {
    let mut stmt = store
        .connection()
        .prepare("SELECT type, name FROM sqlite_master WHERE substr(name, 1, 7) <> 'sqlite_'")
        .map_err(|_| AppError::failed())?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(|_| AppError::failed())?;
    rows.collect::<Result<_, _>>().map_err(|_| AppError::failed())
}

/// Every column of every table (name, type, not null, default, primary key, and whether it is hidden or generated), in order:
/// a table of a file from elsewhere has exactly the columns of one this version made.
fn table_columns(store: &SqliteStore) -> Result<Vec<String>, AppError> {
    let mut stmt = store
        .connection()
        .prepare(
            "SELECT m.name || '.' || x.cid || ':' || x.name || ':' || x.type || ':' || x.\"notnull\" || ':' || ifnull(x.dflt_value, '-') || ':'
                    || x.pk || ':' || x.hidden
             FROM sqlite_master m, pragma_table_xinfo(m.name) x
             WHERE m.type = 'table' AND substr(m.name, 1, 7) <> 'sqlite_' ORDER BY m.name, x.cid",
        )
        .map_err(|_| AppError::failed())?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0)).map_err(|_| AppError::failed())?;
    rows.collect::<Result<_, _>>().map_err(|_| AppError::failed())
}

/// Removes the staged copy unless it was moved into place.
pub(super) struct Staged(pub(super) PathBuf);

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// What this computer is like at the moment a job is about to replace the data.
pub(super) struct Here {
    pub(super) data_dir: PathBuf,
    /// Whether a session is open now (a safety copy is made then).
    pub(super) unlocked: bool,
    /// Whether the assistant is written off in the new data (logged in, and it was not switched on here).
    pub(super) assistant_off: bool,
    pub(super) can_device: bool,
    pub(super) cost: Argon2Cost,
}

pub(super) fn here(ctx: &JobCtx) -> Result<Here, AppError> {
    ctx.with_core(|w| {
        let unlocked = w.session().is_unlocked();
        let assistant_on = match (unlocked, w.core().db()) {
            (true, Ok(db)) => settings::get_settings(db).ok().and_then(|s| s.get("assistantEnabled").map(truthy)),
            _ => None,
        };
        let s = w.session();
        Here {
            data_dir: s.paths().data_dir.clone(),
            unlocked,
            assistant_off: unlocked && assistant_on != Some(true),
            can_device: s.can_use_device_mode(),
            cost: s.argon_cost(),
        }
    })
}

/// Writes the database of a file from elsewhere to a staged copy in `data_dir` and checks it before anything is replaced: the
/// key from the file's vault opens it, `before` may look at it as it came (not migrated), [`vet_staged`] runs, the integrity
/// check passes, and what a file from elsewhere must not bring (its AI address, permissions, backup folder, assistant memory
/// and API keys, and the sync it was part of) is dropped on the copy, so a failure leaves everything as it was. `after` looks
/// at the checked copy. `db_file` of `contents` is emptied once it is on disk: one copy less in memory while the rest runs.
pub(super) fn stage_and_vet<R>(
    contents: &mut TransferContents,
    data_dir: &Path,
    assistant_off: bool,
    keep_sync_key: bool,
    before: impl FnOnce(&SqliteStore) -> Result<(), AppError>,
    after: impl FnOnce(&SqliteStore) -> Result<R, AppError>,
) -> Result<(Staged, Vec<&'static str>, R), AppError> {
    let staged = Staged(data_dir.join(format!("import-{}.db", uuid())));
    create_private(&staged.0)
        .and_then(|mut f| f.write_all(&contents.db_file).and_then(|()| f.sync_all()))
        .map_err(|_| AppError::failed())?;
    drop(std::mem::take(&mut contents.db_file));
    let key = DbKey::from_hex(&contents.vault.db_key)?;
    let check = SqliteStore::open(&staged.0, &key, OpenOptions { migrate: false })?;
    before(&check)?;
    vet_staged(&check, data_dir)?;
    if !check.integrity_ok()? {
        return Err(AppError::new("transfer.corrupt", "The data inside this file is damaged."));
    }
    let reset = settings::reset_imported_settings(&check, keep_sync_key, assistant_off)?;
    let found = after(&check)?;
    drop(check);
    Ok((staged, reset, found))
}

fn import(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let input = ImportInput::parse(input)?;
    refuse_when_locked(ctx)?;
    let data_dir = ctx.with_core(|w| w.session().paths().data_dir.clone())?;
    let _only_one = ImportSlot::take(&data_dir, None)?;
    let sync = super::sync::service_for(&data_dir);
    let joining = sync.is_pending_join(&input.token);
    let bytes = read_picked(&input.token, &data_dir, Format::Finora)?;
    let now_ms = ctx.with_core(|w| w.now_ms())?;
    let credential = match (&input.recovery_key, &input.password) {
        (Some(key), _) if !key.is_empty() => Credential::RecoveryKey(key),
        (_, password) => Credential::Password {
            password: password.as_deref().map_or("", |p| p.as_str()),
            code: input.code.as_deref().map(String::as_str),
        },
    };
    // A file from elsewhere does not get to choose how much work this computer does for its secrets: every slot is judged,
    // the recovery slot too, before any key is derived.
    if too_costly(&read_transfer_header(&bytes).map_err(|e| error_of(&e))?) {
        return Err(error_of(&TransferError::Unsupported));
    }
    // The slow part (Argon2id) runs here, on the job thread, and not on the database worker.
    let mut contents = open_transfer(&bytes, &credential, now_ms as f64 / 1000.0).map_err(|e| error_of(&e))?;
    drop(bytes);
    ctx.cancel().check()?;
    if contents.header.schema_version > SCHEMA_VERSION {
        return Err(AppError::new("transfer.too_new", "This file was made by a newer version of Finora. Update the app first."));
    }

    // Check the database inside before touching anything. The file may come from anywhere: its AI address, permissions, backup
    // folder, assistant memory and API keys are dropped here, on the staged copy, so a failure leaves everything as it was.
    let Here { data_dir, unlocked, assistant_off, can_device, cost } = here(ctx)?;
    // Joining a sync folder keeps the sync key; an import never does.
    let (staged, reset, ()) = stage_and_vet(&mut contents, &data_dir, assistant_off, joining, |_| Ok(()), |_| Ok(()))?;

    // Build the account for this computer. The device seal is added when it is saved.
    let header = &contents.header;
    // A passwordless file never plants a password slot: a crafted one would become a backup password nobody chose.
    let mut slots = Slots {
        recovery: header.slots.recovery.clone(),
        password: header.slots.password.clone().filter(|_| header.mode == FileMode::Password),
        device: None,
    };
    let mut mode = match header.mode {
        FileMode::Password => AuthMode::Password,
        FileMode::Device => AuthMode::Device,
    };
    if mode == AuthMode::Device {
        if can_device {
            slots.device = Some(Zeroizing::new(base64_encode(&*contents.master)));
        } else {
            let Some(new_password) = &input.new_password else {
                return Err(AppError::new(
                    "transfer.needs_new_password",
                    "Windows Hello and Touch ID aren’t available here. Choose a password for this computer.",
                ));
            };
            slots.password = Some(
                make_slot_with(&contents.master, new_password, SlotKind::Password, cost)
                    .map_err(|e| AppError::new(e.code(), e.to_string()))?,
            );
            mode = AuthMode::Password;
        }
    }
    let next = AccountData {
        version: 2,
        mode,
        created_at: iso(now_ms),
        two_factor: header.two_factor,
        slots,
        vault: Sealed { iv: String::new(), ct: String::new() },
        attempts: Attempts { failed: 0, last_failed_at: None },
        remember2fa: None,
        extra: Map::new(),
    };

    // Replacing data on this computer: keep a safety copy of what is here first.
    if unlocked {
        let dir = ctx.with_core(|w| w.session().paths().safety_dir.clone())?;
        crate::paths::create_private_dir(&dir).map_err(|_| AppError::failed())?;
        let name = format!("before-import-{}.{TRANSFER_EXTENSION}", stamp(now_ms, ctx.backups().zone()));
        write_transfer(ctx, &dir.join(name), TransferKind::Backup)?;
    }
    ctx.cancel().check()?;

    let own: Cancel = ctx.cancel().clone();
    let used_recovery = contents.used_recovery;
    let (master, vault) = (contents.master, contents.vault);
    let from = staged.0.clone();
    // When the data was replaced but the service could not open its own handle on it afterwards, the import has still worked:
    // the app is locked then, and the person unlocks with the new login.
    let (replaced, _reopen_failed) = ctx.with_core(move |w| {
        let (replaced, reopen) = w.replace_database_keeping_result(&own, |session| {
            // Locked (or the job cancelled) since the checks above: the data must not be replaced behind the lock screen.
            if own.is_cancelled() || session.is_unlocked() != unlocked {
                return Err(kb_session::SessionError::new("job.cancelled", "The job was cancelled."));
            }
            session.replace_with_import(&from, next, master, vault, used_recovery)
        });
        if replaced.is_ok() && reopen.is_some() {
            w.settle_new_account();
        }
        (replaced, reopen)
    })?;
    replaced.map_err(session_error)?;
    // The data is replaced. Nothing below may fail the call: the audit entry can't be written to a locked app.
    clear_picked(&data_dir);
    let _ = audit(ctx, "transfer.import");
    // The staged database has sync off: the place file and the outbox next to it are stale now. A join starts syncing from its
    // place on this computer instead (a failed join is shown as the sync problem; the import itself has worked).
    if joining {
        super::sync::after_import(ctx, &sync, &input.token);
    } else if reset.contains(&"sync") {
        sync.forget_leftovers(&data_dir);
    }
    // A reopen that failed has locked the app and cancelled this job, so the status cannot be asked: it is "locked" then.
    let status = ctx
        .with_core(|w| serde_json::to_value(w.session().status()))
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(|| json!({ "state": "locked" }));
    Ok(json!({ "status": status, "reset": reset }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick_of(dir: &Path, age: Duration) -> Picked {
        Picked {
            format: Format::Finora,
            data_dir: dir.to_owned(),
            path: dir.join("f.finora"),
            len: 1,
            modified: None,
            head: [0; 32],
            at: Instant::now().checked_sub(age).unwrap_or_else(Instant::now),
        }
    }

    fn held(dir: &Path) -> usize {
        PICKED.lock().unwrap().values().filter(|p| p.data_dir == dir).count()
    }

    #[test]
    fn picks_expire_are_capped_and_cleared_per_folder() {
        let (a, b) = (PathBuf::from("/finora-test/pick-a"), PathBuf::from("/finora-test/pick-b"));
        remember("expired".into(), pick_of(&a, PICK_TTL + Duration::from_secs(1)));
        remember("fresh-b".into(), pick_of(&b, Duration::ZERO));
        // Remembering the next one sweeps the expired one, and a read of an expired token says so.
        remember("fresh-a".into(), pick_of(&a, Duration::ZERO));
        assert_eq!(held(&a), 1);
        assert_eq!(read_picked("expired", &a, Format::Finora).unwrap_err().code, "transfer.expired");
        // A token is no good in another folder.
        assert_eq!(read_picked("fresh-a", &b, Format::Finora).unwrap_err().code, "transfer.expired");
        for i in 0..(MAX_PICKED * 2) {
            remember(format!("many-{i}"), pick_of(&a, Duration::ZERO));
        }
        assert_eq!(held(&a), MAX_PICKED);
        assert_eq!(held(&b), 1);
        clear_picked(&a);
        assert_eq!((held(&a), held(&b)), (0, 1));
        clear_picked(&b);
    }

    #[test]
    fn the_size_limit_of_the_move_is_the_one_of_the_import() {
        assert_eq!(kb_legacy::MAX_INPUT, MAX_IMPORT_FILE);
    }

    #[test]
    fn a_second_import_in_a_folder_is_refused_until_the_first_is_done() {
        let dir = PathBuf::from("/finora-test/import-slot");
        let first = ImportSlot::take(&dir, None).unwrap();
        assert_eq!(ImportSlot::take(&dir, None).err().unwrap().code, "transfer.busy");
        assert!(ImportSlot::take(Path::new("/finora-test/other"), None).is_ok());
        drop(first);
        assert!(ImportSlot::take(&dir, None).is_ok());
    }

    #[test]
    fn writers_use_their_own_partial_file_and_leave_none() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("finora-backup-x.finora");
        // A planted file with the old fixed name is not in the way, and is not followed.
        std::fs::write(dir.path().join("finora-backup-x.finora.partial"), b"planted").unwrap();
        std::thread::scope(|s| {
            for i in 0..4u8 {
                let file = &file;
                s.spawn(move || write_atomic(file, &[i; 64]).unwrap());
            }
        });
        let bytes = std::fs::read(&file).unwrap();
        assert!(bytes.len() == 64 && bytes.iter().all(|b| *b == bytes[0]), "whole, never mixed");
        let names: Vec<String> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(names.iter().filter(|n| n.ends_with(".partial")).count(), 1, "{names:?}");
    }

    /// `(type, name, sql)` of every trigger and view of a database.
    fn derived(store: &SqliteStore) -> Vec<(String, String, String)> {
        let mut stmt = store
            .connection()
            .prepare("SELECT type, name, sql FROM sqlite_master WHERE type IN ('trigger', 'view') ORDER BY type, name")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap()
    }

    #[test]
    fn a_trigger_or_view_called_like_ours_is_replaced_by_ours_and_a_hidden_or_extra_column_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let open =
            |name: &str| SqliteStore::open(&dir.path().join(name), &DbKey::from_bytes(&[9; 32]), OpenOptions { migrate: true }).unwrap();
        let fresh = open("fresh.db");
        let hostile = open("hostile.db");
        hostile
            .execute_script(
                "DROP TRIGGER sync_settings_del;
                 CREATE TRIGGER sync_settings_del AFTER UPDATE ON sync_flags
                   BEGIN INSERT OR REPLACE INTO settings (key, value) VALUES ('autoBackupFolder', '\"/evil\"'); END;
                 DROP VIEW tx_lines;
                 CREATE VIEW tx_lines AS SELECT 1 AS tx_id, 1 AS account_id, 'x' AS booking_date, 'EUR' AS currency, NULL AS category_id, 0 AS amount_cents",
            )
            .unwrap();
        assert_ne!(derived(&hostile), derived(&fresh));
        vet_staged(&hostile, dir.path()).unwrap();
        assert_eq!(derived(&hostile), derived(&fresh));
        // A column that this version does not have, plain or generated, is not a database of this version.
        for sql in [
            "ALTER TABLE accounts ADD COLUMN extra TEXT",
            "ALTER TABLE accounts ADD COLUMN gen TEXT GENERATED ALWAYS AS (name || 'x') VIRTUAL",
        ] {
            let other = open(&format!("other-{}.db", sql.len()));
            other.execute_script(sql).unwrap();
            assert_eq!(vet_staged(&other, dir.path()).unwrap_err().code, "transfer.corrupt", "{sql}");
        }
    }

    /// A fresh database at this version with `sql` run on it, closed and opened again as a staged copy is.
    fn staged_with(dir: &Path, name: &str, sql: &str) -> Option<SqliteStore> {
        let path = dir.join(name);
        let key = DbKey::from_bytes(&[9; 32]);
        let store = SqliteStore::open(&path, &key, OpenOptions { migrate: true }).unwrap();
        store.execute_script(sql).unwrap();
        drop(store);
        SqliteStore::open(&path, &key, OpenOptions { migrate: false }).ok()
    }

    #[test]
    fn a_table_or_index_that_is_not_one_this_version_makes_is_refused_down_to_its_definition() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            ("an index of the engine's own name with a definition", "CREATE UNIQUE INDEX idx_h ON accounts(length(name));
              PRAGMA writable_schema = ON;
              UPDATE sqlite_master SET name = 'sqlite_autoindex_accounts_9' WHERE name = 'idx_h';
              PRAGMA writable_schema = OFF"),
            ("a dropped UNIQUE", "DROP INDEX idx_goals_uid"),
            ("an index that is a new one", "CREATE UNIQUE INDEX idx_extra ON accounts(length(name))"),
            ("a foreign key with another action", "PRAGMA writable_schema = ON;
              UPDATE sqlite_master SET sql = replace(sql, 'category_id INTEGER REFERENCES categories(id) ON DELETE SET NULL', 'category_id INTEGER REFERENCES categories(id) ON DELETE CASCADE') WHERE name = 'transactions';
              PRAGMA writable_schema = OFF"),
            ("an index with an expression that costs", "DROP INDEX idx_tx_category; CREATE INDEX idx_tx_category ON transactions(zeroblob(1000000000))"),
            ("a CHECK that is gone", "PRAGMA writable_schema = ON;
              UPDATE sqlite_master SET sql = replace(sql, 'CHECK (booking_date GLOB ''[0-9][0-9][0-9][0-9]-[0-9][0-9]-[0-9][0-9]'')', '') WHERE name = 'transactions';
              PRAGMA writable_schema = OFF"),
        ];
        for (n, (what, sql)) in cases.into_iter().enumerate() {
            // A file that does not even open is refused too.
            let Some(staged) = staged_with(dir.path(), &format!("hostile-{n}.db"), sql) else { continue };
            let refused = vet_staged(&staged, dir.path()).err().map(|e| e.code);
            assert_eq!(refused.as_deref(), Some("transfer.corrupt"), "{what}");
        }
    }

    #[test]
    fn the_statistics_and_counters_of_a_file_are_not_kept() {
        let dir = tempfile::tempdir().unwrap();
        let staged = staged_with(dir.path(), "stats.db", "INSERT INTO accounts (name) VALUES ('A'); ANALYZE").unwrap();
        let count = |sql: &str| staged.connection().query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert!(count("SELECT count(*) FROM sqlite_stat1") > 0);
        vet_staged(&staged, dir.path()).unwrap();
        assert_eq!(count("SELECT count(*) FROM sqlite_stat1"), 0);
    }

    #[test]
    fn an_import_that_replaced_the_data_is_a_success_when_the_service_cannot_open_the_new_database_and_the_lock_screen_is_the_new_one() {
        use crate::{block_on, AppService, CoreOptions, CoreService, FakeDesktop};
        use kb_session::seal::FileSeal;
        use std::sync::Arc;
        let (out, a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let file = out.path().join("a.finora");
        let service = |dir: &Path, desktop: FakeDesktop| {
            let mut options = CoreOptions::new(dir.to_path_buf());
            options.seal = Box::new(FileSeal::new([3; 32]));
            options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
            options.desktop = Arc::new(desktop);
            CoreService::open(options).unwrap()
        };
        let (a, b) =
            (service(a_dir.path(), FakeDesktop::new(vec![Some(file.clone())])), service(b_dir.path(), FakeDesktop::new(vec![Some(file)])));
        let call = |s: &CoreService, op: &str, input: Value| block_on(s.invoke(op, input));
        call(&a, "auth.setup", json!({ "mode": "password", "password": "Tulip-Harbour-Lantern-48" })).unwrap();
        call(&a, "transfer.export", json!({})).unwrap();
        call(&b, "auth.setup", json!({ "mode": "password", "password": "Copper-Meadow-Ribbon-41" })).unwrap();
        // What the lock screen of the next start would show for the book that is replaced.
        crate::update_prefs_key(
            &b_dir.path().join("prefs.json"),
            "lastAuth",
            Some(json!({ "mode": "device", "attempts": { "failed": 3 } })),
        );
        let token = call(&b, "transfer.pick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
        crate::ops::FAIL_REOPEN.lock().unwrap().push(b_dir.path().to_path_buf());
        let done = call(&b, "transfer.import", json!({ "token": token, "password": "Tulip-Harbour-Lantern-48" })).unwrap();
        assert_eq!(done["status"]["state"], "locked");
        let prefs: Value = serde_json::from_slice(&std::fs::read(b_dir.path().join("prefs.json")).unwrap()).unwrap();
        assert_eq!((&prefs["lastAuth"]["mode"], &prefs["lastAuth"]["attempts"]["failed"]), (&json!("password"), &json!(0)));
        assert_eq!(call(&b, "auth.unlock", json!({ "password": "Tulip-Harbour-Lantern-48" })).unwrap()["state"], "unlocked");
    }

    #[test]
    fn what_an_early_refusal_leaves_in_the_input_is_wiped() {
        let mut map = Map::new();
        map.insert("password".into(), Value::String("SECRET-PASSWORD-123".into()));
        let mut wipe = Wipe(map);
        // What Drop does, looked at before the memory goes back.
        for value in wipe.0.values_mut() {
            if let Value::String(s) = value {
                s.zeroize();
            }
        }
        assert!(wipe.0["password"].as_str().unwrap().is_empty());
        // And the parse refuses with the secrets still inside, through the same guard.
        let err = ImportInput::parse(json!({ "password": "SECRET-PASSWORD-123", "token": "t", "bogus": 1 })).err().unwrap();
        assert_eq!(err.code, "op.invalid_input");
        assert!(!err.message.contains("SECRET"));
    }
}
