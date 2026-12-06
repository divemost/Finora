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
use kb_update::signing::PrivateKey;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const T0: i64 = 1_794_650_400_000; // 2026-11-14T10:00:00Z
const API: &str = "https://api.github.com/repos/divemost/Finora/releases/latest";
const BASE: &str = "https://github.com/divemost/Finora/releases/download/v0.31.0";

const MANIFEST: &str = "finora-update.txt";
const SIGNATURE: &str = "finora-update.txt.minisig";

fn sha(bytes: &[u8]) -> String {
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// A manifest for `version` that lists these files, as `finora-sign manifest` writes it.
fn manifest_text(version: &str, files: &[(&str, &[u8])]) -> String {
    let lines: String = files.iter().map(|(name, body)| format!("file {} {} {name}\n", sha(body), body.len())).collect();
    format!("finora-update 1\nversion {version}\n{lines}")
}

/// What `finora-sign sign` makes, with the TEST-ONLY key.
fn signed(manifest: &str) -> Vec<u8> {
    PrivateKey::test_only().sign(manifest.as_bytes(), "test")
}

/// A GitHub that serves one release and its files; a ranged request gets a 206 with a Content-Range, as the storage behind
/// the release downloads does. `whole` answers the way a server does that ignores Range.
struct Github {
    files: Vec<(String, Vec<u8>)>,
    release: Mutex<Value>,
    whole: bool,
    /// What the release API answers instead of the release: a status, or `None` for a connection that fails.
    api_down: Mutex<Option<Option<u16>>>,
    /// The connection fails for every piece after the first of a file.
    break_later_pieces: AtomicBool,
    /// The storage serves other bytes than the release's (of the same length) for the installers.
    tamper: AtomicBool,
    seen: Mutex<Vec<HttpRequest>>,
}

impl Github {
    /// A release of 0.31.0 with the installers of `os`, a manifest listing them and its signature by the TEST-ONLY key. The
    /// release JSON also carries GitHub's `digest` of each file and a SHA256SUMS.txt, which the app must not believe.
    fn new(os: &str, body: &[u8]) -> Self {
        let names: &[&str] = match os {
            "windows" => &["Finora-0.31.0-win-x64.msi", "Finora-0.31.0-win-arm64.msi"],
            "macos" => &["Finora-0.31.0-mac-x64.dmg", "Finora-0.31.0-mac-arm64.dmg"],
            _ => &["finora_0.31.0_amd64.deb", "finora_0.31.0_arm64.deb"],
        };
        let mut assets: Vec<Value> = names
            .iter()
            .map(|n| json!({ "name": n, "browser_download_url": format!("{BASE}/{n}"), "size": body.len(), "digest": format!("sha256:{}", sha(body)) }))
            .collect();
        let manifest = manifest_text("0.31.0", &names.iter().map(|n| (*n, body)).collect::<Vec<_>>());
        let sums: String = names.iter().map(|n| format!("{}  {n}\n", sha(body))).collect();
        let mut files: Vec<(String, Vec<u8>)> = names.iter().map(|n| (format!("{BASE}/{n}"), body.to_vec())).collect();
        for (name, data) in
            [(MANIFEST, manifest.clone().into_bytes()), (SIGNATURE, signed(&manifest)), ("SHA256SUMS.txt", sums.into_bytes())]
        {
            assets.push(json!({ "name": name, "browser_download_url": format!("{BASE}/{name}"), "size": data.len() }));
            files.push((format!("{BASE}/{name}"), data));
        }
        let release = json!({
            "tag_name": "v0.31.0", "html_url": "https://github.com/divemost/Finora/releases/tag/v0.31.0",
            "body": "notes", "draft": false, "prerelease": false, "assets": assets
        });
        Self {
            files,
            release: Mutex::new(release),
            whole: false,
            api_down: Mutex::new(None),
            break_later_pieces: AtomicBool::new(false),
            tamper: AtomicBool::new(false),
            seen: Mutex::new(Vec::new()),
        }
    }

    /// Replaces the content of a release file (the address stays).
    fn set_file(&mut self, name: &str, data: Vec<u8>) {
        let url = format!("{BASE}/{name}");
        self.files.iter_mut().find(|(u, _)| *u == url).unwrap().1 = data;
    }

    /// Takes a file out of the release: its entry in the release JSON and the file itself.
    fn remove_file(&mut self, name: &str) {
        let url = format!("{BASE}/{name}");
        self.files.retain(|(u, _)| *u != url);
        self.release.lock().unwrap()["assets"].as_array_mut().unwrap().retain(|a| a["name"] != name);
    }

    /// Publishes this manifest text, signed by the TEST-ONLY key.
    fn publish(&mut self, manifest: &str) {
        self.set_file(MANIFEST, manifest.as_bytes().to_vec());
        self.set_file(SIGNATURE, signed(manifest));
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
        let data = &if self.tamper.load(Ordering::SeqCst) && req.url.ends_with(".deb") { vec![b'!'; data.len()] } else { data.clone() };
        let range = req.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case("range")).and_then(|(_, v)| v.strip_prefix("bytes="));
        let Some((from, to)) =
            range.and_then(|r| r.split_once('-')).and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
        else {
            return reply(200, Vec::new(), data.clone());
        };
        if from > 0 && self.break_later_pieces.load(Ordering::SeqCst) {
            return Err(HttpError::Network("connection lost".into()));
        }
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
    options.update_keys = Some(vec![PrivateKey::test_only().public()]);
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
    // The two files of the signed manifest come next, small ones, from the release files' hosts only.
    for (request, (name, limit)) in seen[1..3].iter().zip([(MANIFEST, 64 * 1024), (SIGNATURE, 4 * 1024)]) {
        assert_eq!((request.method.as_str(), request.url.as_str()), ("GET", format!("{BASE}/{name}").as_str()));
        assert_eq!(request.max_body, limit);
        assert!(request.only_hosts.as_ref().unwrap().iter().all(|h| h == "github.com" || h.ends_with(".githubusercontent.com")));
    }
    let pieces = &seen[3..];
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
    assert_eq!(r.github.requests().len(), 4, "the release, the manifest, its signature and the file");
}

#[test]
fn a_download_that_does_not_match_its_checksum_is_deleted_and_never_installed() {
    // The storage serves other bytes than the release's checksum is for.
    let mut github = Github::new("linux", b"genuine");
    for name in [DEB, DEB_ARM] {
        github.set_file(name, b"tampere".to_vec());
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
    hostile.release.lock().unwrap()["html_url"] = json!("https://evil.example/divemost/Finora/");
    let r2 = rig_with("linux", false, hostile, Vec::new());
    r2.call("update.check").unwrap();
    r2.call("update.openPage").unwrap();
    assert_eq!(
        r.desktop.calls(),
        [
            DesktopCall::OpenUrl("https://github.com/divemost/Finora/releases/latest".into()),
            DesktopCall::OpenUrl("https://github.com/divemost/Finora/releases/tag/v0.31.0".into())
        ]
    );
    assert_eq!(r2.desktop.calls(), [DesktopCall::OpenUrl("https://github.com/divemost/Finora/releases/latest".into())]);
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
    github.files.retain(|(url, _)| !url.ends_with(".deb"));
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

/// A release whose manifest cannot be trusted: the check ends as an error with this code, with no `latest` and no `kind`, nothing
/// of the release is offered, no installer is asked for, and a download is impossible.
fn assert_refused(r: &Rig, code: &str) {
    let status = r.call("update.check").unwrap();
    assert_eq!((status["state"].as_str(), status["errorCode"].as_str()), (Some("error"), Some(code)), "{status}");
    assert_eq!((status["latest"].clone(), status["kind"].clone(), status["sizeBytes"].clone()), (Value::Null, Value::Null, Value::Null));
    assert!(status["lastCheckedAt"].is_string());
    assert_eq!(r.call("update.download").unwrap_err().code, "update.none");
    assert_eq!(r.call("update.install").unwrap_err().code, "update.not_ready");
    assert!(r.github.requests().iter().all(|q| !q.url.ends_with(".deb")), "an installer was requested");
    assert!(r.names().is_empty() && r.desktop.calls().is_empty());
}

#[test]
fn a_release_without_its_manifest_or_signature_is_refused() {
    for missing in [MANIFEST, SIGNATURE] {
        let mut github = Github::new("linux", b"x");
        github.remove_file(missing);
        assert_refused(&rig_with("linux", false, github, Vec::new()), "update.signature_missing");
    }
}

#[test]
fn a_manifest_that_does_not_verify_is_refused() {
    let genuine = manifest_text("0.31.0", &[(deb(), b"x")]);
    let mut cases: Vec<(&str, Github)> = Vec::new();
    // One changed character after the signing.
    let mut g = Github::new("linux", b"x");
    g.set_file(MANIFEST, genuine.replace("version 0.31.0", "version 0.31.1").into_bytes());
    cases.push(("a changed manifest", g));
    // A signature by another key that carries the same id.
    let mut g = Github::new("linux", b"x");
    let other = PrivateKey { seed: [9; 32], ..PrivateKey::test_only() };
    g.set_file(SIGNATURE, other.sign(genuine.as_bytes(), "test"));
    cases.push(("the wrong key", g));
    let mut g = Github::new("linux", b"x");
    g.set_file(SIGNATURE, PrivateKey { id: [1; 8], ..PrivateKey::test_only() }.sign(genuine.as_bytes(), "test"));
    cases.push(("an unknown key id", g));
    let mut g = Github::new("linux", b"x");
    g.set_file(SIGNATURE, b"not a signature\n".to_vec());
    cases.push(("garbage", g));
    // Signed, but not Finora's grammar (another product's manifest).
    let mut g = Github::new("linux", b"x");
    g.publish(&genuine.replace("finora-update 1", "other-update 1"));
    cases.push(("another product's manifest", g));
    // Too long to be read.
    let mut g = Github::new("linux", b"x");
    g.publish(&format!("{genuine}#{}\n", "a".repeat(70 * 1024)));
    cases.push(("a manifest over 64 KiB", g));
    for (name, github) in cases {
        let r = rig_with("linux", false, github, Vec::new());
        let status = r.call("update.check").unwrap();
        assert_eq!(status["errorCode"], "update.signature_invalid", "{name}: {status}");
        assert_refused(&r, "update.signature_invalid");
    }
}

#[test]
fn without_trusted_keys_nothing_verifies() {
    // The program's own keys (none are built in until the owner has added them): the TEST-ONLY signature is not trusted.
    for keys in [None, Some(Vec::new())] {
        let r = rig_with("linux", false, Github::new("linux", b"x"), Vec::new());
        let service = {
            let mut options = CoreOptions::new(r.dir.path().join("other"));
            options.seal = Box::new(FileSeal::new([3; 32]));
            options.clock = Some(Arc::new(ManualClock::new(T0)));
            options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
            options.http = r.github.clone();
            options.update_keys = keys;
            let service = CoreService::open(options).unwrap();
            block_on(service.invoke("auth.setup", json!({ "mode": "password", "password": "Tulip-Harbour-Lantern-48" }))).unwrap();
            service
        };
        let status = block_on(service.invoke("update.check", json!({}))).unwrap();
        assert_eq!((status["state"].as_str(), status["errorCode"].as_str()), (Some("error"), Some("update.signature_invalid")));
        assert_eq!(status["latest"], Value::Null);
    }
}

#[test]
fn a_genuine_manifest_that_is_not_about_this_release_is_refused() {
    // A fake tag that carries a genuine older manifest.
    let mut g = Github::new("linux", b"x");
    g.publish(&manifest_text("0.30.0", &[(deb(), b"x"), (DEB_ARM, b"x")]));
    assert_refused(&rig_with("linux", false, g, Vec::new()), "update.signature_mismatch");
    // Genuine files of another release: the manifest does not list this one's installer.
    let mut g = Github::new("linux", b"x");
    g.publish(&manifest_text("0.31.0", &[("finora_0.30.0_amd64.deb", b"x"), ("finora_0.30.0_arm64.deb", b"x")]));
    assert_refused(&rig_with("linux", false, g, Vec::new()), "update.signature_mismatch");
}

#[test]
fn the_hash_comes_from_the_manifest_not_from_githubs_digest_or_the_sums_file() {
    // Installer, GitHub's digest and SHA256SUMS.txt all say the same tampered thing; only the signed manifest knows better.
    let mut g = Github::new("linux", b"genuine");
    for name in [DEB, DEB_ARM] {
        g.set_file(name, b"tampere".to_vec());
    }
    let sums: String = [DEB, DEB_ARM].iter().map(|n| format!("{}  {n}\n", sha(b"tampere"))).collect();
    g.set_file("SHA256SUMS.txt", sums.into_bytes());
    for a in g.release.lock().unwrap()["assets"].as_array_mut().unwrap() {
        if a.get("digest").is_some() {
            a["digest"] = json!(format!("sha256:{}", sha(b"tampere")));
        }
    }
    let r = rig_with("linux", false, g, Vec::new());
    assert_eq!(r.call("update.check").unwrap()["state"], "available");
    let status = r.call("update.download").unwrap();
    assert_eq!((status["state"].as_str(), status["errorCode"].as_str()), (Some("error"), Some("update.download_checksum")));
    assert!(r.names().is_empty());
}

#[test]
fn the_size_comes_from_the_manifest() {
    let g = Github::new("linux", b"12345");
    // GitHub's own size is a lie; the signed one counts.
    for a in g.release.lock().unwrap()["assets"].as_array_mut().unwrap() {
        a["size"] = json!(999);
    }
    let r = rig_with("linux", false, g, Vec::new());
    assert_eq!(r.call("update.check").unwrap()["sizeBytes"], 5);
}

#[test]
fn the_signed_path_is_the_same_for_a_dmg() {
    let r = rig_with("macos", false, Github::new("macos", b"dmg bytes"), Vec::new());
    assert_eq!(r.call("update.check").unwrap()["kind"], "dmg");
    assert_eq!(r.call("update.download").unwrap()["state"], "ready");
    assert_eq!(r.call("update.install").unwrap()["state"], "opened");
}

// The cases below were parity scenarios (488, 490, 496; 481 to 498 in all that reach a newer release) against the older TypeScript updater, which does not read a signed manifest,
// so they live here now.

#[test]
fn a_signed_release_without_a_file_for_this_computer_is_available_without_a_kind() {
    // Only Windows installers in the manifest and the release; this is a Linux computer.
    let g = Github::new("windows", b"msi");
    let r = rig_with("linux", false, g, Vec::new());
    let status = r.call("update.check").unwrap();
    assert_eq!(
        (status["state"].as_str(), status["latest"].as_str(), status["kind"].clone()),
        (Some("available"), Some("0.31.0"), Value::Null)
    );
    assert_eq!(r.call("update.download").unwrap_err().code, "update.none");
}

#[test]
fn a_file_from_elsewhere_is_not_taken_even_when_the_manifest_lists_its_name() {
    for url in ["https://evil.example/divemost/Finora/releases/download/v0.31.0/finora_0.31.0_amd64.deb", &format!("{BASE}/../x/{DEB}")] {
        let g = Github::new("linux", b"x");
        for a in g.release.lock().unwrap()["assets"].as_array_mut().unwrap() {
            if a["name"] == DEB || a["name"] == DEB_ARM {
                a["browser_download_url"] = json!(url);
            }
        }
        let r = rig_with("linux", false, g, Vec::new());
        let status = r.call("update.check").unwrap();
        assert_eq!((status["state"].as_str(), status["kind"].clone()), (Some("available"), Value::Null), "{url}");
        assert!(r.github.requests().iter().all(|q| !q.url.contains("evil.example") && !q.url.contains("..")));
    }
}

#[test]
fn a_failed_check_forgets_what_an_earlier_check_found() {
    let r = rig(b"genuine");
    let status = r.call("update.check").unwrap();
    assert_eq!((status["state"].as_str(), status["latest"].as_str()), (Some("available"), Some("0.31.0")));
    assert!(status["pageUrl"].is_string() && status["kind"].is_string() && status["sizeBytes"].is_number());
    // The same release now comes without a signature, and (below) the network fails.
    let mut broken = r.github.release.lock().unwrap().clone();
    broken["assets"].as_array_mut().unwrap().retain(|a| a["name"] != SIGNATURE);
    *r.github.release.lock().unwrap() = broken;
    for expected in ["update.signature_missing", "update.check_failed"] {
        if expected == "update.check_failed" {
            *r.github.api_down.lock().unwrap() = Some(None);
        }
        let status = r.call("update.check").unwrap();
        assert_eq!((status["state"].as_str(), status["errorCode"].as_str()), (Some("error"), Some(expected)));
        for field in ["latest", "notes", "pageUrl", "kind", "sizeBytes"] {
            assert_eq!(status[field], Value::Null, "{expected}: {field}");
        }
        assert_eq!(r.call("update.download").unwrap_err().code, "update.none");
        assert_eq!(r.call("update.install").unwrap_err().code, "update.not_ready");
    }
    assert!(r.names().is_empty());
}

#[test]
fn a_ready_download_stays_ready_after_a_check_that_verifies_again_but_not_when_the_check_fails_or_the_file_changed() {
    let r = rig(b"genuine");
    r.downloaded(deb());
    let status = r.call("update.check").unwrap();
    assert_eq!((status["state"].as_str(), status["progress"].as_i64()), (Some("ready"), Some(1)));
    assert_eq!(r.github.requests().iter().filter(|q| q.url.ends_with(MANIFEST)).count(), 2, "the manifest was verified again");
    assert_eq!(r.call("update.install").unwrap()["state"], "opened");
    // A file that no longer has the manifest's hash is not taken for ready: it has to be downloaded again.
    let r = rig(b"genuine");
    let file2 = r.downloaded(deb());
    std::fs::write(&file2, b"changed").unwrap();
    assert_eq!(r.call("update.check").unwrap()["state"], "available");
    assert!(!file2.exists(), "the file that is not the manifest's is dropped");
    assert_eq!(r.call("update.download").unwrap()["state"], "ready");
    assert_eq!(std::fs::read(&file2).unwrap(), b"genuine");
    // A failed check drops ready: the person cannot install on the strength of an older check.
    let r = rig(b"genuine");
    r.downloaded(deb());
    r.github.release.lock().unwrap()["assets"].as_array_mut().unwrap().retain(|a| a["name"] != MANIFEST);
    assert_eq!(r.call("update.check").unwrap()["errorCode"], "update.signature_missing");
    assert_eq!(r.call("update.install").unwrap_err().code, "update.not_ready");
}

#[test]
fn a_file_name_with_a_space_is_never_taken() {
    let g = Github::new("linux", b"x");
    for a in g.release.lock().unwrap()["assets"].as_array_mut().unwrap() {
        if a["name"] == DEB || a["name"] == DEB_ARM {
            let name = a["name"].as_str().unwrap().replace("finora_0.31.0", "finora_0.31.0 x");
            a["name"] = json!(name);
        }
    }
    let r = rig_with("linux", false, g, Vec::new());
    let status = r.call("update.check").unwrap();
    assert_eq!((status["state"].as_str(), status["kind"].clone()), (Some("available"), Value::Null));
    assert_eq!(r.call("update.download").unwrap_err().code, "update.none");
}

#[test]
fn a_download_that_does_not_match_can_be_retried_and_then_succeeds() {
    let g = Github::new("linux", b"genuine");
    g.tamper.store(true, Ordering::SeqCst);
    let r = rig_with("linux", false, g, Vec::new());
    assert_eq!(r.call("update.check").unwrap()["state"], "available");
    assert_eq!(r.call("update.download").unwrap()["errorCode"], "update.download_checksum");
    assert!(r.names().is_empty());
    r.github.tamper.store(false, Ordering::SeqCst);
    assert_eq!(r.call("update.check").unwrap()["state"], "available");
    assert_eq!(r.call("update.download").unwrap()["state"], "ready");
    assert_eq!(std::fs::read(r.updates().join(deb())).unwrap(), b"genuine");
}

#[test]
fn a_connection_lost_part_way_through_a_download_leaves_nothing_and_can_be_retried() {
    let body = vec![7u8; 9 * 1024 * 1024];
    let g = Github::new("linux", &body);
    g.break_later_pieces.store(true, Ordering::SeqCst);
    let r = rig_with("linux", false, g, Vec::new());
    assert_eq!(r.call("update.check").unwrap()["state"], "available");
    let status = r.call("update.download").unwrap();
    assert_eq!((status["state"].as_str(), status["errorCode"].as_str()), (Some("error"), Some("update.download_stopped")));
    assert!(r.names().is_empty(), "{:?}", r.names());
    r.github.break_later_pieces.store(false, Ordering::SeqCst);
    assert_eq!(r.call("update.check").unwrap()["state"], "available");
    assert_eq!(r.call("update.download").unwrap()["state"], "ready");
    assert_eq!(std::fs::read(r.updates().join(deb())).unwrap(), body);
}
