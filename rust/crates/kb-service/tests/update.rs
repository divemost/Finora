//! `update.status`, `update.check`, `update.download`, `update.install` and `update.openPage` through the service, on a recorded
//! GitHub (the release JSON, the files, answering ranged requests the way GitHub's storage does), a fake desktop and a fake helper
//! launcher: the answers, the files in `updates/`, what is opened or started, and every refusal before a downloaded file runs.
use kb_core::backup_tiers::FixedZone;
use kb_core::Actor;
use kb_crypto::slot::Argon2Cost;
use kb_mcp::{ExecOutput, FakeExec, McpEnv, McpSetup};
use kb_service::{
    block_on, AppError, AppEvent, AppService, CoreOptions, CoreService, DesktopCall, FakeDesktop, Http, HttpError, HttpRequest,
    HttpResponse,
};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const T0: i64 = 1_794_650_400_000; // 2026-11-14T10:00:00Z
const API: &str = "https://api.github.com/repos/divemost/finora/releases/latest";
const BASE: &str = "https://github.com/divemost/finora/releases/download/v0.31.0";

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// A GitHub that serves one release and its files; a ranged request gets a 206 with a Content-Range, as the storage behind
/// the release downloads does. `whole` answers the way a server does that ignores Range.
struct Github {
    files: Vec<(String, Vec<u8>)>,
    release: Mutex<Value>,
    whole: bool,
    /// What the release API answers instead of the release: a status, or `None` for a connection that fails.
    api_down: Mutex<Option<Option<u16>>>,
    seen: Mutex<Vec<HttpRequest>>,
}

impl Github {
    fn new(os: &str, body: &[u8]) -> Self {
        let names: &[&str] = match os {
            "windows" => &["Finora-0.31.0-win-x64.msi", "Finora-0.31.0-win-arm64.msi"],
            "macos" => &["Finora-0.31.0-mac-x64.dmg", "Finora-0.31.0-mac-arm64.dmg"],
            _ => &["finora_0.31.0_amd64.deb", "finora_0.31.0_arm64.deb"],
        };
        let assets: Vec<Value> = names
            .iter()
            .map(|n| json!({ "name": n, "browser_download_url": format!("{BASE}/{n}"), "size": body.len(), "digest": format!("sha256:{}", sha(body)) }))
            .collect();
        let release = json!({
            "tag_name": "v0.31.0", "html_url": "https://github.com/divemost/finora/releases/tag/v0.31.0",
            "body": "notes", "draft": false, "prerelease": false, "assets": assets
        });
        Self {
            files: names.iter().map(|n| (format!("{BASE}/{n}"), body.to_vec())).collect(),
            release: Mutex::new(release),
            whole: false,
            api_down: Mutex::new(None),
            seen: Mutex::new(Vec::new()),
        }
    }

    fn requests(&self) -> Vec<HttpRequest> {
        self.seen.lock().unwrap().clone()
    }
}

impl Http for Github {
    fn send(&self, req: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.seen.lock().unwrap().push(req.clone());
        let reply = |status: u16, headers: Vec<(String, String)>, body: Vec<u8>| Ok(HttpResponse { status, headers, body });
        if req.url == API {
            match *self.api_down.lock().unwrap() {
                Some(Some(status)) => return reply(status, Vec::new(), Vec::new()),
                Some(None) => return Err(HttpError::Network("down".into())),
                None => {}
            }
            return reply(200, Vec::new(), self.release.lock().unwrap().to_string().into_bytes());
        }
        let Some((_, data)) = self.files.iter().find(|(url, _)| *url == req.url) else { return reply(404, Vec::new(), Vec::new()) };
        let range = req.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("range")).and_then(|(_, v)| v.strip_prefix("bytes="));
        let Some((from, to)) =
            range.and_then(|r| r.split_once('-')).and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
        else {
            return reply(200, Vec::new(), data.clone());
        };
        if self.whole {
            return reply(200, Vec::new(), data.clone());
        }
        if from >= data.len() {
            return reply(416, Vec::new(), Vec::new());
        }
        let to = to.min(data.len() - 1);
        reply(206, vec![("Content-Range".into(), format!("bytes {from}-{to}/{}", data.len()))], data[from..=to].to_vec())
    }

    fn stream(&self, _req: HttpRequest, _cancel: &kb_service::Cancel, _line: &mut dyn FnMut(&str)) -> Result<u16, HttpError> {
        Err(HttpError::Network("no streaming".into()))
    }
}

struct Rig {
    service: CoreService,
    github: Arc<Github>,
    desktop: Arc<FakeDesktop>,
    exec: Arc<FakeExec>,
    events: Arc<Mutex<Vec<Value>>>,
    dir: tempfile::TempDir,
}

fn rig_with(os: &'static str, dev_build: bool, github: Github, exec: Vec<ExecOutput>) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let github = Arc::new(github);
    let desktop = Arc::new(FakeDesktop::new(Vec::new()));
    let exec = Arc::new(FakeExec::new(exec));
    let env = McpEnv {
        os,
        home: dir.path().join("home"),
        vars: Default::default(),
        helper: dir.path().join("resources").join("finora-mcp"),
        dev_build,
    };
    let mut options = CoreOptions::new(dir.path().join("data"));
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(Arc::new(ManualClock::new(T0)));
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.backup_zone = Arc::new(FixedZone(0));
    options.mcp = Arc::new(McpSetup::new(env, exec.clone(), dir.path().join("data")));
    options.desktop = desktop.clone();
    options.http = github.clone();
    let service = CoreService::open(options).unwrap();
    block_on(service.invoke("auth.setup", json!({ "mode": "password", "password": "Tulip-Harbour-Lantern-48" }))).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    service.subscribe(Arc::new(move |e| {
        if let AppEvent::Other(v) = e {
            sink.lock().unwrap().push(v);
        }
    }));
    Rig { service, github, desktop, exec, events, dir }
}

fn rig(body: &[u8]) -> Rig {
    rig_with("linux", false, Github::new("linux", body), Vec::new())
}

impl Rig {
    fn call(&self, op: &str) -> Result<Value, AppError> {
        block_on(self.service.invoke(op, json!({})))
    }

    fn updates(&self) -> PathBuf {
        self.dir.path().join("data").join("updates")
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.updates())
            .map(|d| d.map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    /// Check and download; the path of the downloaded file.
    fn downloaded(&self, name: &str) -> PathBuf {
        assert_eq!(self.call("update.check").unwrap()["state"], "available");
        assert_eq!(self.call("update.download").unwrap()["state"], "ready");
        self.updates().join(name)
    }

    fn states(&self) -> Vec<String> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e["type"] == "update.changed")
            .map(|e| e["status"]["state"].as_str().unwrap().to_owned())
            .collect()
    }
}

const DEB: &str = "finora_0.31.0_amd64.deb";
const DEB_ARM: &str = "finora_0.31.0_arm64.deb";

/// The file name this computer takes.
fn deb() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        DEB_ARM
    } else {
        DEB
    }
}

#[test]
fn a_check_a_download_and_an_install_open_the_checked_file_after_a_backup() {
    let r = rig(b"package bytes");
    let status = r.call("update.status").unwrap();
    assert_eq!(
        (status["state"].as_str(), status["supported"].as_bool(), status["current"].as_str()),
        (Some("idle"), Some(true), Some("0.0.0"))
    );
    let file = r.downloaded(deb());
    assert_eq!(std::fs::read(&file).unwrap(), b"package bytes");
    assert_eq!(r.names(), [deb()]);
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file).unwrap().permissions()) & 0o777, 0o600);
    let status = r.call("update.install").unwrap();
    assert_eq!(status["state"], "opened");
    assert_eq!(r.desktop.calls(), [DesktopCall::OpenPath(file)]);
    let backups = std::fs::read_dir(r.dir.path().join("data").join("safety-backups")).unwrap().count();
    assert_eq!(backups, 1);
    assert_eq!(r.states(), ["checking", "available", "downloading", "ready", "preparing", "opened"]);
    // The state is the status the screens show.
    assert_eq!(r.call("update.status").unwrap()["state"], "opened");
}

#[test]
fn the_requests_go_to_github_only_and_the_file_comes_in_ranged_pieces() {
    let body = vec![9u8; 9 * 1024 * 1024];
    let r = rig_with("linux", false, Github::new("linux", &body), Vec::new());
    let file = r.downloaded(deb());
    assert_eq!(std::fs::read(file).unwrap(), body);
    let seen = r.github.requests();
    assert_eq!(seen[0].url, API);
    assert_eq!(seen[0].only_hosts.as_deref(), Some(&["api.github.com".to_owned()][..]));
    let pieces = &seen[1..];
    assert_eq!(pieces.len(), 3, "{pieces:?}");
    for (i, p) in pieces.iter().enumerate() {
        assert_eq!((p.method.as_str(), p.url.as_str()), ("GET", format!("{BASE}/{}", deb()).as_str()));
        let range = p.headers.iter().find(|(n, _)| n == "Range").unwrap();
        assert_eq!(range.1, format!("bytes={}-{}", i * 4 * 1024 * 1024, (i + 1) * 4 * 1024 * 1024 - 1));
        let hosts = p.only_hosts.as_ref().unwrap();
        assert!(hosts.iter().all(|h| h == "github.com" || h.ends_with(".githubusercontent.com")), "{hosts:?}");
        assert!(
            p.body.is_none()
                && p.headers.iter().all(|(n, _)| !n.eq_ignore_ascii_case("authorization") && !n.eq_ignore_ascii_case("cookie"))
        );
    }
    // No personal data: no header carries anything of the person's.
    assert!(seen.iter().flat_map(|q| q.headers.iter()).all(|(_, v)| !v.contains("data") && !v.contains("home")));
}

#[test]
fn a_server_that_ignores_the_range_sends_the_whole_file_once() {
    let mut github = Github::new("linux", b"whole file");
    github.whole = true;
    let r = rig_with("linux", false, github, Vec::new());
    assert_eq!(std::fs::read(r.downloaded(deb())).unwrap(), b"whole file");
    assert_eq!(r.github.requests().len(), 2);
}

#[test]
fn a_download_that_does_not_match_its_checksum_is_deleted_and_never_installed() {
    // The storage serves other bytes than the release's checksum is for.
    let mut github = Github::new("linux", b"genuine");
    for f in &mut github.files {
        f.1 = b"tampere".to_vec();
    }
    let r = rig_with("linux", false, github, Vec::new());
    r.call("update.check").unwrap();
    let status = r.call("update.download").unwrap();
    assert_eq!(status["state"], "error");
    assert!(status["error"].as_str().unwrap().contains("doesn’t match its checksum"));
    assert_eq!((status["errorCode"].as_str(), status["errorVars"].clone()), (Some("update.download_checksum"), json!({})));
    assert!(r.names().is_empty());
    assert_eq!(r.call("update.install").unwrap_err().code, "update.not_ready");
    assert!(r.desktop.calls().is_empty());
}

#[test]
fn a_file_changed_after_the_download_is_not_installed() {
    let r = rig(b"genuine");
    let file = r.downloaded(deb());
    std::fs::write(&file, b"swapped for something else").unwrap();
    let e = r.call("update.install").unwrap_err();
    assert_eq!(e.code, "update.checksum");
    assert!(!file.exists());
    assert!(r.desktop.calls().is_empty());
    // Download again: the state is available, not ready.
    let status = r.call("update.status").unwrap();
    assert_eq!(status["state"], "available");
    assert!(status["error"].as_str().unwrap().contains("checksum"));
    assert_eq!(r.call("update.install").unwrap_err().code, "update.not_ready");
}

#[cfg(unix)]
#[test]
fn a_link_in_the_place_of_the_file_is_not_installed() {
    let r = rig(b"genuine");
    let file = r.downloaded(deb());
    let elsewhere = r.dir.path().join("elsewhere.deb");
    std::fs::write(&elsewhere, b"genuine").unwrap();
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&elsewhere, &file).unwrap();
    assert_eq!(r.call("update.install").unwrap_err().code, "update.bad_file");
    assert!(r.desktop.calls().is_empty());
    assert!(elsewhere.exists());
}

#[test]
fn a_file_that_is_not_in_the_updates_folder_under_its_name_is_not_installed() {
    let r = rig(b"genuine");
    let file = r.downloaded(deb());
    // Another name in the same folder (the checksum would match): the release file's name is what counts.
    let other = r.updates().join(deb().replace("0.31.0", "0.99.9"));
    std::fs::rename(&file, &other).unwrap();
    std::fs::write(&file, b"genuine").unwrap();
    std::fs::remove_file(&file).unwrap();
    assert_eq!(r.call("update.install").unwrap_err().code, "update.not_ready");
    assert!(r.desktop.calls().is_empty());
}

#[test]
fn only_the_person_runs_update_operations() {
    let r = rig(b"genuine");
    for op in ["update.status", "update.check", "update.download", "update.install", "update.openPage"] {
        for actor in [Actor::Assistant, Actor::System] {
            let e = block_on(r.service.invoke_as(actor, op, json!({}))).unwrap_err();
            assert_eq!(e.code, "op.denied", "{op}");
        }
    }
    assert!(r.github.requests().is_empty());
}

#[test]
fn a_development_run_checks_nothing() {
    let r = rig_with("linux", true, Github::new("linux", b"x"), Vec::new());
    let status = r.call("update.check").unwrap();
    assert_eq!((status["state"].as_str(), status["supported"].as_bool()), (Some("idle"), Some(false)));
    assert!(r.github.requests().is_empty());
}

#[test]
fn windows_refuses_to_install_without_the_helper_or_outside_the_installed_finora_and_starts_nothing() {
    let r = rig_with("windows", false, Github::new("windows", b"msi bytes"), Vec::new());
    assert_eq!(r.call("update.check").unwrap()["kind"], "msi");
    assert_eq!(r.call("update.download").unwrap()["state"], "ready");
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    assert_eq!(r.names(), [format!("Finora-0.31.0-win-{arch}.msi")]);
    // The helper is not in the installation.
    let e = r.call("update.install").unwrap_err();
    assert_eq!(e.code, "update.helper_missing");
    let status = r.call("update.status").unwrap();
    assert_eq!((status["state"].as_str(), status["error"].as_str()), (Some("ready"), Some(e.message.as_str())));
    assert_eq!((status["errorCode"].as_str(), status["logDir"].clone()), (Some("update.helper_missing"), Value::Null));
    assert!(!r.updates().join("pending.json").exists());
    // With the helper there, this program (the test) is not Finora.exe: a development run cannot be updated.
    let helper = r.dir.path().join("resources").join("finora-mcp");
    std::fs::create_dir_all(helper.parent().unwrap()).unwrap();
    std::fs::write(&helper, b"helper").unwrap();
    let e = r.call("update.install").unwrap_err();
    assert_eq!(e.code, "update.plan");
    assert!(e.message.contains("development run"), "{}", e.message);
    assert!(r.exec.calls().is_empty(), "nothing was started: {:?}", r.exec.calls());
    assert!(!r.updates().join("pending.json").exists() && !r.updates().join("apply.json").exists());
    assert_eq!(r.call("update.status").unwrap()["state"], "ready");
    assert!(!r.events.lock().unwrap().iter().any(|e| e["type"] == "app.quit"), "Finora stays open");
}

#[test]
fn the_release_page_opens_only_for_this_project() {
    let r = rig(b"x");
    assert_eq!(r.call("update.openPage").unwrap(), json!({ "ok": true }));
    r.call("update.check").unwrap();
    r.call("update.openPage").unwrap();
    let hostile = Github::new("linux", b"x");
    hostile.release.lock().unwrap()["html_url"] = json!("https://evil.example/divemost/finora/");
    let r2 = rig_with("linux", false, hostile, Vec::new());
    r2.call("update.check").unwrap();
    r2.call("update.openPage").unwrap();
    assert_eq!(
        r.desktop.calls(),
        [
            DesktopCall::OpenUrl("https://github.com/divemost/finora/releases/latest".into()),
            DesktopCall::OpenUrl("https://github.com/divemost/finora/releases/tag/v0.31.0".into())
        ]
    );
    assert_eq!(r2.desktop.calls(), [DesktopCall::OpenUrl("https://github.com/divemost/finora/releases/latest".into())]);
}

#[test]
fn a_note_of_an_update_that_did_not_install_is_reported_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let updates = data.join("updates");
    std::fs::create_dir_all(&updates).unwrap();
    std::fs::write(updates.join("pending.json"), json!({ "version": "0.31.0", "at": "2026-11-14T08:00:00.000Z" }).to_string()).unwrap();
    std::fs::write(updates.join("result.json"), json!({ "outcome": "busy" }).to_string()).unwrap();
    let github = Arc::new(Github::new("windows", b"x"));
    let mut options = CoreOptions::new(data.clone());
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(Arc::new(ManualClock::new(T0)));
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.http = github;
    let service = CoreService::open(options).unwrap();
    block_on(service.invoke("auth.setup", json!({ "mode": "password", "password": "Tulip-Harbour-Lantern-48" }))).unwrap();
    let status = block_on(service.invoke("update.status", json!({}))).unwrap();
    assert_eq!(status["state"], "error");
    assert!(status["error"].as_str().unwrap().contains("Another installation was running"));
    assert_eq!((status["errorCode"].as_str(), status["errorVars"]["version"].as_str()), (Some("update.msi_busy"), Some("0.31.0")));
    assert!(!updates.join("pending.json").exists());
    // The logs of that try are kept, and the status names the folder for "Open log folder".
    assert_eq!(status["logDir"], data.join("updates-last").to_string_lossy().as_ref());
    assert!(data.join("updates-last").join("result.json").exists());
}

#[test]
fn a_check_that_fails_says_why_with_its_own_code() {
    let r = rig(b"x");
    *r.github.api_down.lock().unwrap() = Some(None);
    let status = r.call("update.check").unwrap();
    assert_eq!((status["state"].as_str(), status["errorCode"].as_str()), (Some("error"), Some("update.check_failed")));
    assert!(status["lastCheckedAt"].is_string());
    *r.github.api_down.lock().unwrap() = Some(Some(503));
    let status = r.call("update.check").unwrap();
    assert_eq!((status["errorCode"].as_str(), status["errorVars"]["status"].as_str()), (Some("update.http"), Some("503")));
    // A check that works clears the error.
    *r.github.api_down.lock().unwrap() = None;
    let status = r.call("update.check").unwrap();
    assert_eq!(
        (status["state"].as_str(), status["errorCode"].clone(), status["logDir"].clone()),
        (Some("available"), Value::Null, Value::Null)
    );
}

#[test]
fn a_download_that_the_server_refuses_says_so_with_its_status() {
    let mut github = Github::new("linux", b"x");
    github.files.clear();
    let r = rig_with("linux", false, github, Vec::new());
    r.call("update.check").unwrap();
    let status = r.call("update.download").unwrap();
    assert_eq!(status["state"], "error");
    assert_eq!((status["errorCode"].as_str(), status["errorVars"]["status"].as_str()), (Some("update.download_status"), Some("404")));
    assert!(r.names().is_empty());
}

#[test]
fn the_log_folder_of_an_update_opens_without_the_caller_naming_a_path() {
    let r = rig(b"x");
    // No updates folder and no kept logs yet.
    assert_eq!(r.call("update.openLogs").unwrap(), json!({ "ok": false }));
    assert!(r.desktop.calls().is_empty());
    let kept = r.dir.path().join("data").join("updates-last");
    std::fs::create_dir_all(&kept).unwrap();
    assert_eq!(r.call("update.openLogs").unwrap(), json!({ "ok": true }));
    // The folder of the try that is going on comes first.
    std::fs::create_dir_all(r.updates()).unwrap();
    assert_eq!(r.call("update.openLogs").unwrap(), json!({ "ok": true }));
    assert_eq!(r.desktop.calls(), [DesktopCall::OpenPath(kept), DesktopCall::OpenPath(r.updates())]);
    // Anything else is refused: the operation takes no input.
    let e = block_on(r.service.invoke("update.openLogs", json!({ "path": "/etc" }))).unwrap_err();
    assert_eq!(e.code, "op.invalid_input");
    assert_eq!(r.desktop.calls().len(), 2);
}
