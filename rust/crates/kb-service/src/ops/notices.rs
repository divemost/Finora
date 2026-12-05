//! Finora's own operations for new warnings: `notices.state`, `notices.setEnabled` and `notices.markSeen`. They are not in the
//! contract of the Electron app (the contract test and `kb_core::table::OPS` do not know them), so the assistant's tools and the
//! MCP server never offer them and the service refuses them to anyone but the person (`op.denied`).
//!
//! What they keep is two rows of the encrypted `settings` table that `settings.get` does not return (they are no setting of the
//! contract): `warningNotices` (the switch, on when there is no row) and `seenWarnings` (the keys of the warnings the person has
//! seen; they show which budget is over). Neither is a change of the data: nothing here tells the screens `data.changed`, starts a
//! backup, tells sync or writes an audit row. An import or a sync join drops `seenWarnings` (`reset_imported_settings`).
use crate::jobs::{JobCtx, ServiceTable};
use crate::AppError;
use kb_core::alerts::{list_alerts, prune_seen};
use kb_core::input::{optional, parse_input, Empty, LenVec, Plain};
use kb_db::{Queries, Store};
use serde::Deserialize;
use serde_json::{json, Value};

/// The operations of this file, outside the contract.
pub(crate) const OWN_OPS: [&str; 3] = ["notices.state", "notices.setEnabled", "notices.markSeen"];

/// How many seen keys are kept; when more come, the oldest are dropped (a warning that is shown again is a small price).
pub(crate) const SEEN_MAX: usize = 200;
/// The longest key of a warning that is accepted.
const KEY_MAX: usize = 200;

const ENABLED_ROW: &str = "warningNotices";
const SEEN_ROW: &str = "seenWarnings";

pub(super) fn register(table: &mut ServiceTable) {
    table.add("notices.state", state).add("notices.setEnabled", set_enabled).add("notices.markSeen", mark_seen);
}

fn read_enabled(db: &impl Store) -> Result<bool, AppError> {
    Ok(db.setting_get(ENABLED_ROW)?.and_then(|v| serde_json::from_str::<bool>(&v).ok()).unwrap_or(true))
}

fn read_seen(db: &impl Store) -> Result<Vec<String>, AppError> {
    let rows = db.setting_get(SEEN_ROW)?.and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok());
    Ok(rows.unwrap_or_default())
}

fn write_seen(db: &impl Store, seen: &[String]) -> Result<(), AppError> {
    Ok(db.setting_set(SEEN_ROW, &json!(seen).to_string())?)
}

/// The keys of the warnings there are now.
fn current_keys(core: &kb_core::Core<kb_db::SqliteStore>) -> Result<Vec<String>, AppError> {
    Ok(list_alerts(core, &core.today())?.iter().filter_map(|a| a["key"].as_str().map(str::to_owned)).collect())
}

/// The newest `SEEN_MAX` of `keys`; whether any older ones were dropped.
fn capped(mut keys: Vec<String>) -> (Vec<String>, bool) {
    let cut = keys.len().saturating_sub(SEEN_MAX);
    keys.drain(..cut);
    (keys, cut > 0)
}

/// `{}` -> `{ enabled, seen }`: the switch and the seen keys that are still current (the others are forgotten, as long as the
/// switch is on).
fn state(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    ctx.with_core(|w| {
        let db = w.core().db()?;
        let (enabled, seen) = (read_enabled(db)?, read_seen(db)?);
        if !enabled {
            return Ok(json!({ "enabled": false, "seen": seen }));
        }
        let kept = prune_seen(&seen, &current_keys(w.core())?);
        if kept != seen {
            write_seen(db, &kept)?;
        }
        Ok(json!({ "enabled": true, "seen": kept }))
    })?
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnabledIn {
    #[serde(default, deserialize_with = "optional")]
    enabled: Option<bool>,
}

/// `{ enabled }` -> `{ enabled }`.
fn set_enabled(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let Some(enabled) = parse_input::<EnabledIn>(input)?.enabled else { return Err(AppError::invalid_input("Invalid enabled.")) };
    ctx.with_core(move |w| Ok::<_, AppError>(w.core().db()?.setting_set(ENABLED_ROW, &enabled.to_string())?))??;
    Ok(json!({ "enabled": enabled }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkIn {
    keys: LenVec<Plain<KEY_MAX>, 0, SEEN_MAX>,
}

/// `{ keys }` -> `{ seen }`: these warnings were seen. Only keys of warnings there are now are kept; when there are more than
/// `SEEN_MAX`, the oldest go (and the log says so).
fn mark_seen(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let keys: Vec<String> = parse_input::<MarkIn>(input)?.keys.0.into_iter().map(|k| k.0).collect();
    ctx.with_core(move |w| {
        let db = w.core().db()?;
        let current = current_keys(w.core())?;
        let all: Vec<String> = read_seen(db)?.into_iter().chain(keys).collect();
        let (kept, cut) = capped(prune_seen(&all, &current));
        if cut {
            eprintln!("[notices] more than {SEEN_MAX} seen warnings: the oldest were dropped");
        }
        write_seen(db, &kept)?;
        Ok(json!({ "seen": kept }))
    })?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keys(n: usize) -> Vec<String> {
        (0..n).map(|i| format!("budget:2026-11:{i}:over")).collect()
    }

    #[test]
    fn the_oldest_keys_go_when_there_are_too_many() {
        let (kept, cut) = capped(keys(SEEN_MAX));
        assert_eq!((kept.len(), cut), (SEEN_MAX, false));
        let (kept, cut) = capped(keys(SEEN_MAX + 3));
        assert!(cut);
        assert_eq!((kept.len(), kept[0].as_str()), (SEEN_MAX, "budget:2026-11:3:over"));
    }
}
