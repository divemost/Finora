//! The OS seal at service level, with fakes that implement the `OsSeal` and `DeviceAuth` traits: password and device
//! (passwordless) accounts sealed natively, and the refusals without a seal. Nothing here touches the real keyring.
use kb_core::Actor;
use kb_crypto::slot::{make_slot_with, Argon2Cost, SlotKind};
use kb_crypto::transfer::{encode_transfer, open_transfer, AuthMode, Credential, TransferInput, TransferKind};
use kb_service::{block_on, AppError, AppService, CoreOptions, CoreService, FakeDesktop};
use kb_session::device::{DeviceKind, FakeDevice};
use kb_session::seal::{FileSeal, OsSeal, SealError, Unsupported};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use zeroize::Zeroizing;

const PASSWORD: &str = "Tulip-Harbour-Lantern-48";
const BACKUP: &str = "Copper-Meadow-Ribbon-41";

/// A native seal in the test: the blob of `FileSeal`, written as `seal:'os-native'` like `kb-oseal` does.
struct NativeFake(FileSeal);

impl OsSeal for NativeFake {
    fn available(&self) -> bool {
        self.0.available()
    }

    fn seal_value(&self) -> &'static str {
        "os-native"
    }

    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, SealError> {
        self.0.seal(plain)
    }

    fn unseal(&self, sealed: &[u8]) -> Result<Zeroizing<Vec<u8>>, SealError> {
        self.0.unseal(sealed)
    }
}

fn native() -> Box<dyn OsSeal> {
    native_with([5; 32])
}

fn native_with(key: [u8; 32]) -> Box<dyn OsSeal> {
    Box::new(NativeFake(FileSeal::new(key)))
}

fn options(dir: &Path, seal: Box<dyn OsSeal>) -> CoreOptions {
    let mut options = CoreOptions::new(dir.to_path_buf());
    options.seal = seal;
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options
}

fn call(service: &CoreService, op: &str, input: Value) -> Result<Value, AppError> {
    block_on(service.invoke(op, input))
}

fn account_seal(dir: &Path) -> String {
    let file: Value = serde_json::from_slice(&std::fs::read(dir.join("account.json")).unwrap()).unwrap();
    file["seal"].as_str().unwrap().to_owned()
}

#[test]
fn a_password_account_is_written_with_the_native_seal_and_unlocks_again() {
    let dir = tempfile::tempdir().unwrap();
    let service = CoreService::open(options(dir.path(), native())).unwrap();
    call(&service, "auth.setup", json!({ "mode": "password", "password": PASSWORD })).unwrap();
    assert_eq!(account_seal(dir.path()), "os-native");
    drop(service);
    let again = CoreService::open(options(dir.path(), native())).unwrap();
    assert_eq!(call(&again, "auth.unlock", json!({ "password": PASSWORD })).unwrap()["state"], "unlocked");
}

#[test]
fn a_device_account_is_created_and_unlocked_with_the_native_seal() {
    let dir = tempfile::tempdir().unwrap();
    let device = Arc::new(FakeDevice::new(Some(DeviceKind::WindowsHello), true));
    let mut o = options(dir.path(), native());
    o.device = Box::new(SharedDevice(device.clone()));
    let service = CoreService::open(o).unwrap();
    call(&service, "auth.setup", json!({ "mode": "device" })).unwrap();
    assert_eq!(account_seal(dir.path()), "os-native");
    call(&service, "auth.lock", json!({})).unwrap();
    let status = call(&service, "auth.status", json!({})).unwrap();
    assert_eq!((status["mode"].as_str(), status["device"].as_str()), (Some("device"), Some("windows-hello")));
    device.set(Some(DeviceKind::WindowsHello), false);
    assert_eq!(call(&service, "auth.unlock", json!({})).unwrap_err().code, "auth.device_failed");
    device.set(Some(DeviceKind::WindowsHello), true);
    assert_eq!(call(&service, "auth.unlock", json!({})).unwrap()["state"], "unlocked");
}

#[test]
fn a_device_account_is_refused_without_a_usable_seal() {
    let dir = tempfile::tempdir().unwrap();
    let mut o = options(dir.path(), Box::new(Unsupported));
    o.device = Box::new(FakeDevice::new(Some(DeviceKind::WindowsHello), true));
    let service = CoreService::open(o).unwrap();
    assert!(call(&service, "auth.setup", json!({ "mode": "device" })).is_err());
    assert_eq!(call(&service, "auth.status", json!({})).unwrap()["state"], "setup");
}

#[test]
fn asking_whether_the_system_can_seal_changes_nothing() {
    // Whatever the machine has (a keyring, none, a locked one): an answer, and no file written.
    let dir = tempfile::tempdir().unwrap();
    let _ = kb_service::os_seal_available(dir.path());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

/// A passwordless account with a backup password, on a native-sealed folder.
fn hello_service(dir: &Path, answers: Vec<Option<std::path::PathBuf>>) -> (CoreService, String) {
    let mut o = options(dir, native());
    o.device = Box::new(FakeDevice::new(Some(DeviceKind::WindowsHello), true));
    o.desktop = Arc::new(FakeDesktop::new(answers));
    let service = CoreService::open(o).unwrap();
    let key = call(&service, "auth.setup", json!({ "mode": "device" })).unwrap()["recoveryKey"].as_str().unwrap().to_owned();
    (service, key)
}

#[test]
fn an_export_from_a_hello_account_carries_only_the_recovery_slot() {
    let (out, dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let file = out.path().join("a.finora");
    let (a, recovery) = hello_service(dir_a.path(), vec![Some(file.clone())]);
    let status = call(&a, "auth.setBackupPassword", json!({ "next": BACKUP })).unwrap();
    assert_eq!(status["backupPassword"], true);
    assert_eq!(call(&a, "transfer.export", json!({})).unwrap()["file"], file.to_string_lossy().as_ref());
    let bytes = std::fs::read(&file).unwrap();
    // The password cannot open it, the recovery key can.
    assert!(open_transfer(&bytes, &Credential::RecoveryKey(&recovery), 0.0).unwrap().header.slots.password.is_none());
    assert!(open_transfer(&bytes, &Credential::Password { password: BACKUP, code: None }, 0.0).is_err());
    let b = CoreService::open({
        let mut o = options(dir_b.path(), native());
        o.desktop = Arc::new(FakeDesktop::new(vec![Some(file)]));
        o
    })
    .unwrap();
    call(&b, "auth.setup", json!({ "mode": "password", "password": PASSWORD })).unwrap();
    let picked = call(&b, "transfer.pick", json!({})).unwrap();
    let token = picked["token"].as_str().unwrap();
    assert_eq!(picked["hasPassword"], false);
    assert_eq!(call(&b, "transfer.import", json!({ "token": token, "password": BACKUP })).unwrap_err().code, "transfer.needs_recovery");
    let done = call(&b, "transfer.import", json!({ "token": token, "recoveryKey": recovery, "newPassword": PASSWORD })).unwrap();
    assert_eq!(done["status"]["state"], "unlocked");
}

#[test]
fn a_passwordless_file_with_a_planted_password_slot_never_makes_a_backup_password() {
    const PLANTED: &str = "Planted-Secret-Pw-29";
    let (out, dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (file, crafted) = (out.path().join("a.finora"), out.path().join("crafted.finora"));
    let (a, recovery) = hello_service(dir_a.path(), vec![Some(file.clone())]);
    call(&a, "transfer.export", json!({})).unwrap();
    let opened = open_transfer(&std::fs::read(&file).unwrap(), &Credential::RecoveryKey(&recovery), 0.0).unwrap();
    let planted = make_slot_with(&opened.master, PLANTED, SlotKind::Password, Argon2Cost { m: 64, t: 1, p: 1 }).unwrap();
    let bytes = encode_transfer(&TransferInput {
        kind: TransferKind::Export,
        created_at: "2026-11-14T10:00:00.000Z".into(),
        app_version: "0.0.0".into(),
        schema_version: opened.header.schema_version,
        mode: AuthMode::Device,
        two_factor: false,
        password_slot: Some(planted),
        recovery_slot: opened.header.slots.recovery.clone(),
        master: &opened.master,
        vault: &opened.vault,
        db_file: &opened.db_file,
    })
    .unwrap();
    std::fs::write(&crafted, bytes).unwrap();

    let device = Arc::new(FakeDevice::new(Some(DeviceKind::WindowsHello), true));
    let mut o = options(dir_b.path(), native());
    o.device = Box::new(SharedDevice(device.clone()));
    o.desktop = Arc::new(FakeDesktop::new(vec![Some(crafted)]));
    let b = CoreService::open(o).unwrap();
    call(&b, "auth.setup", json!({ "mode": "device" })).unwrap();
    let token = call(&b, "transfer.pick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
    let done = call(&b, "transfer.import", json!({ "token": token, "recoveryKey": recovery })).unwrap();
    assert_eq!((done["status"]["mode"].as_str(), done["status"]["backupPassword"].as_bool()), (Some("device"), Some(false)));
    // The planted password does not reauth (the device says no) and does not unlock.
    device.set(Some(DeviceKind::WindowsHello), false);
    assert_eq!(call(&b, "auth.newRecoveryKey", json!({ "current": PLANTED })).unwrap_err().code, "auth.device_failed");
    call(&b, "auth.lock", json!({})).unwrap();
    assert_eq!(call(&b, "auth.unlock", json!({ "password": PLANTED })).unwrap_err().code, "auth.wrong_mode");
    assert_eq!(call(&b, "auth.status", json!({})).unwrap()["backupPassword"], false);
}

#[test]
fn the_backup_password_operations_need_a_login_and_are_refused_to_the_assistant() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _) = hello_service(dir.path(), vec![]);
    let as_actor = |actor: Actor, op: &str, input: Value| block_on(service.invoke_as(actor, op, input));
    for actor in [Actor::Assistant, Actor::System] {
        for (op, input) in [("auth.setBackupPassword", json!({ "next": BACKUP })), ("auth.removeBackupPassword", json!({}))] {
            assert_eq!(as_actor(actor, op, input).unwrap_err().code, "op.denied", "{op}");
        }
    }
    assert_eq!(call(&service, "auth.status", json!({})).unwrap()["backupPassword"], false);
    call(&service, "auth.lock", json!({})).unwrap();
    for (op, input) in [("auth.setBackupPassword", json!({ "next": BACKUP })), ("auth.removeBackupPassword", json!({}))] {
        assert_eq!(call(&service, op, input.clone()).unwrap_err().code, "auth.locked", "{op}");
        assert_eq!(as_actor(Actor::Assistant, op, input).unwrap_err().code, "op.denied", "{op}");
    }
    assert_eq!(call(&service, "auth.status", json!({})).unwrap()["backupPassword"], false);
}

#[test]
fn the_backup_password_operations_check_their_input_and_remove_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _) = hello_service(dir.path(), vec![]);
    for bad in [json!({}), json!({ "next": "short" }), json!({ "next": BACKUP, "other": 1 })] {
        assert_eq!(call(&service, "auth.setBackupPassword", bad).unwrap_err().code, "op.invalid_input");
    }
    assert_eq!(call(&service, "auth.setBackupPassword", json!({ "next": BACKUP })).unwrap()["backupPassword"], true);
    assert_eq!(call(&service, "auth.removeBackupPassword", json!({})).unwrap()["backupPassword"], false);
}

#[test]
fn the_backup_password_survives_a_restart_while_the_account_is_still_sealed() {
    let dir = tempfile::tempdir().unwrap();
    let (service, _) = hello_service(dir.path(), vec![]);
    call(&service, "auth.setBackupPassword", json!({ "next": BACKUP })).unwrap();
    drop(service);
    // A wrong seal key: only the saved hint can say what the lock screen shows, the file is not opened.
    let mut o = options(dir.path(), native_with([6; 32]));
    o.device = Box::new(FakeDevice::new(Some(DeviceKind::WindowsHello), true));
    let sealed = CoreService::open(o).unwrap();
    let status = call(&sealed, "auth.status", json!({})).unwrap();
    assert_eq!(
        (status["mode"].as_str(), status["backupPassword"].as_bool(), status["error"].is_null()),
        (Some("device"), Some(true), true)
    );
    drop(sealed);
    let mut o = options(dir.path(), native());
    o.device = Box::new(FakeDevice::new(Some(DeviceKind::WindowsHello), false));
    let again = CoreService::open(o).unwrap();
    assert_eq!(call(&again, "auth.status", json!({})).unwrap()["backupPassword"], true);
    assert_eq!(call(&again, "auth.unlock", json!({})).unwrap_err().code, "auth.device_failed");
    assert_eq!(call(&again, "auth.unlock", json!({ "password": BACKUP })).unwrap()["state"], "unlocked");
}

/// `FakeDevice` is owned by the service; the test keeps a handle to change its answers.
struct SharedDevice(Arc<FakeDevice>);

impl kb_session::device::DeviceAuth for SharedDevice {
    fn peek(&self) -> Option<Option<DeviceKind>> {
        self.0.peek()
    }

    fn kind(&self) -> Option<DeviceKind> {
        self.0.kind()
    }

    fn verify(&self, reason: &str) -> Result<bool, kb_session::SessionError> {
        self.0.verify(reason)
    }
}
