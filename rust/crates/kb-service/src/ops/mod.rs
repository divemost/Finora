//! The service operations: the desktop operations of src/main/ipc.ts (dialogs, files, network, child processes, background
//! jobs). Each area file registers its operations in `register(&mut ServiceTable)`, the way `kb-session` registers the auth
//! operations; `table()` calls them all. A batch (docs/rust-port-plan.md section 11) fills in its own area file only.
use crate::jobs::ServiceTable;
use std::sync::LazyLock;

mod ai_jobs;
mod assistant;
mod assistant_chat;
mod assistant_describe;
mod backup;
mod ecb;
mod export;
mod mcp_bridge;
mod mcp_setup;
mod move_from;
mod notices;
mod pdf;
mod report;
mod report_pdf;
mod sync;
mod transfer;
mod update;

pub use backup::OsZone;
pub(crate) use backup::{run_auto_backup_if_due, run_auto_backup_sync};
pub(crate) use pdf::PdfReader;
pub(crate) use sync::run_round as run_sync_round;
pub(crate) use transfer::clear_picked;
pub(crate) use update::UpdateState;

/// Every service operation of the app.
pub fn table() -> ServiceTable {
    let mut table = ServiceTable::new();
    ai_jobs::register(&mut table);
    assistant::register(&mut table);
    assistant_chat::register(&mut table);
    backup::register(&mut table);
    ecb::register(&mut table);
    export::register(&mut table);
    mcp_bridge::register(&mut table);
    mcp_setup::register(&mut table);
    move_from::register(&mut table);
    notices::register(&mut table);
    pdf::register(&mut table);
    report::register(&mut table);
    report_pdf::register(&mut table);
    sync::register(&mut table);
    transfer::register(&mut table);
    update::register(&mut table);
    table
}

/// The operations the service answers itself, without kb-core: `app.*` (answered ahead of the session in `core_service.rs`)
/// and the registered ones of the contract. The contract test counts them together with the kb-core and `auth.*` operations;
/// Finora's own operations (`outside_contract`) are not in the contract and so not here.
pub static SERVICE_OPS: LazyLock<Vec<&'static str>> = LazyLock::new(|| {
    ["app.info", "app.ready", "app.milestone", "app.restart"].into_iter().chain(table().names().filter(|n| !outside_contract(n))).collect()
});

/// Whether `op` is one of Finora's own operations, which are outside the contract. The service does not refuse them on the
/// lock screen itself: each one decides, because the error screens and the lock screen need some of them.
pub(crate) fn is_own(op: &str) -> bool {
    report::OWN_OPS.contains(&op) || move_from::OWN_OPS.contains(&op)
}

/// Whether `op` is outside the contract: Finora's own operations that work on the lock screen too (`is_own`: the report and log, the move) the new warnings and the update logs, which
/// need the unlocked data.
pub(crate) fn outside_contract(op: &str) -> bool {
    is_own(op) || notices::OWN_OPS.contains(&op) || update::OWN_OPS.contains(&op)
}

/// Test hook: the data folders where the core's handle must fail to open on the replaced database (once per folder).
#[cfg(test)]
pub(crate) static FAIL_REOPEN: std::sync::Mutex<Vec<std::path::PathBuf>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn fail_reopen_in(dir: &std::path::Path) -> bool {
    let mut dirs = FAIL_REOPEN.lock().unwrap_or_else(|e| e.into_inner());
    let before = dirs.len();
    dirs.retain(|d| d != dir);
    dirs.len() != before
}
