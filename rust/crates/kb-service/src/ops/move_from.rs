//! Finora's own operations of the move from Kasboek: `transfer.moveStatus`, `transfer.movePick`, `transfer.move` and
//! `transfer.moveCancel`. They are outside the contract (see `ops/report.rs` for the other own operations): the assistant and
//! the system are refused them, the lock gate of the service does not run for them, and each one refuses on the lock screen
//! itself, except `transfer.moveStatus`, which the lock screen asks.
//!
//! Kasboek's data folder is only ever stat-ed (is there an account file, is there a folder of its safety copies). A file is
//! read only after the person picked it, and what the page learns of it before the password is typed is a few typed values
//! of its header, which nothing vouches for yet: no free text, no version, no path.
use super::transfer::{self, file_name, no_input, open_checked, refuse_when_locked, remember_pick, Format};
use crate::jobs::{JobCtx, ServiceTable};
use crate::AppError;
use kb_core::input::{optional, parse_input};
use kb_crypto::format::FINORA;
use kb_crypto::transfer::{read_transfer_header, TransferHeader, TRANSFER_EXTENSION};
use kb_db::SCHEMA_VERSION;
use kb_legacy::Refusal;
use kb_session::time::{iso, parse_iso};
use serde::Deserialize;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

/// The operations of this file.
pub(super) const OWN_OPS: [&str; 2] = ["transfer.moveStatus", "transfer.movePick"];

pub(super) fn register(table: &mut ServiceTable) {
    table.add("transfer.moveStatus", move_status).add("transfer.movePick", move_pick);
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
fn describe_for_move(ctx: &JobCtx, file: &std::path::Path) -> Result<Value, AppError> {
    let (_, head) = open_checked(file)?;
    let (format, header): (Format, TransferHeader) = if head.bytes.starts_with(FINORA.magic) {
        (Format::Finora, read_transfer_header(&head.bytes).map_err(|e| transfer::error_of(&e))?)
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
