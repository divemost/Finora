//! The move from Kasboek through the service: `transfer.moveStatus`, `transfer.movePick`, `transfer.move` and
//! `transfer.moveCancel`. Kasboek's files here are made with its names and a cheap Argon2 cost; all data is invented.
use kb_core::Actor;
use kb_crypto::slot::Argon2Cost;
use kb_service::{block_on, AppError, AppService, CoreOptions, CoreService, DesktopCall, FakeDesktop};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const T0: i64 = 1_794_650_400_000; // 2026-11-14T10:00:00Z
const PASSWORD: &str = "Tulip-Harbour-Lantern-48";

struct Rig {
    service: CoreService,
    dir: tempfile::TempDir,
    /// What stands in for Kasboek's data folder.
    legacy: tempfile::TempDir,
    desktop: Arc<FakeDesktop>,
}

fn rig(answers: Vec<Option<PathBuf>>) -> Rig {
    let (dir, legacy) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let desktop = Arc::new(FakeDesktop::new(answers));
    let mut options = CoreOptions::new(dir.path().to_path_buf());
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(Arc::new(ManualClock::new(T0)));
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.desktop = desktop.clone();
    options.legacy_dir = Some(legacy.path().to_path_buf());
    let service = CoreService::open(options).unwrap();
    call(&service, "auth.setup", json!({ "mode": "password", "password": PASSWORD })).unwrap();
    Rig { service, dir, legacy, desktop }
}

fn call(service: &CoreService, op: &str, input: Value) -> Result<Value, AppError> {
    block_on(service.invoke(op, input))
}

impl Rig {
    fn call(&self, op: &str, input: Value) -> Result<Value, AppError> {
        call(&self.service, op, input)
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

#[test]
fn the_status_is_four_booleans_and_works_while_locked() {
    let r = rig(vec![]);
    let status = |r: &Rig| r.call("transfer.moveStatus", json!({})).unwrap();
    assert_eq!(status(&r), json!({ "legacyFound": false, "safetyFolder": false, "moved": false, "keyPending": false }));
    std::fs::write(r.legacy.path().join(kb_legacy::ACCOUNT_FILE), b"{}").unwrap();
    std::fs::create_dir(r.legacy.path().join(kb_legacy::SAFETY_FOLDER)).unwrap();
    call(&r.service, "auth.lock", json!({})).unwrap();
    let locked = status(&r);
    assert_eq!(locked, json!({ "legacyFound": true, "safetyFolder": true, "moved": false, "keyPending": false }));
    let text = locked.to_string();
    assert!(!text.contains(r.legacy.path().to_str().unwrap()) && locked.as_object().unwrap().len() == 4);
    assert_eq!(r.call("transfer.moveStatus", json!({ "x": 1 })).unwrap_err().code, "op.invalid_input");
}

#[test]
fn the_status_follows_the_prefs_and_a_file_that_is_a_folder_is_not_an_account() {
    let r = rig(vec![]);
    std::fs::create_dir(r.legacy.path().join(kb_legacy::ACCOUNT_FILE)).unwrap();
    assert_eq!(r.call("transfer.moveStatus", json!({})).unwrap()["legacyFound"], false);
    kb_service::update_prefs_key(&r.dir.path().join("prefs.json"), "movedAt", Some(json!("2026-11-14T10:00:00.000Z")));
    kb_service::update_prefs_key(&r.dir.path().join("prefs.json"), "moveKeyPending", Some(json!(true)));
    let status = r.call("transfer.moveStatus", json!({})).unwrap();
    assert_eq!((&status["moved"], &status["keyPending"]), (&json!(true), &json!(true)));
}

#[cfg(unix)]
#[test]
fn an_account_file_that_can_not_be_read_still_counts_and_nothing_in_the_folder_changes() {
    use std::os::unix::fs::PermissionsExt;
    let r = rig(vec![]);
    let account = r.legacy.path().join(kb_legacy::ACCOUNT_FILE);
    std::fs::write(&account, b"{}").unwrap();
    std::fs::set_permissions(&account, std::fs::Permissions::from_mode(0o000)).unwrap();
    let before = (names(r.legacy.path()), std::fs::metadata(&account).unwrap().modified().unwrap());
    assert_eq!(r.call("transfer.moveStatus", json!({})).unwrap()["legacyFound"], true);
    assert_eq!(before, (names(r.legacy.path()), std::fs::metadata(&account).unwrap().modified().unwrap()));
}

#[test]
fn a_service_without_a_legacy_folder_finds_none() {
    let dir = tempfile::tempdir().unwrap();
    let service = CoreService::open(CoreOptions::new(dir.path().to_path_buf())).unwrap();
    assert_eq!(call(&service, "transfer.moveStatus", json!({})).unwrap()["legacyFound"], false);
}

#[test]
fn the_operations_are_not_in_the_contract_and_not_for_the_assistant() {
    let r = rig(vec![]);
    for op in ["transfer.moveStatus"] {
        assert!(!kb_service::SERVICE_OPS.contains(&op));
        assert!(!kb_core::table::OPS.iter().any(|(name, ..)| *name == op));
        for actor in [Actor::Assistant, Actor::System] {
            assert_eq!(block_on(r.service.invoke_as(actor, op, json!({}))).unwrap_err().code, "op.denied", "{op}");
        }
    }
    assert!(r.desktop.calls().is_empty());
}

#[test]
fn the_desktop_can_be_told_where_a_dialog_starts() {
    use kb_service::Desktop;
    let desktop = FakeDesktop::new(vec![Some(PathBuf::from("/x/a.kasboek")), None]);
    assert_eq!(desktop.open_file_in("Pick", &[], Some(Path::new("/start"))), Some(PathBuf::from("/x/a.kasboek")));
    assert_eq!(desktop.open_file_in("Pick", &[], None), None);
    assert_eq!(
        desktop.calls(),
        [
            DesktopCall::OpenFileIn { title: "Pick".into(), start: Some(PathBuf::from("/start")) },
            DesktopCall::OpenFileIn { title: "Pick".into(), start: None }
        ]
    );
}
