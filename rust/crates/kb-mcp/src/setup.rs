//! One-click MCP setup: adds Kasboek to Claude Desktop's config file, or to Claude Code through its own `claude mcp` command
//! (src/main/mcp/setup.ts). Only on a button press; the config file is backed up before it changes and replaced in one step.
use crate::config::{
    claude_desktop_config_paths, code_entry_state, desktop_entry_state, is_claude_desktop_process, with_kasboek, without_kasboek,
    EntryState, McpError, ServerEntry,
};
use crate::exec::{Exec, NoExec, SystemExec};
use std::collections::HashMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// The variables of the environment the setup looks at; everything else is not its business.
const VARS: [&str; 4] = ["APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME", "PATH"];

/// Where the helper program `kasboek-mcp` (built from tools/kasboek-mcp) lives. Installed next to the app, in the resources
/// folder of the installation the same way the Electron app has it (electron-builder.yml `extraResources`):
/// `%LOCALAPPDATA%\Programs\Kasboek\resources\kasboek-mcp.exe` on Windows, `Kasboek.app/Contents/Resources/kasboek-mcp` on macOS,
/// `/opt/Kasboek/resources/kasboek-mcp` for the deb. The installers put the helper there, relative to the app's own executable.
pub fn helper_path() -> PathBuf {
    let name = if cfg!(windows) { "kasboek-mcp.exe" } else { "kasboek-mcp" };
    let exe = std::env::current_exe().ok();
    let dir = exe.as_deref().and_then(Path::parent).unwrap_or(Path::new("."));
    if cfg!(target_os = "macos") {
        dir.join("..").join("Resources").join(name)
    } else {
        dir.join("resources").join(name)
    }
}

/// What the setup knows of the computer. [`McpEnv::real`] is this computer; tests and scenarios give their own, so that no
/// file outside a temporary folder is ever read or written.
#[derive(Debug, Clone)]
pub struct McpEnv {
    /// `std::env::consts::OS`: "windows", "macos" or "linux".
    pub os: &'static str,
    pub home: PathBuf,
    /// `APPDATA`, `LOCALAPPDATA`, `XDG_CONFIG_HOME` and `PATH`.
    pub vars: HashMap<String, OsString>,
    /// The helper program (`helper_path()` for the real one).
    pub helper: PathBuf,
    /// A development build: the helper may be missing, and the screen says so.
    pub dev_build: bool,
}

impl McpEnv {
    pub fn real() -> Self {
        let vars = VARS.iter().filter_map(|name| std::env::var_os(name).map(|v| ((*name).to_owned(), v))).collect();
        let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from).unwrap_or_default();
        Self { os: std::env::consts::OS, home, vars, helper: helper_path(), dev_build: cfg!(debug_assertions) }
    }

    /// A computer that is `dir`: home, no variables, a helper that is not there. For tests and for a service whose app did not
    /// give its own.
    pub fn isolated(dir: &Path) -> Self {
        Self { os: std::env::consts::OS, home: dir.join("home"), vars: HashMap::new(), helper: dir.join("kasboek-mcp"), dev_build: false }
    }

    fn var(&self, name: &str) -> Option<OsString> {
        self.vars.get(name).cloned()
    }
}

/// The result of adding to or removing from Claude Desktop: the file Claude reads, and the copy made of it before.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Changed {
    pub path: PathBuf,
    pub backup: Option<PathBuf>,
}

pub struct DesktopStatus {
    pub config_path: PathBuf,
    pub state: EntryState,
}

pub struct CodeStatus {
    pub path: PathBuf,
    pub state: EntryState,
}

pub struct SetupStatus {
    pub entry: ServerEntry,
    pub helper_found: bool,
    pub desktop: Option<DesktopStatus>,
    pub code: Option<CodeStatus>,
    pub dev_build: bool,
}

/// The setup of one installation: its computer, how to run programs and its data folder (which Claude is told to open).
pub struct McpSetup {
    env: McpEnv,
    exec: Arc<dyn Exec>,
    data_dir: PathBuf,
}

/// The text of the lowercase `claude` command is at most this many UTF-16 units long (`slice(0, 4000)` of the TypeScript).
const OUTPUT_LIMIT: usize = 4000;

fn lossy(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// `.slice(0, 4000)` of a JavaScript string, which counts UTF-16 units.
fn slice_units(text: &str) -> String {
    let mut units = 0;
    text.chars()
        .take_while(|c| {
            units += c.len_utf16();
            units <= OUTPUT_LIMIT
        })
        .collect()
}

impl McpSetup {
    pub fn new(env: McpEnv, exec: Arc<dyn Exec>, data_dir: PathBuf) -> Self {
        Self { env, exec, data_dir }
    }

    /// This computer and the real programs.
    pub fn real(data_dir: PathBuf) -> Self {
        Self::new(McpEnv::real(), Arc::new(SystemExec), data_dir)
    }

    /// A computer inside `data_dir` that runs nothing (see [`McpEnv::isolated`]).
    pub fn isolated(data_dir: PathBuf) -> Self {
        Self::new(McpEnv::isolated(&data_dir), Arc::new(NoExec), data_dir)
    }

    /// This computer (`os`, the helper program, whether this is a development build).
    pub fn env(&self) -> &McpEnv {
        &self.env
    }

    /// How programs are run on this computer.
    pub fn exec(&self) -> &dyn Exec {
        &*self.exec
    }

    /// What Claude is told to start: the helper and `--data-dir`.
    pub fn server_entry(&self) -> ServerEntry {
        ServerEntry { command: lossy(&self.env.helper), args: vec!["--data-dir".into(), lossy(&self.data_dir)] }
    }

    /// Claude Desktop's config files; the first is the one it reads (see `config::claude_desktop_config_paths`).
    pub fn desktop_config_paths(&self) -> Vec<PathBuf> {
        claude_desktop_config_paths(self.env.os, |name| self.env.var(name), &self.env.home)
    }

    /* ---------- Claude Desktop ---------- */

    /// `None` when there is no file; a file that cannot be read is an error.
    fn read_config(path: &Path) -> Result<Option<String>, McpError> {
        if !path.exists() {
            return Ok(None);
        }
        let bytes = std::fs::read(path).map_err(|_| McpError::new("op.failed", "Something went wrong. Details are in the log."))?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// Writes `next` to `path` in one step, after copying the old file to `<path>.before-kasboek-<stamp>`. A copy of the same
    /// second is kept, not replaced: it holds the older state.
    fn write_config(path: &Path, next: &str, stamp: &str) -> Result<Option<PathBuf>, McpError> {
        let failed = |_: std::io::Error| McpError::new("op.failed", "Something went wrong. Details are in the log.");
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(failed)?;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let sibling = |suffix: String| path.with_file_name(format!("{name}{suffix}"));
        let mut backup = None;
        if path.exists() {
            let copy = sibling(format!(".before-kasboek-{stamp}"));
            if !copy.exists() {
                std::fs::copy(path, &copy).map_err(failed)?;
            }
            backup = Some(copy);
        }
        let tmp = sibling(".kasboek-tmp".into());
        let _ = std::fs::remove_file(&tmp);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        let mut file = options.open(&tmp).map_err(failed)?;
        let written = std::io::Write::write_all(&mut file, next.as_bytes()).and_then(|()| file.sync_all());
        drop(file);
        // The file keeps the permissions it had: it may hold other servers' settings.
        let kept = written.and_then(|()| match std::fs::metadata(path) {
            Ok(meta) => std::fs::set_permissions(&tmp, meta.permissions()),
            Err(_) => Ok(()),
        });
        kept.and_then(|()| std::fs::rename(&tmp, path)).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            failed(e)
        })?;
        Ok(backup)
    }

    pub fn add_to_desktop(&self, stamp: &str) -> Result<Changed, McpError> {
        let all = self.desktop_config_paths();
        let Some(first) = all.first().cloned() else {
            return Err(McpError::new("mcp.no_desktop", "Claude Desktop isn’t available on this system."));
        };
        let entry = self.server_entry();
        // Check every file first, so a broken one stops the change before anything is written.
        let updates: Vec<(PathBuf, String)> = all
            .iter()
            .map(|path| Ok((path.clone(), with_kasboek(Self::read_config(path)?.as_deref(), &entry)?)))
            .collect::<Result<_, McpError>>()?;
        let mut backup = None;
        for (i, (path, next)) in updates.iter().enumerate() {
            let b = Self::write_config(path, next, stamp)?;
            if i == 0 {
                backup = b;
            }
        }
        Ok(Changed { path: first, backup })
    }

    pub fn remove_from_desktop(&self, stamp: &str) -> Result<Changed, McpError> {
        let all: Vec<PathBuf> = self.desktop_config_paths().into_iter().filter(|p| p.exists()).collect();
        let Some(first) = all.first().cloned() else {
            return Err(McpError::new("mcp.no_desktop", "Kasboek isn’t in Claude Desktop’s config."));
        };
        let mut backup = None;
        for (i, path) in all.iter().enumerate() {
            let b = Self::write_config(path, &without_kasboek(Self::read_config(path)?.as_deref())?, stamp)?;
            if i == 0 {
                backup = b;
            }
        }
        Ok(Changed { path: first, backup })
    }

    /// Whether Claude Desktop is running. It keeps its settings in memory and writes the whole file back when it quits, which
    /// would undo Kasboek's change; so it has to be closed first. Linux has no Claude Desktop.
    pub fn claude_desktop_running(&self) -> bool {
        match self.env.os {
            "windows" => {
                let script = "Get-Process -Name claude -ErrorAction SilentlyContinue | ForEach-Object { \"P:\" + $_.Path }";
                let args = ["-NoProfile", "-NonInteractive", "-Command", script].map(String::from);
                let r = self.exec.run(Path::new("powershell.exe"), &args, Duration::from_secs(8));
                r.stdout
                    .lines()
                    .filter_map(|l| l.strip_prefix("P:"))
                    .map(|p| Some(p.trim()).filter(|p| !p.is_empty()))
                    .any(is_claude_desktop_process)
            }
            // The app's process is "Claude"; Claude Code's command is lowercase "claude".
            "macos" => self.exec.run(Path::new("pgrep"), &["-x".into(), "Claude".into()], Duration::from_secs(8)).ok,
            _ => false,
        }
    }

    /* ---------- Claude Code ---------- */

    /// Finds the `claude` command. Apps started from the Dock/Start menu often have a short PATH, so common locations are tried too.
    pub fn find_claude_code(&self) -> Option<PathBuf> {
        let windows = self.env.os == "windows";
        let names: &[&str] = if windows { &["claude.exe", "claude.cmd"] } else { &["claude"] };
        let home = &self.env.home;
        let mut dirs: Vec<PathBuf> = self.env.var("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
        dirs.extend([
            home.join(".local").join("bin"),
            home.join(".claude").join("local"),
            home.join(".npm-global").join("bin"),
            "/opt/homebrew/bin".into(),
            "/usr/local/bin".into(),
        ]);
        if windows {
            dirs.push(PathBuf::from(self.env.var("APPDATA").unwrap_or_default()).join("npm"));
            dirs.push(home.join(".local").join("bin"));
        }
        dirs.retain(|d| !d.as_os_str().is_empty());
        dirs.iter().flat_map(|d| names.iter().map(move |n| d.join(n))).find(|p| p.exists())
    }

    /// Runs `claude` with `args`: the output is what it printed, trimmed and cut at 4000 characters.
    fn run_claude(&self, exe: &Path, args: &[String]) -> (bool, String) {
        let r = self.exec.run(exe, args, Duration::from_secs(30));
        (r.ok, slice_units(format!("{}{}", r.stdout, r.stderr).trim()))
    }

    fn code_state(&self, exe: &Path) -> EntryState {
        let (ok, out) = self.run_claude(exe, &["mcp".into(), "get".into(), "kasboek".into()]);
        code_entry_state(ok, &out, &self.server_entry())
    }

    fn remove_args() -> Vec<String> {
        ["mcp", "remove", "--scope", "user", "kasboek"].map(String::from).to_vec()
    }

    pub fn add_to_code(&self) -> Result<(), McpError> {
        let Some(exe) = self.find_claude_code() else {
            return Err(McpError::new("mcp.no_code", "Claude Code wasn’t found on this computer. Use the command shown below instead."));
        };
        let entry = self.server_entry();
        // An older entry goes first; it is fine when there was none.
        self.run_claude(&exe, &Self::remove_args());
        let mut args: Vec<String> = ["mcp", "add", "--scope", "user", "kasboek", "--"].map(String::from).to_vec();
        args.push(entry.command);
        args.extend(entry.args);
        let (ok, out) = self.run_claude(&exe, &args);
        if ok {
            Ok(())
        } else {
            let why = if out.is_empty() { "unknown error" } else { &out };
            Err(McpError::new("mcp.code_failed", format!("Claude Code couldn’t add Kasboek: {why}")))
        }
    }

    pub fn remove_from_code(&self) -> Result<(), McpError> {
        let Some(exe) = self.find_claude_code() else {
            return Err(McpError::new("mcp.no_code", "Claude Code wasn’t found on this computer."));
        };
        let (ok, out) = self.run_claude(&exe, &Self::remove_args());
        if ok {
            Ok(())
        } else {
            let why = if out.is_empty() { "unknown error" } else { &out };
            Err(McpError::new("mcp.code_failed", format!("Claude Code couldn’t remove Kasboek: {why}")))
        }
    }

    pub fn status(&self) -> SetupStatus {
        let entry = self.server_entry();
        let desktop = self.desktop_config_paths().into_iter().next().map(|config_path| {
            let text = Self::read_config(&config_path).ok().flatten();
            DesktopStatus { state: desktop_entry_state(text.as_deref(), &entry), config_path }
        });
        let code = self.find_claude_code().map(|path| CodeStatus { state: self.code_state(&path), path });
        SetupStatus { helper_found: self.env.helper.exists(), entry, desktop, code, dev_build: self.env.dev_build }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::{ExecCall, ExecOutput, FakeExec};

    struct Computer {
        dir: tempfile::TempDir,
        exec: Arc<FakeExec>,
        setup: McpSetup,
    }

    fn computer(os: &'static str, answers: Vec<ExecOutput>) -> Computer {
        let dir = tempfile::tempdir().unwrap();
        let env = McpEnv {
            os,
            home: dir.path().join("home"),
            vars: HashMap::new(),
            helper: dir.path().join("resources").join("kasboek-mcp"),
            dev_build: false,
        };
        let exec = Arc::new(FakeExec::new(answers));
        let setup = McpSetup::new(env, exec.clone(), dir.path().join("data"));
        Computer { dir, exec, setup }
    }

    fn said(ok: bool, out: &str) -> ExecOutput {
        ExecOutput { ok, stdout: out.into(), stderr: String::new() }
    }

    impl Computer {
        fn config(&self) -> PathBuf {
            self.dir.path().join("home").join(".config").join("Claude").join("claude_desktop_config.json")
        }

        fn write_config(&self, text: &str) {
            std::fs::create_dir_all(self.config().parent().unwrap()).unwrap();
            std::fs::write(self.config(), text).unwrap();
        }

        fn install_claude_code(&self) -> PathBuf {
            let exe = self.dir.path().join("home").join(".local").join("bin").join("claude");
            std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
            std::fs::write(&exe, "").unwrap();
            exe
        }
    }

    #[test]
    fn the_entry_names_the_helper_and_the_data_folder() {
        let c = computer("linux", vec![]);
        let entry = c.setup.server_entry();
        assert_eq!(entry.command, c.dir.path().join("resources").join("kasboek-mcp").to_string_lossy());
        assert_eq!(entry.args, ["--data-dir".to_owned(), c.dir.path().join("data").to_string_lossy().into_owned()]);
    }

    #[test]
    fn without_a_claude_folder_there_is_no_desktop_to_change() {
        let c = computer("linux", vec![]);
        assert_eq!(c.setup.add_to_desktop("s").unwrap_err().code, "mcp.no_desktop");
        assert_eq!(c.setup.remove_from_desktop("s").unwrap_err().code, "mcp.no_desktop");
        assert!(c.setup.status().desktop.is_none());
    }

    #[test]
    fn adding_creates_the_file_and_then_backs_up_what_was_there() {
        let c = computer("linux", vec![]);
        std::fs::create_dir_all(c.config().parent().unwrap()).unwrap();
        let first = c.setup.add_to_desktop("2026-11-14_100000").unwrap();
        assert_eq!((first.path.clone(), first.backup), (c.config(), None));
        c.write_config(&(std::fs::read_to_string(c.config()).unwrap().replacen("{", "{\n  \"theme\": \"dark\",", 1)));
        let second = c.setup.add_to_desktop("2026-11-14_100001").unwrap();
        let backup = second.backup.unwrap();
        assert_eq!(backup.file_name().unwrap(), "claude_desktop_config.json.before-kasboek-2026-11-14_100001");
        assert!(std::fs::read_to_string(backup).unwrap().contains("\"theme\""));
        let now = std::fs::read_to_string(c.config()).unwrap();
        assert!(now.contains("\"theme\": \"dark\"") && now.ends_with("}\n"));
        assert!(!c.config().with_file_name("claude_desktop_config.json.kasboek-tmp").exists());
        // Nothing but the helper and the data folder is written for Kasboek.
        let config: serde_json::Value = serde_json::from_str(&now).unwrap();
        assert_eq!(config["mcpServers"]["kasboek"], c.setup.server_entry().to_value());
    }

    #[test]
    fn a_backup_of_the_same_second_keeps_the_older_state() {
        let c = computer("linux", vec![]);
        c.write_config("{\"original\":true}");
        c.setup.add_to_desktop("same").unwrap();
        let again = c.setup.add_to_desktop("same").unwrap();
        assert_eq!(std::fs::read_to_string(again.backup.unwrap()).unwrap(), "{\"original\":true}");
    }

    #[test]
    fn a_broken_config_is_left_alone() {
        let c = computer("linux", vec![]);
        c.write_config("{ not json");
        assert_eq!(c.setup.add_to_desktop("s").unwrap_err().code, "mcp.config_invalid");
        assert_eq!(c.setup.remove_from_desktop("s").unwrap_err().code, "mcp.config_invalid");
        assert_eq!(std::fs::read_to_string(c.config()).unwrap(), "{ not json");
        let siblings = std::fs::read_dir(c.config().parent().unwrap()).unwrap().count();
        assert_eq!(siblings, 1, "no backup or temporary file is left");
    }

    #[test]
    fn removing_takes_only_kasboek_out() {
        let c = computer("linux", vec![]);
        c.write_config("{\"mcpServers\":{\"a\":{\"command\":\"x\"}},\"theme\":\"dark\"}");
        c.setup.add_to_desktop("s1").unwrap();
        c.setup.remove_from_desktop("s2").unwrap();
        assert_eq!(
            std::fs::read_to_string(c.config()).unwrap(),
            "{\n  \"mcpServers\": {\n    \"a\": {\n      \"command\": \"x\"\n    }\n  },\n  \"theme\": \"dark\"\n}\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_config_keeps_its_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let c = computer("linux", vec![]);
        c.write_config("{}");
        std::fs::set_permissions(c.config(), std::fs::Permissions::from_mode(0o600)).unwrap();
        c.setup.add_to_desktop("s").unwrap();
        assert_eq!(std::fs::metadata(c.config()).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn the_status_tells_a_missing_helper_and_an_entry_of_another_installation() {
        let c = computer("linux", vec![]);
        c.write_config("{\"mcpServers\":{\"kasboek\":{\"command\":\"/elsewhere/kasboek-mcp\",\"args\":[]}}}");
        let s = c.setup.status();
        assert!(!s.helper_found);
        assert_eq!(s.desktop.unwrap().state, EntryState::Outdated);
        assert!(s.code.is_none());
        std::fs::create_dir_all(c.dir.path().join("resources")).unwrap();
        std::fs::write(c.dir.path().join("resources").join("kasboek-mcp"), "").unwrap();
        c.setup.add_to_desktop("s").unwrap();
        let s = c.setup.status();
        assert!(s.helper_found);
        assert_eq!(s.desktop.unwrap().state, EntryState::Current);
    }

    #[test]
    fn claude_code_is_added_after_removing_an_older_entry() {
        let c = computer("linux", vec![said(false, "No MCP server found"), said(true, "Added")]);
        assert_eq!(c.setup.add_to_code().unwrap_err().code, "mcp.no_code");
        let exe = c.install_claude_code();
        c.setup.add_to_code().unwrap();
        let entry = c.setup.server_entry();
        let strings = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            c.exec.calls(),
            [
                ExecCall { file: exe.clone(), args: strings(&["mcp", "remove", "--scope", "user", "kasboek"]) },
                ExecCall {
                    file: exe,
                    args: [strings(&["mcp", "add", "--scope", "user", "kasboek", "--"]), vec![entry.command], entry.args].concat()
                },
            ]
        );
    }

    #[test]
    fn claude_code_failures_carry_what_it_said() {
        let c = computer(
            "linux",
            vec![said(true, ""), ExecOutput { ok: false, stdout: "out ".into(), stderr: "boom\n".into() }, said(false, "")],
        );
        c.install_claude_code();
        let e = c.setup.add_to_code().unwrap_err();
        assert_eq!((e.code, e.message.as_str()), ("mcp.code_failed", "Claude Code couldn’t add Kasboek: out boom"));
        let e = c.setup.remove_from_code().unwrap_err();
        assert_eq!(e.message, "Claude Code couldn’t remove Kasboek: unknown error");
    }

    #[test]
    fn the_status_of_claude_code_comes_from_what_it_prints() {
        let c = computer("linux", vec![]);
        let exe = c.install_claude_code();
        assert_eq!(c.setup.status().code.map(|c| (c.path, c.state)), Some((exe, EntryState::Absent)));
        let entry = c.setup.server_entry();
        let c2 = computer("linux", vec![said(true, &format!("kasboek:\n  Command: {} {}", entry.command, entry.args.join(" ")))]);
        c2.install_claude_code();
        // Another computer's folder names, so this is another installation's entry.
        assert_eq!(c2.setup.status().code.unwrap().state, EntryState::Outdated);
    }

    #[test]
    fn the_output_of_claude_is_cut_at_4000_units() {
        assert_eq!(slice_units(&"a".repeat(5000)).len(), 4000);
        assert_eq!(slice_units(&"😀".repeat(3000)).chars().count(), 2000);
    }

    #[test]
    fn claude_desktop_is_looked_for_by_the_system_that_runs_it() {
        let linux = computer("linux", vec![said(true, "")]);
        assert!(!linux.setup.claude_desktop_running());
        assert!(linux.exec.calls().is_empty());
        let mac = computer("macos", vec![said(true, "123\n")]);
        assert!(mac.setup.claude_desktop_running());
        assert_eq!(mac.exec.calls()[0].args, ["-x", "Claude"]);
        let windows = computer("windows", vec![said(true, "P:C:\\Users\\a\\.local\\bin\\claude.exe\r\n")]);
        assert!(!windows.setup.claude_desktop_running());
        let windows = computer("windows", vec![said(true, "P:C:\\Users\\a\\.local\\bin\\claude.exe\r\nP:\r\n")]);
        assert!(windows.setup.claude_desktop_running());
    }
}
