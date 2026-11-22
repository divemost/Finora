//! Service operations: mcp.setupStatus, mcp.desktopRunning, mcp.desktopAdd/desktopRemove, mcp.codeAdd/codeRemove (src/main/ipc.ts,
//! src/main/mcp/setup.ts; the work is in `kb-mcp`). One-click setup of Claude Desktop and Claude Code on a button press. They
//! change files and run programs outside Kasboek, so they are the person's alone (`assistant: false`, and a service operation
//! is never run for another asker). Nothing secret goes anywhere: Claude is told the helper's path and the data folder.
use crate::jobs::{JobCtx, ServiceTable};
use crate::AppError;
use kb_core::backup_tiers::stamp;
use kb_core::input::{parse_input, Empty};
use kb_mcp::{Changed, McpError};
use serde_json::{json, Value};
use std::path::Path;

pub(super) fn register(table: &mut ServiceTable) {
    table.add("mcp.setupStatus", setup_status);
    table.add("mcp.desktopRunning", desktop_running);
    table.add("mcp.desktopAdd", desktop_add);
    table.add("mcp.desktopRemove", desktop_remove);
    table.add("mcp.codeAdd", code_add);
    table.add("mcp.codeRemove", code_remove);
}

fn error(e: McpError) -> AppError {
    AppError::new(e.code, e.message)
}

fn text(path: &Path) -> Value {
    json!(path.to_string_lossy())
}

/// The stamp of the backup file's name, from the clock of the service on the local time of the computer.
fn now_stamp(ctx: &JobCtx) -> Result<String, AppError> {
    Ok(stamp(ctx.with_core(|w| w.now_ms())?, ctx.backups().zone()))
}

fn changed(c: Changed) -> Value {
    json!({ "path": text(&c.path), "backup": c.backup.as_deref().map(text) })
}

fn setup_status(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    let s = ctx.mcp()?.status();
    Ok(json!({
        "entry": { "command": s.entry.command, "args": s.entry.args },
        "helperFound": s.helper_found,
        "desktop": s.desktop.map(|d| json!({ "configPath": text(&d.config_path), "state": d.state.as_str() })),
        "code": s.code.map(|c| json!({ "path": text(&c.path), "state": c.state.as_str() })),
        "devBuild": s.dev_build,
        // Why the connection for Claude apps could not start; the bridge (mcp.clients/respond) reports it once it exists.
        "bridgeError": null,
    }))
}

fn desktop_running(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    Ok(json!({ "running": ctx.mcp()?.claude_desktop_running() }))
}

fn desktop_add(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    ctx.cancel().check()?;
    ctx.mcp()?.add_to_desktop(&now_stamp(ctx)?).map(changed).map_err(error)
}

fn desktop_remove(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    ctx.cancel().check()?;
    ctx.mcp()?.remove_from_desktop(&now_stamp(ctx)?).map(changed).map_err(error)
}

fn code_add(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    ctx.cancel().check()?;
    ctx.mcp()?.add_to_code().map_err(error)?;
    Ok(json!({ "ok": true }))
}

fn code_remove(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    parse_input::<Empty>(input)?;
    ctx.cancel().check()?;
    ctx.mcp()?.remove_from_code().map_err(error)?;
    Ok(json!({ "ok": true }))
}
