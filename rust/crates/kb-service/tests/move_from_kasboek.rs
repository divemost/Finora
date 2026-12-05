//! The move from Kasboek through the service: `transfer.moveStatus`, `transfer.movePick`, `transfer.move` and
//! `transfer.moveCancel`. Kasboek's files here are made with its names and a cheap Argon2 cost; all data is invented.
use kb_core::Actor;
use kb_crypto::recovery::new_recovery_key;
use kb_crypto::slot::{make_slot_with_ids, Argon2Cost, Kdf, SlotKind};
use kb_crypto::transfer::{encode_transfer_with_ids, AuthMode, TransferInput, TransferKind};
use kb_crypto::vault::Vault;
use kb_db::{DbKey, OpenOptions, SqliteStore, Store};
use kb_legacy::KASBOEK;
use kb_service::{block_on, AppError, AppService, CoreOptions, CoreService, DesktopCall, FakeDesktop};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const T0: i64 = 1_794_650_400_000; // 2026-11-14T10:00:00Z
const PASSWORD: &str = "Tulip-Harbour-Lantern-48";
const CHEAP: Argon2Cost = Argon2Cost { m: 64, t: 1, p: 1 };
const KASBOEK_PASSWORD: &str = "Kasboek-old-invented-pass-17";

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
    options.cost = Some(CHEAP);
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
    /// Puts the files of an installed Kasboek in its folder.
    fn legacy_marker(&self) {
        std::fs::write(self.legacy.path().join(kb_legacy::ACCOUNT_FILE), b"{}").unwrap();
    }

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

/* ---------- Kasboek's files ---------- */

/// What a Kasboek file is made of; the defaults are an export with a password, schema 15, no 2FA.
struct Spec {
    schema: u32,
    header_schema: u32,
    mode: AuthMode,
    two_factor: bool,
    created_at: String,
    password_cost: Argon2Cost,
    recovery_cost: Argon2Cost,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            schema: 15,
            header_schema: 15,
            mode: AuthMode::Password,
            two_factor: false,
            created_at: "2026-01-02T03:04:05.678Z".into(),
            password_cost: CHEAP,
            recovery_cost: CHEAP,
        }
    }
}

/// An encrypted database of the given schema with two invented accounts.
fn database(schema: u32) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let store = SqliteStore::open(&path, &DbKey::from_bytes(&[7; 32]), OpenOptions { migrate: false }).unwrap();
    store.migrate_to(schema).unwrap();
    store.execute_script("INSERT INTO accounts (name) VALUES ('Invented'), ('Other invented')").unwrap();
    drop(store);
    std::fs::read(&path).unwrap()
}

/// A Kasboek file and its recovery key.
fn kasboek_file(spec: &Spec) -> (Vec<u8>, String) {
    let master = [0x42; 32];
    let recovery_key = new_recovery_key();
    let totp = if spec.two_factor { r#","totp":{"secret":"GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ","lastStep":-1}"# } else { "" };
    let vault: Vault = serde_json::from_str(&format!(r#"{{"dbKey":"{}"{totp}}}"#, "07".repeat(32))).unwrap();
    let db = database(spec.schema);
    let mut recovery_slot = make_slot_with_ids(&KASBOEK, &master, &recovery_key, SlotKind::Recovery, CHEAP).unwrap();
    if spec.recovery_cost != CHEAP {
        // Recovery slots are made with a cheap derivation; a hostile file may say otherwise (nothing vouches for the header yet).
        let Argon2Cost { m, t, p } = spec.recovery_cost;
        recovery_slot.kdf = Kdf::Argon2id { m, t, p, salt: "AAAAAAAAAAAAAAAAAAAAAA==".into() };
    }
    let input = TransferInput {
        kind: TransferKind::Export,
        created_at: spec.created_at.clone(),
        app_version: "0.22.2 invented".into(),
        schema_version: spec.header_schema,
        mode: spec.mode,
        two_factor: spec.two_factor,
        password_slot: (spec.mode == AuthMode::Password)
            .then(|| make_slot_with_ids(&KASBOEK, &master, KASBOEK_PASSWORD, SlotKind::Password, spec.password_cost).unwrap()),
        recovery_slot,
        master: &master,
        vault: &vault,
        db_file: &db,
    };
    (encode_transfer_with_ids(&KASBOEK, &input).unwrap(), recovery_key)
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    path
}

/// Asks the pick of a rig whose dialog answers with `file`.
fn pick(file: &Path) -> Result<Value, AppError> {
    rig(vec![Some(file.to_path_buf())]).call("transfer.movePick", json!({}))
}

/* ---------- Picking ---------- */

#[test]
fn a_kasboek_file_is_described_by_its_typed_header_only() {
    let out = tempfile::tempdir().unwrap();
    let (bytes, _) = kasboek_file(&Spec { two_factor: true, ..Spec::default() });
    let file = write(out.path(), "old.kasboek", &bytes);
    let picked = pick(&file).unwrap();
    assert!(picked["token"].as_str().is_some_and(|t| !t.is_empty()));
    let mut shown = picked.clone();
    shown.as_object_mut().unwrap().remove("token");
    assert_eq!(
        shown,
        json!({
            "format": "legacy", "fileName": "old.kasboek", "kind": "export", "createdAt": "2026-01-02T03:04:05.678Z",
            "mode": "password", "twoFactor": true, "hasPassword": true, "needsNewPassword": false
        })
    );
    assert!(!picked.to_string().contains("invented"), "no version text of the file is sent");
}

#[test]
fn a_date_that_is_not_a_date_is_not_shown() {
    let out = tempfile::tempdir().unwrap();
    for created_at in ["2026-01-02\u{1b}[2J", "yesterday", "2026-13-45T99:99:99.000Z"] {
        let (bytes, _) = kasboek_file(&Spec { created_at: created_at.into(), ..Spec::default() });
        let picked = pick(&write(out.path(), "old.kasboek", &bytes)).unwrap();
        assert_eq!(picked["createdAt"], Value::Null, "{created_at:?}");
    }
}

#[test]
fn a_passwordless_file_has_no_password_and_a_cancelled_dialog_picks_nothing() {
    let out = tempfile::tempdir().unwrap();
    let (bytes, _) = kasboek_file(&Spec { mode: AuthMode::Device, ..Spec::default() });
    let picked = pick(&write(out.path(), "old.kasboek", &bytes)).unwrap();
    assert_eq!((&picked["mode"], &picked["hasPassword"]), (&json!("device"), &json!(false)));
    assert_eq!(rig(vec![None]).call("transfer.movePick", json!({})).unwrap(), Value::Null);
}

#[test]
fn a_finora_file_is_described_as_one_and_never_with_its_version() {
    let out = tempfile::tempdir().unwrap();
    let other = rig(vec![Some(out.path().join("a.finora"))]);
    other.call("transfer.export", json!({})).unwrap();
    let picked = pick(&out.path().join("a.finora")).unwrap();
    assert_eq!(picked["format"], "finora");
    assert!(picked.get("appVersion").is_none());
}

#[test]
fn files_that_are_not_for_the_move_are_refused_with_their_own_codes() {
    let out = tempfile::tempdir().unwrap();
    let code = |bytes: &[u8]| pick(&write(out.path(), "x.kasboek", bytes)).unwrap_err().code;
    let (good, _) = kasboek_file(&Spec::default());
    assert_eq!(code(b"KASBOEK1 and whatever follows it"), "move.early");
    assert_eq!(code(&[0x5a; 4096]), "move.not_legacy");
    assert_eq!(code(b""), "move.not_legacy");
    assert_eq!(code(&good[..20]), "move.damaged");
    let (newer, _) = kasboek_file(&Spec { header_schema: 16, ..Spec::default() });
    assert_eq!(code(&newer), "move.newer");
}

#[test]
fn a_slot_that_asks_for_too_much_work_is_refused_at_the_pick_before_anything_is_asked() {
    let out = tempfile::tempdir().unwrap();
    let heavy = Argon2Cost { m: 512 * 1024, t: 3, p: 4 };
    for (i, spec) in [
        Spec { password_cost: heavy, ..Spec::default() },
        Spec { recovery_cost: heavy, ..Spec::default() },
        Spec { password_cost: Argon2Cost { m: 64, t: 5, p: 1 }, ..Spec::default() },
        Spec { mode: AuthMode::Device, recovery_cost: heavy, ..Spec::default() },
    ]
    .into_iter()
    .enumerate()
    {
        let (bytes, _) = kasboek_file(&spec);
        let started = std::time::Instant::now();
        let refused = pick(&write(out.path(), "heavy.kasboek", &bytes)).err().map(|e| e.code);
        assert_eq!(refused.as_deref(), Some("move.too_costly"), "case {i}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5), "no key was derived");
    }
}

#[cfg(unix)]
#[test]
fn a_file_over_the_size_limit_is_refused_at_the_pick() {
    let out = tempfile::tempdir().unwrap();
    let file = std::fs::File::create(out.path().join("huge.kasboek")).unwrap();
    file.set_len(kb_legacy::MAX_INPUT + 1).unwrap();
    assert_eq!(pick(&out.path().join("huge.kasboek")).unwrap_err().code, "transfer.too_large");
}

#[test]
fn the_dialog_starts_in_the_safety_copies_when_asked_and_there_with_the_texts_of_the_language() {
    let out = tempfile::tempdir().unwrap();
    let r = rig(vec![None, None, None]);
    let safety = r.legacy.path().join(kb_legacy::SAFETY_FOLDER);
    // No such folder: the dialog starts where it likes.
    r.call("transfer.movePick", json!({ "from": "safety" })).unwrap();
    std::fs::create_dir(&safety).unwrap();
    r.call("transfer.movePick", json!({ "from": "safety" })).unwrap();
    r.call("transfer.movePick", json!({})).unwrap();
    let title = "Choose your Kasboek file".to_owned();
    assert_eq!(
        r.desktop.calls(),
        [
            DesktopCall::OpenFileIn { title: title.clone(), start: None },
            DesktopCall::OpenFileIn { title: title.clone(), start: Some(safety) },
            DesktopCall::OpenFileIn { title, start: None },
        ]
    );
    kb_service::update_prefs_key(&r.dir.path().join("prefs.json"), "language", Some(json!("nl")));
    r.call("transfer.movePick", json!({})).unwrap();
    assert!(matches!(r.desktop.calls().last(), Some(DesktopCall::OpenFileIn { title, .. }) if title == "Kies je Kasboek-bestand"));
    drop(out);
}

#[test]
fn the_pick_checks_its_input_and_refuses_on_the_lock_screen() {
    let r = rig(vec![None]);
    for bad in [json!({ "from": "elsewhere" }), json!({ "from": 3 }), json!({ "path": "/x" }), json!("safety")] {
        assert_eq!(r.call("transfer.movePick", bad).unwrap_err().code, "op.invalid_input");
    }
    call(&r.service, "auth.lock", json!({})).unwrap();
    assert_eq!(r.call("transfer.movePick", json!({})).unwrap_err().code, "auth.locked");
    assert!(r.desktop.calls().is_empty(), "no dialog was shown");
}

#[test]
fn a_token_of_a_kasboek_file_is_no_good_for_the_import_and_the_pick_changes_nothing() {
    let out = tempfile::tempdir().unwrap();
    let (bytes, _) = kasboek_file(&Spec::default());
    let file = write(out.path(), "old.kasboek", &bytes);
    let r = rig(vec![Some(file.clone())]);
    r.legacy_marker();
    let before = names(r.legacy.path());
    let token = r.call("transfer.movePick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
    let e = r.call("transfer.import", json!({ "token": token, "password": KASBOEK_PASSWORD })).unwrap_err();
    assert_eq!(e.code, "transfer.expired");
    assert_eq!(before, names(r.legacy.path()));
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    // Nothing was staged or written next to the data either.
    assert!(names(r.dir.path()).iter().all(|n| !n.starts_with("import-") && !n.ends_with(".finora")), "{:?}", names(r.dir.path()));
}
