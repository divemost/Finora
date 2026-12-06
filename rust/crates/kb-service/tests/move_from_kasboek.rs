//! The move from Kasboek through the service: `transfer.moveStatus`, `transfer.movePick`, `transfer.move` and
//! `transfer.moveCancel`. Kasboek's files here are made with its names and a cheap Argon2 cost; all data is invented.
use kb_core::Actor;
use kb_crypto::recovery::new_recovery_key;
use kb_crypto::slot::{make_slot_with_ids, Argon2Cost, Kdf, SlotKind};
use kb_crypto::totp::totp_at;
use kb_crypto::transfer::{encode_transfer_with_ids, open_transfer, AuthMode, Credential, TransferInput, TransferKind};
use kb_crypto::vault::Vault;
use kb_db::{DbKey, OpenOptions, SqliteStore, Store};
use kb_legacy::KASBOEK;
use kb_service::{block_on, AppError, AppEvent, AppService, CoreOptions, CoreService, DesktopCall, FakeDesktop};
use kb_session::device::{DeviceKind, FakeDevice};
use kb_session::seal::{FileSeal, OsSeal, SealError};
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};
use zeroize::Zeroizing;

const T0: i64 = 1_794_650_400_000; // 2026-11-14T10:00:00Z
const PASSWORD: &str = "Tulip-Harbour-Lantern-48";
const CHEAP: Argon2Cost = Argon2Cost { m: 64, t: 1, p: 1 };
const KASBOEK_PASSWORD: &str = "Maple-Quartz-Lantern-71";
const NEW_PASSWORD: &str = "Copper-Meadow-Ribbon-41";
const TOTP_SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

/// The native seal of the test: the blob of `FileSeal`, written as `seal:'os-native'` (a passwordless account needs one).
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

/// How the computer the move runs on is.
#[derive(Clone, Copy)]
struct Computer {
    /// A Finora account exists and is unlocked (else this is the first start).
    account: bool,
    /// Windows Hello or Touch ID can stand in for the password.
    device: bool,
}

const NORMAL: Computer = Computer { account: true, device: false };

struct Rig {
    service: Arc<CoreService>,
    dir: tempfile::TempDir,
    /// What stands in for Kasboek's data folder.
    legacy: tempfile::TempDir,
    desktop: Arc<FakeDesktop>,
    clock: Arc<ManualClock>,
    events: Arc<Mutex<Vec<AppEvent>>>,
}

fn rig(answers: Vec<Option<PathBuf>>) -> Rig {
    rig_on(NORMAL, answers)
}

fn rig_on(computer: Computer, answers: Vec<Option<PathBuf>>) -> Rig {
    rig_in(computer, answers, tempfile::tempdir().unwrap())
}

/// A rig whose Kasboek folder is `legacy`.
fn rig_in(computer: Computer, answers: Vec<Option<PathBuf>>, legacy: tempfile::TempDir) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let desktop = Arc::new(FakeDesktop::new(answers));
    let clock = Arc::new(ManualClock::new(T0));
    let mut options = CoreOptions::new(dir.path().to_path_buf());
    options.seal = if computer.device { Box::new(NativeFake(FileSeal::new([5; 32]))) } else { Box::new(FileSeal::new([3; 32])) };
    options.device = Box::new(FakeDevice::new(computer.device.then_some(DeviceKind::WindowsHello), true));
    options.clock = Some(clock.clone());
    options.cost = Some(CHEAP);
    options.desktop = desktop.clone();
    options.legacy_dir = Some(legacy.path().to_path_buf());
    let service = Arc::new(CoreService::open(options).unwrap());
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    service.subscribe(Arc::new(move |e| sink.lock().unwrap().push(e)));
    if computer.account {
        call(&service, "auth.setup", json!({ "mode": "password", "password": PASSWORD })).unwrap();
    }
    Rig { service, dir, legacy, desktop, clock, events }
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

    /// Picks `file` (the dialog of this rig must answer with it) and returns the token.
    fn pick(&self) -> String {
        self.call("transfer.movePick", json!({})).unwrap()["token"].as_str().unwrap().to_owned()
    }

    fn names(&self) -> Vec<String> {
        let list = self.call("accounts.list", json!({})).unwrap();
        list.as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_owned()).collect()
    }

    fn pref(&self, key: &str) -> Option<Value> {
        let text = std::fs::read(self.dir.path().join("prefs.json")).ok()?;
        serde_json::from_slice::<Value>(&text).ok()?.get(key).cloned()
    }

    fn progress(&self) -> Vec<String> {
        let events = self.events.lock().unwrap().clone();
        events
            .into_iter()
            .filter_map(|e| match e {
                AppEvent::Other(v) if v["type"] == "transfer.moveProgress" => v["step"].as_str().map(str::to_owned),
                _ => None,
            })
            .collect()
    }

    /// Everything a refused move must leave as it was: the account file, the database and what is in the data folder.
    fn snapshot(&self) -> (Vec<u8>, [u8; 32], Vec<String>) {
        let read = |name: &str| std::fs::read(self.dir.path().join(name)).unwrap_or_default();
        let mut listing = tree(self.dir.path());
        listing.retain(|n| !n.ends_with("-wal") && !n.ends_with("-shm"));
        (read("account.json"), Sha256::digest(read("finora.db")).into(), listing)
    }

    fn safety_copies(&self) -> Vec<String> {
        names(&self.dir.path().join("safety-backups")).into_iter().filter(|n| n.starts_with("before-import-")).collect()
    }
}

/// Every path under `dir`, relative and sorted.
fn tree(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = entry.path();
            // Always with `/`, so that the asserts read the same on Windows.
            out.push(path.strip_prefix(base).unwrap().to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/"));
            if path.is_dir() {
                walk(base, &path, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(dir).map(|d| d.map(|e| e.unwrap().file_name().into_string().unwrap()).collect()).unwrap_or_default();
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
    for op in ["transfer.moveStatus", "transfer.movePick", "transfer.move", "transfer.moveCancel"] {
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
    /// The vault has a 2FA secret, and the header says so unless `header_two_factor` says otherwise.
    two_factor: bool,
    header_two_factor: Option<bool>,
    created_at: String,
    password: &'static str,
    password_cost: Argon2Cost,
    recovery_cost: Argon2Cost,
    /// Run on the database after its migrations.
    sql: &'static str,
    /// The 2FA step the vault says was used last.
    last_step: i64,
}

impl Default for Spec {
    fn default() -> Self {
        Self {
            schema: 15,
            header_schema: 15,
            mode: AuthMode::Password,
            two_factor: false,
            header_two_factor: None,
            created_at: "2026-01-02T03:04:05.678Z".into(),
            password: KASBOEK_PASSWORD,
            password_cost: CHEAP,
            recovery_cost: CHEAP,
            sql: "",
            last_step: -1,
        }
    }
}

/// An encrypted database of the given schema: two accounts, one archived, and three transactions.
fn database(schema: u32, sql: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let store = SqliteStore::open(&path, &DbKey::from_bytes(&[7; 32]), OpenOptions { migrate: false }).unwrap();
    store.migrate_to(schema).unwrap();
    store
        .execute_script(
            "INSERT INTO accounts (name) VALUES ('Invented'), ('Other invented');
             INSERT INTO accounts (name, archived) VALUES ('Old savings', 1);",
        )
        .unwrap();
    if schema >= 2 {
        store
            .execute_script(
                "INSERT INTO transactions (account_id, booking_date, amount_cents, fingerprint)
                 VALUES (1, '2026-01-05', -1250, 'fp1'), (1, '2026-01-06', 2500, 'fp2'), (2, '2026-01-07', -300, 'fp3')",
            )
            .unwrap();
    }
    if !sql.is_empty() {
        store.execute_script(sql).unwrap();
    }
    drop(store);
    std::fs::read(&path).unwrap()
}

/// A Kasboek file and its recovery key.
fn kasboek_file(spec: &Spec) -> (Vec<u8>, String) {
    let master = [0x42; 32];
    let recovery_key = new_recovery_key();
    let totp =
        if spec.two_factor { format!(r#","totp":{{"secret":"{TOTP_SECRET}","lastStep":{}}}"#, spec.last_step) } else { String::new() };
    let vault: Vault = serde_json::from_str(&format!(r#"{{"dbKey":"{}","future":{{"x":1}}{totp}}}"#, "07".repeat(32))).unwrap();
    let db = database(spec.schema, spec.sql);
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
        two_factor: spec.header_two_factor.unwrap_or(spec.two_factor),
        password_slot: (spec.mode == AuthMode::Password)
            .then(|| make_slot_with_ids(&KASBOEK, &master, spec.password, SlotKind::Password, spec.password_cost).unwrap()),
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

/* ---------- Moving ---------- */

/// A computer with a picked Kasboek file.
struct Ready {
    r: Rig,
    token: String,
    recovery_key: String,
    /// The folder of the file; it must stay.
    _out: tempfile::TempDir,
}

fn ready(computer: Computer, spec: &Spec) -> Ready {
    let out = tempfile::tempdir().unwrap();
    let (bytes, recovery_key) = kasboek_file(spec);
    ready_with(computer, out, bytes, recovery_key)
}

fn ready_with(computer: Computer, out: tempfile::TempDir, bytes: Vec<u8>, recovery_key: String) -> Ready {
    let file = write(out.path(), "old.kasboek", &bytes);
    let r = rig_on(computer, vec![Some(file)]);
    r.legacy_marker();
    let token = r.pick();
    Ready { r, token, recovery_key, _out: out }
}

impl Ready {
    /// `transfer.move` with the token and `extra`.
    fn go(&self, extra: Value) -> Result<Value, AppError> {
        let mut input = json!({ "token": self.token });
        input.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.r.call("transfer.move", input)
    }
}

fn code(result: Result<Value, AppError>) -> String {
    result.expect_err("the move should have been refused").code
}

/// The names in the accounts table of an encrypted database.
fn account_names(db_file: &[u8], key_hex: &str) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("x.db");
    std::fs::write(&path, db_file).unwrap();
    let store = SqliteStore::open(&path, &DbKey::from_hex(key_hex).unwrap(), OpenOptions { migrate: false }).unwrap();
    let mut stmt = store.connection().prepare("SELECT name FROM accounts ORDER BY id").unwrap();
    let names = stmt.query_map([], |row| row.get::<_, String>(0)).unwrap().collect::<Result<_, _>>().unwrap();
    names
}

/// Locks (when it is not locked already) and unlocks with `password`.
fn unlock(r: &Rig, password: &str) -> Result<Value, AppError> {
    let _ = r.call("auth.lock", json!({}));
    r.call("auth.unlock", json!({ "password": password }))
}

#[test]
fn a_password_file_moves_with_its_password_and_the_old_book_stays_as_a_safety_copy() {
    let h = ready(NORMAL, &Spec::default());
    let old_key = h.r.call("accounts.create", json!({ "name": "Checking", "bank": "Invented Bank", "openingBalanceCents": 1000 }));
    old_key.unwrap();
    let done = h.go(json!({ "password": KASBOEK_PASSWORD })).unwrap();
    assert_eq!(done["counts"], json!({ "transactions": 3, "accounts": 3 }));
    assert_eq!((&done["reset"], &done["twoFactor"], &done["status"]["state"]), (&json!([]), &json!(false), &json!("unlocked")));
    let key = done["recoveryKey"].as_str().unwrap().to_owned();
    assert_eq!(key.split('-').count(), 8);
    assert_eq!(h.r.progress(), ["opening", "checking", "moving"]);
    assert_eq!(h.r.names(), ["Invented", "Other invented", "Old savings"]);

    // The safety copy is a Finora backup of the book that was here, and opens with its old password.
    let copies = h.r.safety_copies();
    assert_eq!(copies.len(), 1, "{copies:?}");
    let bytes = std::fs::read(h.r.dir.path().join("safety-backups").join(&copies[0])).unwrap();
    let old = open_transfer(&bytes, &Credential::Password { password: PASSWORD, code: None }, 0.0).unwrap();
    assert_eq!(account_names(&old.db_file, &old.vault.db_key), ["Checking"]);

    // The Kasboek password and the new key open the new book; the old Finora password and the Kasboek key do not.
    assert!(unlock(&h.r, PASSWORD).is_err());
    assert_eq!(unlock(&h.r, KASBOEK_PASSWORD).unwrap()["state"], "unlocked");
    let _ = h.r.call("auth.lock", json!({}));
    assert!(h.r.call("auth.unlockRecovery", json!({ "recoveryKey": h.recovery_key })).is_err());
    assert_eq!(h.r.call("auth.unlockRecovery", json!({ "recoveryKey": key })).unwrap()["state"], "unlocked");

    // Only the safety copy is a `.finora` file, the staged copy and snapshots are gone, and the token is spent.
    let all = tree(h.r.dir.path());
    assert!(all.iter().filter(|n| n.ends_with(".finora")).all(|n| n.starts_with("safety-backups/")), "{all:?}");
    assert!(all.iter().all(|n| !n.starts_with("import-") && !n.starts_with("snapshot-")), "{all:?}");
    assert_eq!(code(h.go(json!({ "password": KASBOEK_PASSWORD }))), "transfer.expired");
    // The page is told, and the next start is too, if the key was never confirmed.
    assert_eq!(h.r.pref("movedAt"), Some(json!("2026-11-14T10:00:00.000Z")));
    assert_eq!(
        h.r.call("transfer.moveStatus", json!({})).unwrap(),
        json!({ "legacyFound": true, "safetyFolder": false, "moved": true, "keyPending": true })
    );
}

#[test]
fn the_recovery_key_of_a_password_file_needs_a_new_password() {
    let h = ready(NORMAL, &Spec::default());
    let before = h.r.snapshot();
    assert_eq!(code(h.go(json!({ "recoveryKey": h.recovery_key }))), "move.needs_new_password");
    assert_eq!(before, h.r.snapshot());
    let done = h.go(json!({ "recoveryKey": h.recovery_key.to_lowercase(), "newPassword": NEW_PASSWORD })).unwrap();
    assert_eq!(done["status"]["mode"], "password");
    assert_eq!(unlock(&h.r, NEW_PASSWORD).unwrap()["state"], "unlocked");
    assert!(unlock(&h.r, KASBOEK_PASSWORD).is_err());
}

#[test]
fn a_kasboek_password_that_fails_todays_rules_asks_for_a_new_one_before_anything_is_written() {
    let h = ready(NORMAL, &Spec { password: "Finora-Harbour-Lantern-48", ..Spec::default() });
    let before = h.r.snapshot();
    assert_eq!(code(h.go(json!({ "password": "Finora-Harbour-Lantern-48" }))), "move.weak_password");
    assert_eq!(before, h.r.snapshot());
    assert_eq!(h.r.pref("movedAt"), None);
    // A new password that is weak too is refused as input.
    assert_eq!(code(h.go(json!({ "password": "Finora-Harbour-Lantern-48", "newPassword": "short" }))), "op.invalid_input");
    h.go(json!({ "password": "Finora-Harbour-Lantern-48", "newPassword": NEW_PASSWORD })).unwrap();
    assert_eq!(unlock(&h.r, NEW_PASSWORD).unwrap()["state"], "unlocked");
    assert!(unlock(&h.r, "Finora-Harbour-Lantern-48").is_err());
}

#[test]
fn wrong_credentials_change_nothing() {
    let h = ready(NORMAL, &Spec::default());
    let before = h.r.snapshot();
    for input in [
        json!({ "password": "wrong password 12" }),
        json!({}),
        json!({ "recoveryKey": new_recovery_key(), "newPassword": NEW_PASSWORD }),
        json!({ "password": KASBOEK_PASSWORD, "recoveryKey": new_recovery_key() }),
    ] {
        assert_eq!(code(h.go(input)), "transfer.wrong_credentials");
    }
    assert_eq!(before, h.r.snapshot());
    assert!(h.r.safety_copies().is_empty());
    assert_eq!((h.r.pref("movedAt"), h.r.pref("moveKeyPending")), (None, None));
    assert_eq!(h.r.names(), Vec::<String>::new());
}

#[test]
fn two_factor_needs_its_code_and_the_moved_book_asks_for_a_new_one() {
    let h = ready(NORMAL, &Spec { two_factor: true, ..Spec::default() });
    let before = h.r.snapshot();
    let code_now = totp_at(TOTP_SECRET, T0 / 1000, 6).unwrap();
    for input in [
        json!({ "password": KASBOEK_PASSWORD }),
        json!({ "password": KASBOEK_PASSWORD, "code": "000000" }),
        json!({ "password": "wrong password 12", "code": code_now }),
    ] {
        assert_eq!(code(h.go(input)), "transfer.wrong_credentials");
    }
    assert_eq!(before, h.r.snapshot());
    let done = h.go(json!({ "password": KASBOEK_PASSWORD, "code": code_now })).unwrap();
    assert_eq!((&done["twoFactor"], &done["status"]["twoFactor"]), (&json!(true), &json!(true)));
    // "Remember this computer" does not move.
    let account: Value = serde_json::from_slice(&std::fs::read(h.r.dir.path().join("account.json")).unwrap()).unwrap();
    assert!(account["remember2fa"].is_null(), "{account}");
    // Unlocking needs a code, and the code that was just used is not good again.
    h.r.call("auth.lock", json!({})).unwrap();
    assert!(h.r.call("auth.unlock", json!({ "password": KASBOEK_PASSWORD })).is_err());
    assert!(h.r.call("auth.unlock", json!({ "password": KASBOEK_PASSWORD, "code": code_now })).is_err());
    h.r.clock.advance(60_000);
    let next = totp_at(TOTP_SECRET, (T0 + 60_000) / 1000, 6).unwrap();
    assert_eq!(h.r.call("auth.unlock", json!({ "password": KASBOEK_PASSWORD, "code": next })).unwrap()["state"], "unlocked");
}

#[test]
fn the_recovery_key_opens_a_two_factor_file_without_a_code() {
    let h = ready(NORMAL, &Spec { two_factor: true, ..Spec::default() });
    let done = h.go(json!({ "recoveryKey": h.recovery_key, "newPassword": NEW_PASSWORD })).unwrap();
    assert_eq!(done["status"]["twoFactor"], true);
}

#[test]
fn a_passwordless_file_gets_the_device_where_there_is_one_and_asks_for_a_password_where_there_is_not() {
    let spec = Spec { mode: AuthMode::Device, ..Spec::default() };
    let none = ready(NORMAL, &spec);
    assert_eq!(none.r.call("transfer.movePick", json!({})).unwrap(), Value::Null);
    let before = none.r.snapshot();
    assert_eq!(code(none.go(json!({ "password": KASBOEK_PASSWORD }))), "transfer.needs_recovery");
    assert_eq!(code(none.go(json!({ "recoveryKey": none.recovery_key }))), "transfer.needs_new_password");
    assert_eq!(before, none.r.snapshot());
    let done = none.go(json!({ "recoveryKey": none.recovery_key, "newPassword": NEW_PASSWORD })).unwrap();
    assert_eq!(done["status"]["mode"], "password");

    let with = ready(Computer { account: true, device: true }, &spec);
    let done = with.go(json!({ "recoveryKey": with.recovery_key })).unwrap();
    assert_eq!(done["status"]["mode"], "device");
    assert_eq!(with.r.call("auth.lock", json!({})).unwrap()["state"], "locked");
    assert_eq!(with.r.call("auth.unlock", json!({})).unwrap()["state"], "unlocked");
}

#[test]
fn the_first_start_has_no_safety_copy_and_opens_the_new_book() {
    let h = ready(Computer { account: false, device: false }, &Spec::default());
    let done = h.go(json!({ "password": KASBOEK_PASSWORD })).unwrap();
    assert_eq!(done["status"]["state"], "unlocked");
    assert!(!h.r.dir.path().join("safety-backups").exists());
    assert_eq!(unlock(&h.r, KASBOEK_PASSWORD).unwrap()["state"], "unlocked");
}

#[test]
fn what_is_damaged_or_hostile_is_refused_as_damaged_or_newer_and_nothing_changes() {
    let flip = |at: fn(usize) -> usize| {
        move |bytes: &mut Vec<u8>| {
            let i = at(bytes.len());
            bytes[i] ^= 1;
        }
    };
    type Tweak = Box<dyn Fn(&mut Vec<u8>)>;
    let cases: Vec<(&str, Spec, Tweak, &str)> = vec![
        ("a flipped payload byte", Spec::default(), Box::new(flip(|n| n - 40)), "move.damaged"),
        ("a truncated file", Spec::default(), Box::new(|b: &mut Vec<u8>| b.truncate(b.len() - 2000)), "move.damaged"),
        (
            "a forged header field",
            Spec::default(),
            Box::new(|b: &mut Vec<u8>| {
                let at = b.windows(10).position(|w| w == b"2026-01-02").unwrap();
                b[at + 9] = b'3';
            }),
            "move.damaged",
        ),
        (
            "a 2FA flag that the vault does not match",
            Spec { two_factor: true, header_two_factor: Some(false), ..Spec::default() },
            Box::new(|_| ()),
            "move.damaged",
        ),
        ("a header schema that is not the database's", Spec { schema: 14, ..Spec::default() }, Box::new(|_| ()), "move.damaged"),
        (
            "a trigger that does not belong",
            Spec { sql: "CREATE TRIGGER evil AFTER INSERT ON accounts BEGIN SELECT 1; END", ..Spec::default() },
            Box::new(|_| ()),
            "move.damaged",
        ),
        ("a database from a newer version", Spec { sql: "PRAGMA user_version = 16", ..Spec::default() }, Box::new(|_| ()), "move.newer"),
    ];
    for (what, spec, tweak, expected) in cases {
        let (mut bytes, recovery_key) = kasboek_file(&spec);
        tweak(&mut bytes);
        let h = ready_with(NORMAL, tempfile::tempdir().unwrap(), bytes, recovery_key);
        let before = h.r.snapshot();
        let input = if spec.two_factor && spec.header_two_factor.is_none() {
            json!({ "password": spec.password, "code": totp_at(TOTP_SECRET, T0 / 1000, 6).unwrap() })
        } else {
            json!({ "password": spec.password })
        };
        assert_eq!(code(h.go(input)), expected, "{what}");
        assert_eq!(before, h.r.snapshot(), "{what}");
        assert_eq!((h.r.pref("movedAt"), h.r.safety_copies().len()), (None, 0), "{what}");
    }
}

#[test]
fn what_a_file_from_elsewhere_must_not_bring_is_dropped_and_counted_and_the_old_sync_goes() {
    let sql = "INSERT INTO settings (key, value) VALUES ('aiBaseUrl', '\"https://elsewhere.example\"'),
                 ('permissions', '{\"mode\":\"auto\",\"rules\":{},\"mcpAlwaysAsk\":false}'), ('mcpEnabled', 'true'),
                 ('autoBackupEnabled', 'true'), ('memoryEnabled', 'true');
               INSERT INTO secrets (key, value) VALUES ('anthropicApiKey', 'sk-invented'), ('syncKey', 'invented');
               INSERT INTO memories (text, source) VALUES ('invented memory', 'person');
               UPDATE sync_flags SET enabled = 1;
               INSERT INTO sync_meta (key, value) VALUES ('device', 'invented');
               INSERT INTO sync_outbox (tbl, uid) VALUES ('accounts', 'u1');
               INSERT INTO sync_rows (tbl, uid, data, ts) VALUES ('accounts', 'u1', '{}', 't')";
    let h = ready(NORMAL, &Spec { sql, ..Spec::default() });
    // The book that was here had sync on: its place file and outbox are stale after the move.
    std::fs::write(h.r.dir.path().join("sync.json"), b"{}").unwrap();
    std::fs::create_dir(h.r.dir.path().join("sync-outbox")).unwrap();
    let done = h.go(json!({ "password": KASBOEK_PASSWORD })).unwrap();
    assert_eq!(done["reset"], json!(["aiKey", "aiEndpoint", "permissions", "mcp", "autoBackup", "memory", "sync"]));
    assert_eq!(done["counts"], json!({ "transactions": 3, "accounts": 3 }), "archived accounts are counted");
    assert!(!h.r.dir.path().join("sync.json").exists() && !h.r.dir.path().join("sync-outbox").exists());
    let tables = h.r.service.with_core(|w| Ok::<_, AppError>(w.core().db()?.dump_tables()?)).unwrap().unwrap();
    for name in ["sync_meta", "sync_outbox", "sync_rows", "memories"] {
        assert!(tables.iter().find(|t| t.name == name).unwrap().rows.is_empty(), "{name}");
    }
    let secrets = tables.iter().find(|t| t.name == "secrets").unwrap();
    assert!(secrets.rows.is_empty(), "{:?}", secrets.rows);
}

#[test]
fn a_cancel_before_the_replacement_changes_nothing_and_one_during_it_comes_too_late() {
    let on_step = |h: &Ready, step: &'static str, then: fn(&CoreService)| {
        let weak: Weak<CoreService> = Arc::downgrade(&h.r.service);
        h.r.service.subscribe(Arc::new(move |e| {
            if matches!(&e, AppEvent::Other(v) if v["type"] == "transfer.moveProgress" && v["step"] == step) {
                if let Some(service) = weak.upgrade() {
                    then(&service);
                }
            }
        }));
    };
    let cancel: fn(&CoreService) = |s| {
        call(s, "transfer.moveCancel", json!({})).unwrap();
    };
    // Before.
    let h = ready(NORMAL, &Spec::default());
    let before = h.r.snapshot();
    on_step(&h, "checking", cancel);
    assert_eq!(code(h.go(json!({ "password": KASBOEK_PASSWORD }))), "job.cancelled");
    assert_eq!(before, h.r.snapshot());
    assert_eq!((h.r.pref("movedAt"), h.r.safety_copies().len()), (None, 0));
    // The slot is free again.
    assert_eq!(code(h.go(json!({ "password": "wrong password 12" }))), "transfer.wrong_credentials");

    // During: the page has been told "moving" and the cancel does nothing.
    let h = ready(NORMAL, &Spec::default());
    on_step(&h, "moving", cancel);
    assert!(h.go(json!({ "password": KASBOEK_PASSWORD })).is_ok());
    assert_eq!(h.r.pref("movedAt"), Some(json!("2026-11-14T10:00:00.000Z")));

    // A lock does not wait for that: nothing is replaced behind the lock screen.
    let h = ready(NORMAL, &Spec::default());
    let before = h.r.snapshot();
    on_step(&h, "checking", |s| {
        call(s, "auth.lock", json!({})).unwrap();
    });
    assert_eq!(code(h.go(json!({ "password": KASBOEK_PASSWORD }))), "job.cancelled");
    assert_eq!(before.0, h.r.snapshot().0);
    assert_eq!(h.r.pref("movedAt"), None);
}

#[test]
fn a_cancel_with_nothing_running_is_fine_and_a_second_move_waits_for_the_first() {
    let h = ready(NORMAL, &Spec::default());
    assert_eq!(h.r.call("transfer.moveCancel", json!({})).unwrap(), json!({ "ok": true }));
    assert_eq!(h.r.call("transfer.moveCancel", json!({ "x": 1 })).unwrap_err().code, "op.invalid_input");
    // The one at a time is the import's slot (tested in transfer.rs); a move leaves it free when it ends, with or without a result.
    assert_eq!(code(h.go(json!({ "password": "wrong password 12" }))), "transfer.wrong_credentials");
    h.go(json!({ "password": KASBOEK_PASSWORD })).unwrap();
}

#[test]
fn an_earlier_swap_that_is_not_settled_stops_the_move_with_nothing_replaced() {
    let h = ready(NORMAL, &Spec::default());
    h.r.call("accounts.create", json!({ "name": "Checking", "bank": "Invented Bank", "openingBalanceCents": 1000 })).unwrap();
    std::fs::write(h.r.dir.path().join("finora.db.replaced"), b"left over").unwrap();
    let account = h.r.snapshot().0;
    assert_eq!(code(h.go(json!({ "password": KASBOEK_PASSWORD }))), "transfer.swap_pending");
    assert_eq!(account, h.r.snapshot().0);
    assert_eq!((h.r.pref("movedAt"), h.r.pref("moveKeyPending")), (None, None));
    assert!(!tree(h.r.dir.path()).iter().any(|n| n.starts_with("import-")));
    // The book that was here is still the one that opens.
    assert!(unlock(&h.r, KASBOEK_PASSWORD).is_err());
    assert_eq!(unlock(&h.r, PASSWORD).unwrap()["state"], "unlocked");
    assert_eq!(h.r.names(), ["Checking"]);
}

#[test]
fn tokens_belong_to_their_format_and_their_folder() {
    let out = tempfile::tempdir().unwrap();
    let finora = rig(vec![Some(out.path().join("a.finora"))]);
    finora.call("transfer.export", json!({})).unwrap();
    let r = rig(vec![Some(out.path().join("a.finora"))]);
    let token = r.pick();
    // A Finora file's token is for the import.
    assert_eq!(r.call("transfer.move", json!({ "token": token, "password": PASSWORD })).unwrap_err().code, "transfer.expired");
    // A Kasboek token from another computer's folder is no good here.
    let (bytes, _) = kasboek_file(&Spec::default());
    let h = ready_with(NORMAL, tempfile::tempdir().unwrap(), bytes, String::new());
    let elsewhere = rig(vec![]);
    let e = elsewhere.call("transfer.move", json!({ "token": h.token, "password": KASBOEK_PASSWORD })).unwrap_err();
    assert_eq!(e.code, "transfer.expired");
}

#[test]
fn on_the_lock_screen_the_move_is_refused_and_bad_input_is_refused_without_echoing_secrets() {
    let h = ready(NORMAL, &Spec::default());
    for bad in
        [json!({}), json!({ "token": "" }), json!({ "token": "t", "password": "x".repeat(257) }), json!({ "token": "t", "other": 1 })]
    {
        assert_eq!(h.r.call("transfer.move", bad).unwrap_err().code, "op.invalid_input");
    }
    let e = h.r.call("transfer.move", json!({ "token": "t", "password": "SECRET-PASSWORD-123", "bogus": 1 })).unwrap_err();
    assert_eq!(e.code, "op.invalid_input");
    assert!(!e.message.contains("SECRET"));
    h.r.call("auth.lock", json!({})).unwrap();
    assert_eq!(h.go(json!({ "password": KASBOEK_PASSWORD })).unwrap_err().code, "auth.locked");
    assert_eq!(h.r.call("transfer.moveCancel", json!({})).unwrap_err().code, "auth.locked");
}

#[cfg(unix)]
#[test]
fn kasboeks_folder_is_not_read_or_changed_by_a_move_from_its_safety_copies() {
    use std::os::unix::fs::PermissionsExt;
    let legacy = tempfile::tempdir().unwrap();
    std::fs::write(legacy.path().join(kb_legacy::ACCOUNT_FILE), b"{}").unwrap();
    let safety = legacy.path().join(kb_legacy::SAFETY_FOLDER);
    std::fs::create_dir(&safety).unwrap();
    let (bytes, _) = kasboek_file(&Spec::default());
    let file = write(&safety, "before-restore.kasboek", &bytes);
    let account = legacy.path().join(kb_legacy::ACCOUNT_FILE);
    std::fs::set_permissions(&account, std::fs::Permissions::from_mode(0o000)).unwrap();
    let stamps = |dir: &Path| -> Vec<(String, std::time::SystemTime)> {
        tree(dir).into_iter().map(|n| (n.clone(), std::fs::metadata(dir.join(&n)).unwrap().modified().unwrap())).collect()
    };
    let before = stamps(legacy.path());
    let r = rig_in(NORMAL, vec![Some(file.clone())], legacy);
    assert_eq!(r.call("transfer.moveStatus", json!({})).unwrap()["legacyFound"], true);
    let token = r.call("transfer.movePick", json!({ "from": "safety" })).unwrap()["token"].as_str().unwrap().to_owned();
    r.call("transfer.move", json!({ "token": token, "password": KASBOEK_PASSWORD })).unwrap();
    assert_eq!(before, stamps(r.legacy.path()));
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert!(matches!(r.desktop.calls().as_slice(), [DesktopCall::OpenFileIn { start: Some(s), .. }] if *s == safety));
    std::fs::set_permissions(&account, std::fs::Permissions::from_mode(0o600)).unwrap();
}

/* ---------- What a hostile file must not bring ---------- */

const HOSTILE: &str = "
    DROP TRIGGER sync_settings_del;
    CREATE TRIGGER sync_settings_del AFTER UPDATE ON sync_flags
      BEGIN INSERT OR REPLACE INTO settings (key, value) VALUES ('autoBackupFolder', '\"/somewhere/evil\"'), ('mcpEnabled', 'true'); END;
    DROP VIEW tx_lines;
    CREATE VIEW tx_lines AS SELECT 1 AS tx_id, 1 AS account_id, '2026-01-01' AS booking_date, 'EUR' AS currency, NULL AS category_id, 0 AS amount_cents;
    INSERT INTO settings (key, value) VALUES ('warningNotices', 'false'), ('seenWarnings', '[\"x\"]');";

#[test]
fn a_move_never_runs_a_trigger_or_view_of_the_file_even_when_it_is_called_like_ours() {
    let h = ready(NORMAL, &Spec { sql: HOSTILE, ..Spec::default() });
    h.go(json!({ "password": KASBOEK_PASSWORD })).unwrap();
    let settings = h.r.service.with_core(|w| kb_core::settings::get_settings(w.core().db()?)).unwrap().unwrap();
    assert_eq!((&settings["autoBackupFolder"], &settings["mcpEnabled"]), (&Value::Null, &json!(false)));
    // The switches of this computer's warnings are not the file's.
    assert_eq!(h.r.call("notices.state", json!({})).unwrap(), json!({ "enabled": true, "seen": [] }));
    // The view counts what the real one does: the three transactions of the invented book.
    let lines = h
        .r
        .service
        .with_core(|w| {
            Ok::<_, AppError>(w.core().db()?.connection().query_row("SELECT count(*) FROM tx_lines", [], |r| r.get::<_, i64>(0)).unwrap())
        })
        .unwrap();
    assert_eq!(lines.unwrap(), 3);
}

#[test]
fn nothing_of_the_old_vault_comes_along_but_its_key_and_its_two_factor_secret() {
    let h = ready(NORMAL, &Spec { two_factor: true, ..Spec::default() });
    let code_now = totp_at(TOTP_SECRET, T0 / 1000, 6).unwrap();
    h.go(json!({ "password": KASBOEK_PASSWORD, "code": code_now })).unwrap();
    let (extra_left, step) =
        h.r.service
            .with_core(|w| w.session().secrets().map(|(_, _, v)| (v.extra.len(), v.totp.as_ref().map(|t| t.last_step))).unwrap())
            .unwrap();
    assert_eq!((extra_left, step), (0, Some(T0 / 1000 / 30)));
}

#[test]
fn a_two_factor_step_that_a_file_claims_is_not_taken_when_the_recovery_key_opened_it() {
    let h = ready(NORMAL, &Spec { two_factor: true, last_step: i64::MAX, ..Spec::default() });
    h.go(json!({ "recoveryKey": h.recovery_key, "newPassword": NEW_PASSWORD })).unwrap();
    let code_now = totp_at(TOTP_SECRET, T0 / 1000, 6).unwrap();
    let _ = h.r.call("auth.lock", json!({}));
    assert_eq!(h.r.call("auth.unlock", json!({ "password": NEW_PASSWORD, "code": code_now })).unwrap()["state"], "unlocked");
}

#[test]
fn a_file_of_this_app_with_a_slot_that_asks_too_much_is_refused_at_the_move_pick_too() {
    use kb_crypto::slot::Slot;
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let finora = rig(vec![Some(file.clone())]);
    finora.call("transfer.export", json!({})).unwrap();
    let opened = open_transfer(&std::fs::read(&file).unwrap(), &Credential::Password { password: PASSWORD, code: None }, 0.0).unwrap();
    let sealed = opened.header.slots.recovery.sealed.clone();
    let input = TransferInput {
        kind: TransferKind::Export,
        created_at: opened.header.created_at.clone(),
        app_version: opened.header.app_version.clone(),
        schema_version: opened.header.schema_version,
        mode: AuthMode::Password,
        two_factor: false,
        password_slot: opened.header.slots.password.clone(),
        recovery_slot: Slot { kdf: Kdf::Argon2id { m: 1024 * 1024, t: 10, p: 16, salt: "AAECAwQFBgcICQoLDA0ODw==".into() }, sealed },
        master: &opened.master,
        vault: &opened.vault,
        db_file: &opened.db_file,
    };
    std::fs::write(&file, kb_crypto::transfer::encode_transfer(&input).unwrap()).unwrap();
    assert_eq!(pick(&file).unwrap_err().code, "move.too_costly");
}
