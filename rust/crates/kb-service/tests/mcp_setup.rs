//! `mcp.setupStatus`, `mcp.desktop*` and `mcp.code*` through the service, on an invented computer in a temporary folder (the
//! config file of Claude Desktop, a `claude` command that is a fake): the answers, the files, the programs run, the refusals.
use kb_core::backup_tiers::FixedZone;
use kb_core::Actor;
use kb_crypto::slot::Argon2Cost;
use kb_mcp::{ExecOutput, FakeExec, McpEnv, McpSetup};
use kb_service::{block_on, AppError, AppService, CoreOptions, CoreService};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const T0: i64 = 1_794_650_400_000; // 2026-11-14T10:00:00Z

struct Rig {
    service: CoreService,
    exec: Arc<FakeExec>,
    dir: tempfile::TempDir,
}

fn said(ok: bool, out: &str) -> ExecOutput {
    ExecOutput { ok, stdout: out.into(), stderr: String::new() }
}

fn rig(answers: Vec<ExecOutput>) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let exec = Arc::new(FakeExec::new(answers));
    let env = McpEnv {
        os: "linux",
        home: dir.path().join("home"),
        vars: Default::default(),
        helper: dir.path().join("resources").join("kasboek-mcp"),
        dev_build: false,
    };
    let mut options = CoreOptions::new(dir.path().join("data"));
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(Arc::new(ManualClock::new(T0)));
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.backup_zone = Arc::new(FixedZone(0));
    options.mcp = Arc::new(McpSetup::new(env, exec.clone(), dir.path().join("data")));
    let service = CoreService::open(options).unwrap();
    call(&service, "auth.setup", json!({ "mode": "password", "password": "Tulip-Harbour-Lantern-48" })).unwrap();
    Rig { service, exec, dir }
}

fn call(service: &CoreService, op: &str, input: Value) -> Result<Value, AppError> {
    block_on(service.invoke(op, input))
}

impl Rig {
    fn call(&self, op: &str) -> Result<Value, AppError> {
        call(&self.service, op, json!({}))
    }

    fn config_dir(&self) -> PathBuf {
        self.dir.path().join("home").join(".config").join("Claude")
    }

    fn config(&self) -> PathBuf {
        self.config_dir().join("claude_desktop_config.json")
    }

    fn text(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }
}

#[test]
fn the_status_names_what_claude_is_told_and_what_is_there() {
    let r = rig(vec![]);
    let helper = r.dir.path().join("resources").join("kasboek-mcp").to_string_lossy().into_owned();
    let data = r.dir.path().join("data").to_string_lossy().into_owned();
    let s = r.call("mcp.setupStatus").unwrap();
    assert_eq!(
        s,
        json!({
            "entry": { "command": helper, "args": ["--data-dir", data] },
            "helperFound": false,
            "desktop": null,
            "code": null,
            "devBuild": false,
            "bridgeError": null,
        })
    );
    std::fs::create_dir_all(r.config_dir()).unwrap();
    std::fs::create_dir_all(r.dir.path().join("resources")).unwrap();
    std::fs::write(r.dir.path().join("resources").join("kasboek-mcp"), "").unwrap();
    let s = r.call("mcp.setupStatus").unwrap();
    assert_eq!(s["helperFound"], true);
    assert_eq!(s["desktop"], json!({ "configPath": r.config().to_string_lossy(), "state": "absent" }));
    // The helper is called the way app.info tells the screens to show it.
    assert_eq!(r.call("app.info").unwrap()["mcpCommand"], s["entry"]);
}

#[test]
fn claude_desktop_is_added_with_a_backup_and_removed_again() {
    let r = rig(vec![]);
    assert_eq!(r.call("mcp.desktopAdd").unwrap_err().code, "mcp.no_desktop");
    assert_eq!(r.call("mcp.desktopRemove").unwrap_err().code, "mcp.no_desktop");
    std::fs::create_dir_all(r.config_dir()).unwrap();
    let first = r.call("mcp.desktopAdd").unwrap();
    assert_eq!(first, json!({ "path": r.config().to_string_lossy(), "backup": null }));
    let second = r.call("mcp.desktopAdd").unwrap();
    let backup = format!("{}.before-kasboek-2026-11-14_100000", r.config().to_string_lossy());
    assert_eq!(second["backup"], json!(backup));
    assert_eq!(r.call("mcp.setupStatus").unwrap()["desktop"]["state"], "current");
    assert!(Rig::text(&r.config()).contains("\"kasboek\""));
    r.call("mcp.desktopRemove").unwrap();
    assert!(!Rig::text(&r.config()).contains("\"kasboek\""));
    assert_eq!(r.call("mcp.setupStatus").unwrap()["desktop"]["state"], "absent");
    assert_eq!(r.call("mcp.desktopRunning").unwrap(), json!({ "running": false }));
}

#[test]
fn a_config_that_is_not_json_is_refused_and_left_as_it_is() {
    let r = rig(vec![]);
    std::fs::create_dir_all(r.config_dir()).unwrap();
    std::fs::write(r.config(), "{ nope").unwrap();
    assert_eq!(r.call("mcp.desktopAdd").unwrap_err().code, "mcp.config_invalid");
    assert_eq!(Rig::text(&r.config()), "{ nope");
}

#[test]
fn claude_code_is_run_with_the_arguments_of_the_typescript_app() {
    let r = rig(vec![said(true, ""), said(true, "added"), said(true, "removed")]);
    assert_eq!(r.call("mcp.codeAdd").unwrap_err().code, "mcp.no_code");
    let exe = r.dir.path().join("home").join(".local").join("bin").join("claude");
    std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
    std::fs::write(&exe, "").unwrap();
    assert_eq!(r.call("mcp.codeAdd").unwrap(), json!({ "ok": true }));
    assert_eq!(r.call("mcp.codeRemove").unwrap(), json!({ "ok": true }));
    let runs = r.exec.calls();
    assert_eq!(runs.len(), 3);
    assert!(runs.iter().all(|c| c.file == exe));
    assert_eq!(runs[0].args, ["mcp", "remove", "--scope", "user", "kasboek"]);
    assert_eq!(&runs[1].args[..6], ["mcp", "add", "--scope", "user", "kasboek", "--"]);
    assert_eq!(runs[1].args[7], "--data-dir");
    assert_eq!(runs[2].args, ["mcp", "remove", "--scope", "user", "kasboek"]);
    let failed = r.call("mcp.codeRemove").unwrap_err();
    assert_eq!(failed.code, "mcp.code_failed");
}

#[test]
fn the_setup_is_for_the_person_who_is_logged_in() {
    let r = rig(vec![]);
    call(&r.service, "auth.lock", json!({})).unwrap();
    for op in ["mcp.setupStatus", "mcp.desktopRunning", "mcp.desktopAdd", "mcp.desktopRemove", "mcp.codeAdd", "mcp.codeRemove"] {
        assert_eq!(r.call(op).unwrap_err().code, "auth.locked", "{op}");
    }
}

#[test]
fn the_assistant_and_the_system_can_never_reach_the_setup() {
    let r = rig(vec![said(true, "")]);
    std::fs::create_dir_all(r.config_dir()).unwrap();
    for actor in [Actor::Assistant, Actor::System] {
        for op in ["mcp.setupStatus", "mcp.desktopRunning", "mcp.desktopAdd", "mcp.desktopRemove", "mcp.codeAdd", "mcp.codeRemove"] {
            let refused = block_on(r.service.invoke_as(actor, op, json!({}))).unwrap_err();
            assert_eq!(refused.code, "op.denied", "{op}");
        }
    }
    // Nothing was written and nothing was run.
    assert!(!r.config().exists() && r.exec.calls().is_empty());
    assert!(kb_service::SERVICE_OPS.contains(&"mcp.desktopAdd"));
}

#[test]
fn input_is_checked() {
    let r = rig(vec![]);
    let e = call(&r.service, "mcp.desktopAdd", json!({ "path": "/etc" })).unwrap_err();
    assert_eq!(e.code, "op.invalid_input");
}
