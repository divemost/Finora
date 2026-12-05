//! Finora's own operations of the move from Kasboek: `transfer.moveStatus`, `transfer.movePick`, `transfer.move` and
//! `transfer.moveCancel`. They are outside the contract (see `ops/report.rs` for the other own operations): the assistant and
//! the system are refused them, the lock gate of the service does not run for them, and each one refuses on the lock screen
//! itself, except `transfer.moveStatus`, which the lock screen asks.
//!
//! Kasboek's data folder is only ever stat-ed (is there an account file, is there a folder of its safety copies). A file is
//! read only after the person picked it, and what the page learns of it before the password is typed is a few typed values
//! of its header, which nothing vouches for yet: no free text, no version, no path.
use super::transfer::{
    self, audit, clear_picked, file_name, here, no_input, open_checked, read_picked, refuse_when_locked, remember_pick, session_error,
    stage_and_vet, write_transfer, Format, Here, ImportInput, ImportSlot,
};
use crate::jobs::{Cancel, JobCtx, ServiceTable};
use crate::{AppError, AppEvent};
use kb_core::backup_tiers::stamp;
use kb_core::input::{optional, parse_input};
use kb_crypto::aead::Sealed;
use kb_crypto::encoding::base64_encode;
use kb_crypto::format::FINORA;
use kb_crypto::transfer::{read_transfer_header, AuthMode as FileMode, TransferContents, TransferHeader, TransferKind, TRANSFER_EXTENSION};
use kb_db::{Store, SCHEMA_VERSION};
use kb_legacy::{Refusal, Secret};
use kb_session::account::{AccountData, Attempts, AuthMode, Slots};
use kb_session::password::check_password;
use kb_session::time::{iso, parse_iso};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};
use zeroize::Zeroizing;

/// The operations of this file.
pub(super) const OWN_OPS: [&str; 4] = ["transfer.moveStatus", "transfer.movePick", "transfer.move", "transfer.moveCancel"];

pub(super) fn register(table: &mut ServiceTable) {
    table
        .add("transfer.moveStatus", move_status)
        .add("transfer.movePick", move_pick)
        .add("transfer.move", move_from)
        .add("transfer.moveCancel", move_cancel);
}

/// The error of a refusal of the old file: the code of [`Refusal::code`] and its English text.
fn refusal_error(r: &Refusal) -> AppError {
    AppError::new(r.code(), r.to_string())
}

/// `transfer.moveStatus`: whether there is a Kasboek to move from, whether the move was done, and whether its new recovery key
/// was never confirmed. Four booleans and nothing else: no path, and it works while locked. Kasboek's folder is only stat-ed.
fn move_status(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    no_input(input)?;
    let legacy = ctx.legacy_dir();
    let found = |name: &str, dir: bool| {
        legacy.is_some_and(|d| fs::metadata(d.join(name)).is_ok_and(|m| if dir { m.is_dir() } else { m.is_file() }))
    };
    let prefs = ctx.prefs()?.raw();
    Ok(json!({
        "legacyFound": found(kb_legacy::ACCOUNT_FILE, false),
        "safetyFolder": found(kb_legacy::SAFETY_FOLDER, true),
        "moved": prefs.get("movedAt").is_some_and(|v| v.as_str().is_some_and(|s| !s.is_empty())),
        "keyPending": prefs.get("moveKeyPending") == Some(&Value::Bool(true)),
    }))
}

/// `{ from?: "safety" }`, strict.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PickInput {
    #[serde(default, deserialize_with = "optional")]
    from: Option<String>,
}

/// A text of the person's language (the pick dialog has no page to take it from).
fn text(ctx: &JobCtx, key: &str) -> Result<String, AppError> {
    let language = ctx.prefs()?.raw().get("language").and_then(Value::as_str).unwrap_or("en").to_owned();
    Ok(kb_i18n::Catalog::new(&language).t(key))
}

/// `transfer.movePick`: the file dialog for a Kasboek file (or a Finora one), starting in Kasboek's folder of safety copies when
/// asked with `from: "safety"` and when that folder is there. `null` when the person cancelled.
fn move_pick(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let input: PickInput = parse_input(input)?;
    if input.from.as_deref().is_some_and(|f| f != "safety") {
        return Err(AppError::invalid_input("Invalid from."));
    }
    refuse_when_locked(ctx)?;
    let start: Option<PathBuf> =
        input.from.and(ctx.legacy_dir()).map(|d| d.join(kb_legacy::SAFETY_FOLDER)).filter(|d| fs::metadata(d).is_ok_and(|m| m.is_dir()));
    let (title, label) = (text(ctx, "move.pickTitle")?, text(ctx, "move.filterName")?);
    let extensions = [kb_legacy::EXTENSION, TRANSFER_EXTENSION];
    match ctx.desktop().open_file_in(&title, &[(&label, &extensions)], start.as_deref()) {
        Some(file) => describe_for_move(ctx, &file),
        None => Ok(Value::Null),
    }
}

/// Reads the header of the picked file, whichever format it is in, and hands back a token for it. Nothing here is secret,
/// and nothing here is trusted: the date is shown only when it parses (and is written again from its value), the version of
/// the app that made the file is not sent at all.
fn describe_for_move(ctx: &JobCtx, file: &Path) -> Result<Value, AppError> {
    let (_, head) = open_checked(file)?;
    let (format, header): (Format, TransferHeader) = if head.bytes.starts_with(FINORA.magic) {
        let header = read_transfer_header(&head.bytes).map_err(|e| transfer::error_of(&e))?;
        if transfer::too_costly(&header) {
            return Err(refusal_error(&Refusal::TooCostly));
        }
        (Format::Finora, header)
    } else {
        let header = kb_legacy::read_header(&head.bytes).map_err(|r| refusal_error(&r))?;
        if header.schema_version > SCHEMA_VERSION {
            return Err(refusal_error(&Refusal::NewerFormat));
        }
        (Format::Legacy, header)
    };
    let (token, needs_new_password) = remember_pick(ctx, file, &head, format, &header)?;
    Ok(json!({
        "token": token,
        "format": format.name(),
        "fileName": file_name(file),
        "kind": header.kind,
        "createdAt": parse_iso(&header.created_at).map(iso),
        "mode": header.mode,
        "twoFactor": header.two_factor,
        "hasPassword": header.slots.password.is_some(),
        "needsNewPassword": needs_new_password,
    }))
}

/* ---------- The move ---------- */

/// `transfer.moveCancel`: stops the move that is running, as long as it has not started replacing the data. When it has, the
/// move goes on and ends with its result.
fn move_cancel(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    no_input(input)?;
    refuse_when_locked(ctx)?;
    let data_dir = ctx.with_core(|w| w.session().paths().data_dir.clone())?;
    ImportSlot::cancel_move(&data_dir);
    Ok(json!({ "ok": true }))
}

/// Tells the screens which step the move is at (`opening`, `checking`, `moving`).
fn progress(ctx: &JobCtx, step: &str) {
    ctx.emit(AppEvent::Other(json!({ "type": "transfer.moveProgress", "step": step })));
}

/// What the checks of the staged database give the page and the error codes of the move: a damaged or a newer database is
/// said in the words of the move, whichever way the check found it.
fn staged_error(e: AppError) -> AppError {
    match e.code.as_str() {
        "transfer.corrupt" | "db.bad_key" | "db.locked" => refusal_error(&Refusal::Damaged),
        "transfer.too_new" | "db.newer_schema" => refusal_error(&Refusal::NewerFormat),
        _ => e,
    }
}

/// The password this computer will have for the moved data, or `None` for a passwordless account (the device opens it).
///
/// - Opened with the password: that password, if it passes today's rules; else the new one, which the person is asked for
///   (`move.weak_password` when it is missing). A new one the person chose is always used.
/// - Opened with the recovery key: a password file needs a new password (`move.needs_new_password`); a passwordless file
///   gets the device when there is one, else a new password (`transfer.needs_new_password`, as in the import).
fn new_sign_in(contents: &TransferContents, input: &ImportInput, can_device: bool) -> Result<Option<Zeroizing<String>>, AppError> {
    let chosen = input.new_password.as_ref().filter(|p| !p.is_empty());
    match (contents.header.mode, contents.used_recovery) {
        (FileMode::Password, false) => {
            let old = input.password.as_ref().filter(|p| !p.is_empty()).ok_or_else(AppError::failed)?;
            match chosen {
                Some(new) => Ok(Some(new.clone())),
                None if check_password(old).ok => Ok(Some(old.clone())),
                None => Err(AppError::new(
                    "move.weak_password",
                    "The password of the old file doesn’t meet today’s requirements. Choose a new one.",
                )),
            }
        }
        (FileMode::Password, true) => chosen.cloned().map(Some).ok_or_else(|| {
            AppError::new("move.needs_new_password", "The recovery key opened this file. Choose a new password for this computer.")
        }),
        (FileMode::Device, _) if can_device => Ok(None),
        (FileMode::Device, _) => chosen.cloned().map(Some).ok_or_else(|| {
            AppError::new(
                "transfer.needs_new_password",
                "Windows Hello and Touch ID aren’t available here. Choose a password for this computer.",
            )
        }),
    }
}

/// `transfer.move`: one job from the picked Kasboek file to the moved data. Opens the file (one slot at a time, every slot
/// cost-checked first), checks the database inside on a staged copy, seals everything again under new keys, makes the safety
/// copy of what is here, and replaces the data. Nothing is written as a `.finora` file but that safety copy. After the data
/// is replaced nothing may fail the call: the audit entry, the preferences and the sync leftovers are best effort.
///
/// `{ token, password?, code?, recoveryKey?, newPassword? }` -> `{ status, reset, recoveryKey, counts, twoFactor }`.
fn move_from(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let input = ImportInput::parse(input)?;
    refuse_when_locked(ctx)?;
    let data_dir = ctx.with_core(|w| w.session().paths().data_dir.clone())?;
    let _only_one = ImportSlot::take(&data_dir, Some(ctx.cancel().clone()))?;
    progress(ctx, "opening");
    let bytes = read_picked(&input.token, &data_dir, Format::Legacy)?;
    let now_ms = ctx.with_core(|w| w.now_ms())?;
    // Every slot is cost-checked before any secret is used; a file of the newer format is refused before its password is asked.
    let header = kb_legacy::read_header(&bytes).map_err(|r| refusal_error(&r))?;
    if header.schema_version > SCHEMA_VERSION {
        return Err(refusal_error(&Refusal::NewerFormat));
    }
    let secret = match (&input.recovery_key, &input.password) {
        (Some(key), _) if !key.is_empty() => Secret::RecoveryKey(key),
        (_, password) => {
            Secret::Password { password: password.as_deref().map_or("", |p| p.as_str()), code: input.code.as_deref().map(String::as_str) }
        }
    };
    // The slow part (Argon2id) runs here, on the job thread, and not on the database worker.
    let mut contents = kb_legacy::open(&bytes, &secret, now_ms as f64 / 1000.0).map_err(|r| refusal_error(&r))?;
    drop(bytes);
    ctx.cancel().check()?;

    progress(ctx, "checking");
    let here = here(ctx)?;
    let Here { unlocked, assistant_off, can_device, cost, .. } = here;
    let password = new_sign_in(&contents, &input, can_device)?;
    let header_schema = contents.header.schema_version;
    let (staged, reset, counts) = stage_and_vet(
        &mut contents,
        &here.data_dir,
        assistant_off,
        false,
        |check| {
            // As it came, before any migration: its own schema is the one the header says.
            let schema = check.schema_version()?;
            if schema > SCHEMA_VERSION {
                return Err(refusal_error(&Refusal::NewerFormat));
            }
            if schema != header_schema {
                return Err(refusal_error(&Refusal::Damaged));
            }
            Ok(())
        },
        |check| {
            let counts = check.table_counts()?;
            let count = |table: &str| counts.iter().find(|(name, _)| name == table).map_or(0, |(_, n)| *n);
            Ok(json!({ "transactions": count("transactions"), "accounts": count("accounts") }))
        },
    )
    .map_err(staged_error)?;
    ctx.cancel().check()?;

    // Fresh keys, and nothing of the old vault but the database key and the 2FA secret. The 2FA step that was verified just now
    // stays, so the code that was just used can't be used again; a recovery key verifies no step, and whatever the file says
    // about one is not taken.
    let mut sealed = kb_legacy::reseal(&contents, password.as_ref().map(|p| p.as_str()), cost).map_err(|r| refusal_error(&r))?;
    sealed.vault.extra.clear();
    if let (Some(new), Some(old), false) = (sealed.vault.totp.as_mut(), contents.vault.totp.as_ref(), contents.used_recovery) {
        new.last_step = old.last_step;
    }
    let two_factor = contents.header.two_factor;
    let device = password.is_none().then(|| Zeroizing::new(base64_encode(&*sealed.master)));
    let next = AccountData {
        version: 2,
        mode: if password.is_some() { AuthMode::Password } else { AuthMode::Device },
        created_at: iso(now_ms),
        two_factor,
        slots: Slots { recovery: sealed.recovery_slot, password: sealed.password_slot, device },
        vault: Sealed { iv: String::new(), ct: String::new() },
        attempts: Attempts { failed: 0, last_failed_at: None },
        remember2fa: None,
        extra: Map::new(),
    };
    drop(contents);
    ctx.cancel().check()?;

    // Replacing data on this computer: keep a safety copy of what is here first.
    if unlocked {
        let dir = ctx.with_core(|w| w.session().paths().safety_dir.clone())?;
        crate::paths::create_private_dir(&dir).map_err(|_| AppError::failed())?;
        let name = format!("before-import-{}.{TRANSFER_EXTENSION}", stamp(now_ms, ctx.backups().zone()));
        write_transfer(ctx, &dir.join(name), TransferKind::Backup)?;
    }
    ctx.cancel().check()?;

    // From here on the cancel button does nothing: the last look at the flag is the one inside the replacement (which a lock
    // still trips, and a cancel that came just before this refuses).
    ImportSlot::no_more_cancel(&here.data_dir);
    progress(ctx, "moving");
    let own: Cancel = ctx.cancel().clone();
    let (master, vault) = (sealed.master, sealed.vault);
    let from = staged.0.clone();
    // When the data was replaced but the service could not open its own handle on it afterwards, the move has still happened:
    // the app is locked then, and the person unlocks with the password they have.
    let (replaced, _reopen_failed) = ctx.with_core(move |w| {
        let (replaced, reopen) = w.replace_database_keeping_result(&own, |session| {
            // Locked (or the job cancelled) since the checks above: the data must not be replaced behind the lock screen.
            if own.is_cancelled() || session.is_unlocked() != unlocked {
                return Err(kb_session::SessionError::new("job.cancelled", "The job was cancelled."));
            }
            // The sign-in was set just now, so it is not a recovery.
            session.replace_with_import(&from, next, master, vault, false)
        });
        if replaced.is_ok() && reopen.is_some() {
            w.settle_new_account();
        }
        (replaced, reopen)
    })?;
    replaced.map_err(session_error)?;

    // The data is moved. Nothing below may fail the call.
    clear_picked(&here.data_dir);
    let prefs = ctx.prefs();
    if let Ok(prefs) = prefs {
        prefs.set_key("movedAt", Some(Value::String(iso(now_ms))));
        prefs.set_key("moveKeyPending", Some(Value::Bool(true)));
    }
    let _ = audit(ctx, "transfer.move");
    // Whatever the file said, the sync place and the outbox of the book that was here are stale now.
    super::sync::service_for(&here.data_dir).forget_leftovers(&here.data_dir);
    // A reopen that failed has locked the app and cancelled this job, so the status cannot be asked: it is "locked" then.
    let status = ctx
        .with_core(|w| serde_json::to_value(w.session().status()))
        .ok()
        .and_then(Result::ok)
        .unwrap_or_else(|| json!({ "state": "locked" }));
    Ok(json!({
        "status": status,
        "reset": reset,
        "recoveryKey": sealed.recovery_key.as_str(),
        "counts": counts,
        "twoFactor": two_factor,
    }))
}

#[cfg(test)]
mod tests {
    use crate::{block_on, AppService, CoreOptions, CoreService, FakeDesktop};
    use kb_crypto::recovery::new_recovery_key;
    use kb_crypto::slot::{make_slot_with_ids, Argon2Cost, SlotKind};
    use kb_crypto::transfer::{encode_transfer_with_ids, AuthMode, TransferInput, TransferKind};
    use kb_db::{DbKey, OpenOptions, SqliteStore, Store};
    use kb_legacy::OLD_FORMAT;
    use kb_session::seal::FileSeal;
    use serde_json::json;
    use std::sync::Arc;

    const CHEAP: Argon2Cost = Argon2Cost { m: 64, t: 1, p: 1 };
    const OLD: &str = "Maple-Quartz-Lantern-71";

    /// A small Kasboek file (one account) made with an invented key.
    fn old_file(dir: &std::path::Path) -> std::path::PathBuf {
        let db = dir.join("old.db");
        let store = SqliteStore::open(&db, &DbKey::from_bytes(&[7; 32]), OpenOptions { migrate: true }).unwrap();
        store.execute_script("INSERT INTO accounts (name) VALUES ('Invented')").unwrap();
        drop(store);
        let db_file = std::fs::read(&db).unwrap();
        let master = [0x42; 32];
        let recovery = new_recovery_key();
        let vault = serde_json::from_str(&format!(r#"{{"dbKey":"{}"}}"#, "07".repeat(32))).unwrap();
        let bytes = encode_transfer_with_ids(
            &OLD_FORMAT,
            &TransferInput {
                kind: TransferKind::Export,
                created_at: "2026-01-02T03:04:05.678Z".into(),
                app_version: "0.22.2".into(),
                schema_version: kb_db::SCHEMA_VERSION,
                mode: AuthMode::Password,
                two_factor: false,
                password_slot: Some(make_slot_with_ids(&OLD_FORMAT, &master, OLD, SlotKind::Password, CHEAP).unwrap()),
                recovery_slot: make_slot_with_ids(&OLD_FORMAT, &master, &recovery, SlotKind::Recovery, CHEAP).unwrap(),
                master: &master,
                vault: &vault,
                db_file: &db_file,
            },
        )
        .unwrap();
        let file = dir.join("old-file");
        std::fs::write(&file, bytes).unwrap();
        file
    }

    #[test]
    fn a_move_that_replaced_the_data_is_a_success_even_when_the_service_cannot_open_the_new_database_itself() {
        let (data, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let file = old_file(out.path());
        let mut options = CoreOptions::new(data.path().to_path_buf());
        options.seal = Box::new(FileSeal::new([3; 32]));
        options.cost = Some(CHEAP);
        options.desktop = Arc::new(FakeDesktop::new(vec![Some(file)]));
        let service = CoreService::open(options).unwrap();
        let call = |op: &str, input: serde_json::Value| block_on(service.invoke(op, input));
        call("auth.setup", json!({ "mode": "password", "password": "Tulip-Harbour-Lantern-48" })).unwrap();
        let token = call("transfer.movePick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
        crate::ops::FAIL_REOPEN.lock().unwrap().push(data.path().to_path_buf());
        let done = call("transfer.move", json!({ "token": token, "password": OLD })).unwrap();
        assert_eq!(done["status"]["state"], "locked");
        assert_eq!(done["recoveryKey"].as_str().unwrap().split('-').count(), 8);
        assert_eq!(done["counts"]["accounts"], 1);
        // The preferences say it happened, and the new password opens the moved data.
        let prefs: serde_json::Value = serde_json::from_slice(&std::fs::read(data.path().join("prefs.json")).unwrap()).unwrap();
        assert_eq!((prefs["movedAt"].is_string(), &prefs["moveKeyPending"]), (true, &json!(true)));
        assert_eq!(call("auth.unlock", json!({ "password": OLD })).unwrap()["state"], "unlocked");
        assert_eq!(call("accounts.list", json!({})).unwrap()[0]["name"], "Invented");
    }
}
