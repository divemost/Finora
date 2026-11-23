//! MCP setup: adding Finora to Claude Desktop's config file and to Claude Code (src/core/mcp-config.ts,
//! src/main/mcp/setup.ts). The bridge that serves the helper program is another batch (M2).
mod config;
mod exec;
mod jsjson;
mod setup;

pub use config::{
    claude_desktop_config_paths, code_entry_state, desktop_entry_state, is_claude_desktop_process, with_finora, without_finora, EntryState,
    McpError, ServerEntry,
};
pub use exec::{Exec, ExecCall, ExecOutput, FakeExec, NoExec, Spawned, SystemExec};
pub use setup::{helper_path, Changed, CodeStatus, DesktopStatus, McpEnv, McpSetup, SetupStatus};
