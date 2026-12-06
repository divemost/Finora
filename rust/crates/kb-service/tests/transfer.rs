//! `transfer.*` and `backup.*` through the service: export and import between two data folders (password, recovery key,
//! 2FA, passwordless), what an import resets, the refusals, the retention tiers and local-time names on a fixed clock, the
//! automatic backups and their events, and a database replaced while another job runs. Everything here is invented data.
use kb_core::backup_tiers::{stamp, FixedZone, LocalZone};
use kb_crypto::slot::Argon2Cost;
use kb_crypto::transfer::{encode_transfer, open_transfer, AuthMode, Credential, TransferInput, TransferKind};
use kb_db::{Queries, Store};
use kb_service::{block_on, AppError, AppEvent, AppService, BackupTiming, CoreOptions, CoreService, FakeDesktop, JobCtx};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const T0: i64 = 1_794_650_400_000; // 2026-11-14T10:00:00Z
const PASSWORD_A: &str = "Tulip-Harbour-Lantern-48";
const PASSWORD_B: &str = "Copper-Meadow-Ribbon-41";

struct Rig {
    service: CoreService,
    dir: tempfile::TempDir,
    clock: Arc<ManualClock>,
    recovery_key: String,
    events: Arc<Mutex<Vec<AppEvent>>>,
}

fn rig_with(password: &str, answers: Vec<Option<PathBuf>>, tweak: impl FnOnce(&mut CoreOptions)) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new(T0));
    let mut options = CoreOptions::new(dir.path().to_path_buf());
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(clock.clone());
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.desktop = Arc::new(FakeDesktop::new(answers));
    options.backup_zone = Arc::new(FixedZone(0));
    tweak(&mut options);
    let service = CoreService::open(options).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    service.subscribe(Arc::new(move |e| sink.lock().unwrap().push(e)));
    let setup = call(&service, "auth.setup", json!({ "mode": "password", "password": password })).unwrap();
    let recovery_key = setup["recoveryKey"].as_str().unwrap().to_owned();
    Rig { service, dir, clock, recovery_key, events }
}

fn rig(password: &str, answers: Vec<Option<PathBuf>>) -> Rig {
    rig_with(password, answers, |_| {})
}

fn call(service: &CoreService, op: &str, input: Value) -> Result<Value, AppError> {
    block_on(service.invoke(op, input))
}

impl Rig {
    fn call(&self, op: &str, input: Value) -> Result<Value, AppError> {
        call(&self.service, op, input)
    }

    fn account(&self, name: &str) {
        self.call("accounts.create", json!({ "name": name, "bank": "Invented Bank", "openingBalanceCents": 1000 })).unwrap();
    }

    fn names(&self) -> Vec<String> {
        let list = self.call("accounts.list", json!({})).unwrap();
        list.as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_owned()).collect()
    }

    fn audit(&self) -> Vec<(String, String)> {
        self.service
            .with_core(|w| {
                let tables = w.core().db()?.dump_tables()?;
                let t = tables.iter().find(|t| t.name == "audit_log").unwrap();
                let (a, d) =
                    (t.columns.iter().position(|c| c == "action").unwrap(), t.columns.iter().position(|c| c == "details").unwrap());
                let text = |c: &kb_db::Cell| if let kb_db::Cell::Text(s) = c { s.clone() } else { String::new() };
                Ok::<_, AppError>(t.rows.iter().map(|r| (text(&r[a]), text(&r[d]))).collect())
            })
            .unwrap()
            .unwrap()
    }

    fn setting(&self, key: &'static str) -> Value {
        self.service.with_core(move |w| kb_core::settings::get_settings(w.core().db()?).map(|s| s[key].clone())).unwrap().unwrap()
    }

    fn set_settings(&self, patch: Value) {
        let Value::Object(map) = patch else { panic!() };
        self.service.with_core(move |w| kb_core::settings::update_settings(w.core().db()?, &map).map(|_| ())).unwrap().unwrap();
    }

    /// The row of the seen warnings as it is stored (`settings.get` does not return it).
    fn seen_row(&self) -> Option<String> {
        self.service.with_core(|w| Ok::<_, AppError>(w.core().db()?.setting_get("seenWarnings")?)).unwrap().unwrap()
    }

    fn set_seen_row(&self, keys: Value) {
        self.service
            .with_core(move |w| Ok::<_, AppError>(w.core().db()?.setting_set("seenWarnings", &keys.to_string())?))
            .unwrap()
            .unwrap();
    }

    fn files(&self, sub: &str) -> Vec<String> {
        names_in(&self.dir.path().join(sub))
    }

    fn events(&self) -> Vec<AppEvent> {
        self.events.lock().unwrap().clone()
    }
}

/// The files in a folder, sorted, without the `.partial` of a write that is going on.
fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> =
        std::fs::read_dir(dir).map(|d| d.map(|e| e.unwrap().file_name().into_string().unwrap()).collect()).unwrap_or_default();
    names.retain(|n| !n.ends_with(".partial"));
    names.sort();
    names
}

/// Exports `from` to a file in `dir` (the desktop of `from` must answer with that path).
fn export(from: &Rig, file: &Path) -> Value {
    let done = from.call("transfer.export", json!({})).unwrap();
    assert_eq!(done["file"], file.to_string_lossy().as_ref());
    done
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !ok() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn export_then_import_moves_the_data_and_the_login() {
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    a.account("Checking");
    export(&a, &file);
    assert_eq!(&std::fs::read(&file).unwrap()[..8], b"FINORA02");
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&file).unwrap().permissions()) & 0o777, 0o600);
    // No `.partial` or snapshot is left, and the audit entry has no details.
    assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 1);
    assert!(a.files("").iter().all(|n| !n.starts_with("snapshot-")));
    assert_eq!(a.audit().last().unwrap(), &("transfer.export".to_owned(), "{}".to_owned()));

    let b = rig(PASSWORD_B, vec![Some(file.clone())]);
    b.account("Other");
    let picked = b.call("transfer.pick", json!({})).unwrap();
    assert_eq!(picked["fileName"], "a.finora");
    assert_eq!(picked["kind"], "export");
    assert_eq!(picked["mode"], "password");
    assert_eq!(picked["hasPassword"], true);
    assert_eq!(picked["twoFactor"], false);
    assert_eq!(picked["needsNewPassword"], false);
    let token = picked["token"].as_str().unwrap();

    let done = b.call("transfer.import", json!({ "token": token, "password": PASSWORD_A })).unwrap();
    assert_eq!(done["status"]["state"], "unlocked");
    assert_eq!(done["status"]["recovered"], false);
    assert_eq!(b.names(), ["Checking"]);
    // A safety copy of what was here is kept, the import is in the audit log, and nothing is left over.
    assert_eq!(b.files("safety-backups").len(), 1);
    assert!(b.files("safety-backups")[0].starts_with("before-import-2026-11-14_100000"));
    assert!(b.audit().contains(&("transfer.import".to_owned(), "{}".to_owned())));
    assert!(b.files("").iter().all(|n| !n.starts_with("import-") && !n.starts_with("snapshot-") && !n.ends_with(".replaced")));
    // The login is the one of the file.
    call(&b.service, "auth.lock", json!({})).unwrap();
    assert_eq!(call(&b.service, "auth.unlock", json!({ "password": PASSWORD_B })).unwrap_err().code, "auth.failed");
    call(&b.service, "auth.unlock", json!({ "password": PASSWORD_A })).unwrap();
    assert_eq!(b.names(), ["Checking"]);
    // The token is spent.
    assert_eq!(b.call("transfer.import", json!({ "token": token, "password": PASSWORD_A })).unwrap_err().code, "transfer.expired");
}

#[test]
fn wrong_credentials_change_nothing_and_the_recovery_key_works() {
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    a.account("Checking");
    export(&a, &file);
    let b = rig(PASSWORD_B, vec![Some(file.clone())]);
    b.account("Other");
    let token = b.call("transfer.pick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
    for input in [
        json!({ "token": token, "password": "wrong password 12" }),
        json!({ "token": token }),
        json!({ "token": token, "recoveryKey": "ABCD-EFGH-JKLM-NPQR-STUV-WXYZ-2345-6723" }),
    ] {
        assert_eq!(b.call("transfer.import", input).unwrap_err().code, "transfer.wrong_credentials");
    }
    assert_eq!(b.call("transfer.import", json!({ "token": "nope", "password": PASSWORD_A })).unwrap_err().code, "transfer.expired");
    assert_eq!(b.names(), ["Other"]);
    assert!(b.files("").iter().all(|n| !n.starts_with("import-")));
    assert!(b.files("safety-backups").is_empty());

    // The recovery key as typed (lower case), and the password is then the one to change.
    let key = a.recovery_key.to_lowercase();
    let done = b.call("transfer.import", json!({ "token": token, "recoveryKey": key })).unwrap();
    assert_eq!(done["status"]["recovered"], true);
    assert_eq!(b.names(), ["Checking"]);
}

#[test]
fn two_factor_needs_the_code_unless_the_recovery_key_is_used() {
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone()), Some(file.clone())]);
    a.account("Checking");
    let secret = a.call("auth.totpBegin", json!({})).unwrap()["secret"].as_str().unwrap().replace(' ', "");
    let code = kb_crypto::totp::totp_at(&secret, T0 / 1000, 6).unwrap();
    a.call("auth.totpEnable", json!({ "code": code })).unwrap();
    export(&a, &file);

    let b = rig(PASSWORD_B, vec![Some(file.clone())]);
    let picked = b.call("transfer.pick", json!({})).unwrap();
    assert_eq!(picked["twoFactor"], true);
    let token = picked["token"].as_str().unwrap();
    for input in [
        json!({ "token": token, "password": PASSWORD_A }),
        json!({ "token": token, "password": PASSWORD_A, "code": "000000" }),
        json!({ "token": token, "password": "wrong password 12", "code": code }),
    ] {
        assert_eq!(b.call("transfer.import", input).unwrap_err().code, "transfer.wrong_credentials");
    }
    let done = b.call("transfer.import", json!({ "token": token, "password": PASSWORD_A, "code": code })).unwrap();
    assert_eq!(done["status"]["twoFactor"], true);

    let c = rig(PASSWORD_B, vec![Some(file.clone())]);
    let token = c.call("transfer.pick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
    c.call("transfer.import", json!({ "token": token, "recoveryKey": a.recovery_key })).unwrap();
}

#[test]
fn files_that_are_not_exports_are_refused_with_their_own_codes() {
    let out = tempfile::tempdir().unwrap();
    let write = |name: &str, bytes: &[u8]| {
        let p = out.path().join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    };
    let files = [
        (write("text.finora", b"just some text, not an export"), "transfer.not_finora"),
        (write("empty.finora", b""), "transfer.not_finora"),
        (write("short.finora", b"FINORA02\0\0\0\x00"), "transfer.corrupt"),
        (write("json.finora", b"FINORA02\0\0\0\x03{} \0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0"), "transfer.unsupported"),
    ];
    let b = rig(PASSWORD_B, files.iter().map(|(p, _)| Some(p.clone())).collect());
    for (_, code) in &files {
        assert_eq!(b.call("transfer.pick", json!({})).unwrap_err().code, *code);
    }
    // A dialog that was cancelled picks nothing.
    assert_eq!(b.call("transfer.pick", json!({})).unwrap(), Value::Null);
}

#[test]
fn an_import_drops_what_a_file_from_elsewhere_must_not_bring() {
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    a.set_settings(json!({
        "aiBaseUrl": "https://elsewhere.example",
        "autoBackupEnabled": true,
        "autoBackupFolder": "/somewhere/else",
        "hideAccountNumbers": false,
        "assistantEnabled": true,
        "permissions": { "mode": "auto", "rules": {}, "mcpAlwaysAsk": false },
        "memoryEnabled": false,
    }));
    a.set_seen_row(json!(["budget:2026-11:3:over"]));
    assert_eq!(a.seen_row().as_deref(), Some(r#"["budget:2026-11:3:over"]"#));
    export(&a, &file);

    // This computer has the assistant off: an import never switches it on.
    let b = rig(PASSWORD_B, vec![Some(file.clone()), Some(file.clone())]);
    b.set_settings(json!({ "assistantEnabled": false }));
    let token = b.call("transfer.pick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
    let done = b.call("transfer.import", json!({ "token": token, "password": PASSWORD_A })).unwrap();
    let reset: Vec<&str> = done["reset"].as_array().unwrap().iter().map(|v| v.as_str().unwrap()).collect();
    assert_eq!(reset, ["aiEndpoint", "permissions", "autoBackup", "memory"]);
    assert_eq!(b.setting("assistantEnabled"), false);
    assert_eq!(b.setting("aiBaseUrl"), Value::Null);
    assert_eq!(b.setting("autoBackupEnabled"), false);
    assert_eq!(b.setting("autoBackupFolder"), Value::Null);
    assert_eq!(b.setting("hideAccountNumbers"), true);
    assert_eq!(b.setting("memoryEnabled"), true);
    assert_eq!(b.setting("permissions")["mode"], "ask");
    // Which warnings were seen belongs to this computer: a file cannot silence them.
    assert_eq!(b.seen_row(), None);

    // With it on, the value in the file stays (here: on).
    let c = rig(PASSWORD_B, vec![Some(file.clone())]);
    let token = c.call("transfer.pick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
    c.call("transfer.import", json!({ "token": token, "password": PASSWORD_A })).unwrap();
    assert_eq!(c.setting("assistantEnabled"), true);
}

#[test]
fn a_passwordless_export_asks_for_a_password_where_there_is_no_device() {
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let device_file = out.path().join("device.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    a.account("Checking");
    export(&a, &file);
    // The same data as a passwordless export (only the recovery slot).
    let opened = open_transfer(&std::fs::read(&file).unwrap(), &Credential::Password { password: PASSWORD_A, code: None }, 0.0).unwrap();
    let recovery_slot = opened.header.slots.recovery.clone();
    let bytes = encode_transfer(&TransferInput {
        kind: TransferKind::Export,
        created_at: "2026-11-14T10:00:00.000Z".into(),
        app_version: "0.0.0".into(),
        schema_version: opened.header.schema_version,
        mode: AuthMode::Device,
        two_factor: false,
        password_slot: None,
        recovery_slot,
        master: &opened.master,
        vault: &opened.vault,
        db_file: &opened.db_file,
    })
    .unwrap();
    std::fs::write(&device_file, bytes).unwrap();

    let b = rig(PASSWORD_B, vec![Some(device_file.clone())]);
    let picked = b.call("transfer.pick", json!({})).unwrap();
    assert_eq!(picked["mode"], "device");
    assert_eq!(picked["hasPassword"], false);
    assert_eq!(picked["needsNewPassword"], true);
    let token = picked["token"].as_str().unwrap();
    let input = |extra: Value| {
        let mut v = json!({ "token": token, "recoveryKey": a.recovery_key });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    };
    assert_eq!(b.call("transfer.import", input(json!({}))).unwrap_err().code, "transfer.needs_new_password");
    assert_eq!(b.call("transfer.import", input(json!({ "newPassword": "short" }))).unwrap_err().code, "op.invalid_input");
    let done = b.call("transfer.import", input(json!({ "newPassword": "Fresh-Meadow-Lantern-77" }))).unwrap();
    assert_eq!(done["status"]["mode"], "password");
    call(&b.service, "auth.lock", json!({})).unwrap();
    call(&b.service, "auth.unlock", json!({ "password": "Fresh-Meadow-Lantern-77" })).unwrap();
    assert_eq!(b.names(), ["Checking"]);
}

#[test]
fn the_page_names_a_backup_never_a_path() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().join("backups");
    std::fs::create_dir(&folder).unwrap();
    let b = rig(PASSWORD_B, vec![Some(folder.clone())]);
    b.account("Checking");
    assert_eq!(b.call("backup.pick", json!({ "name": "finora-backup-1.finora" })).unwrap_err().code, "backup.not_found");
    b.call("backup.chooseFolder", json!({})).unwrap();
    // A backup that is there can be picked, and imported.
    let made = b.call("backup.runNow", json!({})).unwrap();
    let name = Path::new(made["file"].as_str().unwrap()).file_name().unwrap().to_str().unwrap().to_owned();
    assert_eq!(name, "finora-backup-2026-11-14_100000.finora");
    std::fs::create_dir(folder.join("finora-backup-9.finora")).unwrap();
    std::fs::write(out.path().join("finora-backup-8.finora"), b"outside").unwrap();
    for bad in [
        "../finora-backup-8.finora",
        "..\\finora-backup-8.finora",
        "/etc/passwd",
        "finora-backup-8.finora/../finora-backup-8.finora",
        "finora-backup-1.finora",
        "finora-backup-9.finora",
        "finora-backup-.finora",
        "finora-export-2026-11-14_100000.finora",
        "finora-backup-2026-11-14_100000.finora.partial",
        "finora-backup-2026-11-14_100000.finora\n",
    ] {
        assert_eq!(b.call("backup.pick", json!({ "name": bad })).unwrap_err().code, "backup.not_found", "{bad:?}");
    }
    for bad in [json!({ "name": "" }), json!({ "name": "x".repeat(201) }), json!({}), json!({ "name": name, "path": "/x" })] {
        assert_eq!(b.call("backup.pick", bad).unwrap_err().code, "op.invalid_input");
    }
    let picked = b.call("backup.pick", json!({ "name": name })).unwrap();
    assert_eq!(picked["kind"], "backup");
    assert_eq!(picked["fileName"], name.as_str());
    b.account("Later");
    let done = b.call("transfer.import", json!({ "token": picked["token"], "password": PASSWORD_B })).unwrap();
    assert_eq!(done["status"]["state"], "unlocked");
    assert_eq!(b.names(), ["Checking"]);
}

#[test]
fn backups_are_thinned_out_by_tier_on_a_fixed_clock() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().to_path_buf();
    let b = rig(PASSWORD_B, vec![Some(folder.clone())]);
    b.call("backup.chooseFolder", json!({})).unwrap();
    const H: i64 = 3_600_000;
    const D: i64 = 24 * H;
    let zone = FixedZone(0);
    let seed = |ago: i64| {
        let name = format!("finora-backup-{}.finora", stamp(T0 - ago, &zone));
        std::fs::write(folder.join(&name), b"x").unwrap();
        name
    };
    let recent = [seed(H), seed(5 * H)];
    let daily_keep = seed(2 * D);
    let daily_drop = seed(2 * D + 2 * H);
    let monthly_keep = seed(40 * D);
    let monthly_drop = seed(41 * D);
    let ancient = seed(400 * D);
    // Someone else's files are never touched, listed, or counted.
    std::fs::write(folder.join("notes.txt"), b"mine").unwrap();
    std::fs::write(folder.join("finora-export-2026-01-01_000000.finora"), b"mine").unwrap();

    let made = b.call("backup.runNow", json!({})).unwrap();
    let new = Path::new(made["file"].as_str().unwrap()).file_name().unwrap().to_str().unwrap().to_owned();
    assert_eq!(new, "finora-backup-2026-11-14_100000.finora");
    let list = b.call("backup.list", json!({})).unwrap();
    let rows: Vec<(String, String)> =
        list.as_array().unwrap().iter().map(|e| (e["name"].as_str().unwrap().to_owned(), e["tier"].as_str().unwrap().to_owned())).collect();
    let tier = |t: &str| t.to_owned();
    assert_eq!(
        rows,
        [
            (new.clone(), tier("recent")),
            (recent[0].clone(), tier("recent")),
            (recent[1].clone(), tier("recent")),
            (daily_keep, tier("daily")),
            (monthly_keep, tier("monthly")),
        ]
    );
    assert_eq!(list[1]["createdAt"], "2026-11-14T09:00:00.000Z");
    assert!(list[0]["size"].as_u64().unwrap() > 1000);
    for gone in [daily_drop, monthly_drop, ancient] {
        assert!(!folder.join(gone).exists());
    }
    assert!(folder.join("notes.txt").exists() && folder.join("finora-export-2026-01-01_000000.finora").exists());
    // The status remembers the backup.
    let status = b.call("backup.status", json!({})).unwrap();
    assert_eq!(status["lastBackupAt"], "2026-11-14T10:00:00.000Z");
    assert_eq!(status["lastBackupFile"], made["file"]);
    assert_eq!(status["keep"], 10);
}

/// Europe/Amsterdam in 2026: daylight saving time from 2026-03-29T01:00Z to 2026-10-25T01:00Z.
struct Amsterdam;

impl LocalZone for Amsterdam {
    fn offset_minutes_at(&self, utc_ms: i64) -> i32 {
        if (1_774_746_000_000..1_792_890_000_000).contains(&utc_ms) {
            120
        } else {
            60
        }
    }
}

#[test]
fn file_names_follow_the_local_clock_through_a_daylight_saving_change() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().to_path_buf();
    let b = rig_with(PASSWORD_B, vec![Some(folder.clone()), Some(out.path().join("e.finora"))], |o| o.backup_zone = Arc::new(Amsterdam));
    b.call("backup.chooseFolder", json!({})).unwrap();
    let name_of = |made: Value| Path::new(made["file"].as_str().unwrap()).file_name().unwrap().to_str().unwrap().to_owned();
    // 2026-03-29T00:59:59Z is 01:59:59 in Amsterdam, a second later it is 03:00:00.
    b.clock.set(1_774_746_000_000 - 1000);
    assert_eq!(name_of(b.call("backup.runNow", json!({})).unwrap()), "finora-backup-2026-03-29_015959.finora");
    b.clock.set(1_774_746_000_000);
    assert_eq!(name_of(b.call("backup.runNow", json!({})).unwrap()), "finora-backup-2026-03-29_030000.finora");
    // Listing reads the names back as local time: both are exactly the instants they were made.
    let list = b.call("backup.list", json!({})).unwrap();
    assert_eq!(list[0]["createdAt"], "2026-03-29T01:00:00.000Z");
    assert_eq!(list[1]["createdAt"], "2026-03-29T00:59:59.000Z");
    // The save dialog proposes a name from the same clock.
    b.call("transfer.export", json!({})).unwrap();
}

#[test]
fn configure_auto_checks_its_input_and_keeps_the_other_settings() {
    let b = rig(PASSWORD_B, vec![]);
    for bad in [
        json!({}),
        json!({ "enabled": "yes" }),
        json!({ "enabled": false, "keep": 0 }),
        json!({ "enabled": false, "keep": 101 }),
        json!({ "enabled": false, "keep": 1.5 }),
        json!({ "enabled": false, "keep": "3" }),
        json!({ "enabled": false, "other": 1 }),
    ] {
        assert_eq!(b.call("backup.configureAuto", bad).unwrap_err().code, "op.invalid_input");
    }
    let status = b.call("backup.configureAuto", json!({ "enabled": false, "keep": 5.0 })).unwrap();
    assert_eq!(status, json!({ "autoEnabled": false, "folder": null, "keep": 5, "lastBackupAt": null, "lastBackupFile": null }));
    assert_eq!(b.call("backup.configureAuto", json!({ "enabled": false })).unwrap()["keep"], 5);
    assert_eq!(b.call("backup.runNow", json!({})).unwrap_err().code, "backup.no_folder");
    assert_eq!(b.call("backup.list", json!({})).unwrap(), json!([]));
    assert_eq!(b.call("backup.revealFolder", json!({})).unwrap(), json!({ "ok": false }));
    assert_eq!(b.call("backup.chooseFolder", json!({})).unwrap(), json!({ "folder": null }));
}

#[test]
fn a_missing_folder_is_skipped_by_the_scheduler_and_refused_by_run_now() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().join("unplugged");
    std::fs::create_dir(&folder).unwrap();
    let b = rig(PASSWORD_B, vec![Some(folder.clone())]);
    b.call("backup.chooseFolder", json!({})).unwrap();
    assert_eq!(b.call("backup.revealFolder", json!({})).unwrap(), json!({ "ok": true }));
    std::fs::remove_dir(&folder).unwrap();
    assert_eq!(b.call("backup.runNow", json!({})).unwrap_err().code, "backup.folder_missing");
    assert_eq!(b.call("backup.list", json!({})).unwrap(), json!([]));
    // Switching on makes no backup of a folder that is not there, and does not create it.
    b.call("backup.configureAuto", json!({ "enabled": true })).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert!(!folder.exists());
}

fn fast_timing() -> BackupTiming {
    let t = Duration::from_millis(40);
    BackupTiming { start: Duration::from_secs(3600), soon: t, after_change: t, check: Duration::from_secs(3600) }
}

#[test]
fn automatic_backups_follow_changes_tell_the_screens_and_stop_on_lock() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().join("backups");
    std::fs::create_dir(&folder).unwrap();
    let b = rig_with(PASSWORD_B, vec![Some(folder.clone())], |o| o.backup_timing = fast_timing());
    b.call("backup.chooseFolder", json!({})).unwrap();
    // Switching on makes the first backup straight away.
    b.call("backup.configureAuto", json!({ "enabled": true })).unwrap();
    wait_for("the first backup", || b.events().iter().any(|e| matches!(e, AppEvent::BackupCompleted { .. })));
    let first = names_in(&folder);
    assert_eq!(first, ["finora-backup-2026-11-14_100000.finora"]);
    assert!(b.events().contains(&AppEvent::BackupCompleted {
        file: folder.join(&first[0]).to_string_lossy().into_owned(),
        // The person switched it on: the screens say so. The ones that follow are the schedule's.
        automatic: false
    }));
    // The timers of the changes made so far (choosing the folder) run out first.
    std::thread::sleep(Duration::from_millis(300));

    // An important change (a delete) later makes another one soon; an ordinary change within the hour does not.
    b.clock.advance(5000);
    b.account("Checking");
    b.call("transactions.delete", json!({ "ids": [999] })).unwrap();
    let second = folder.join("finora-backup-2026-11-14_100005.finora").to_string_lossy().into_owned();
    wait_for("the backup after a change", || b.events().contains(&AppEvent::BackupCompleted { file: second.clone(), automatic: true }));
    assert_eq!(names_in(&folder).len(), 2);

    // A change right before the lock is saved by the lock itself, and the timer of this login ends there.
    b.clock.advance(5000);
    b.account("Savings");
    call(&b.service, "auth.lock", json!({})).unwrap();
    // The lock does not wait for the drive: the file is written by a thread of its own, the settings are noted before the lock.
    wait_for("the backup before the lock", || names_in(&folder).len() >= 3);
    let after_lock = names_in(&folder);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(names_in(&folder), after_lock);
    assert_eq!(&std::fs::read(folder.join(&after_lock[2])).unwrap()[..8], b"FINORA02");
    call(&b.service, "auth.unlock", json!({ "password": PASSWORD_B })).unwrap();
    assert_eq!(b.setting("lastBackupAt"), "2026-11-14T10:00:10.000Z");
    assert_eq!(b.setting("lastBackupFile"), folder.join(&after_lock[2]).to_string_lossy().as_ref());
    // The one made by the lock is the schedule's too.
    let last = folder.join(&after_lock[2]).to_string_lossy().into_owned();
    wait_for("the event of the backup before the lock", || {
        b.events().contains(&AppEvent::BackupCompleted { file: last.clone(), automatic: true })
    });
}

#[test]
fn a_backup_that_fails_says_so_without_naming_secrets() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().join("backups");
    std::fs::create_dir(&folder).unwrap();
    let b = rig_with(PASSWORD_B, vec![Some(folder.clone())], |o| o.backup_timing = fast_timing());
    b.call("backup.chooseFolder", json!({})).unwrap();
    b.set_settings(json!({ "autoBackupEnabled": true }));
    // The folder turns into a file: it is "there", but nothing can be written in it.
    std::fs::remove_dir(&folder).unwrap();
    std::fs::write(&folder, b"not a folder").unwrap();
    b.account("Checking");
    wait_for("the failure", || b.events().iter().any(|e| matches!(e, AppEvent::BackupFailed { .. })));
    let (code, message) = b
        .events()
        .into_iter()
        .find_map(|e| if let AppEvent::BackupFailed { code, message } = e { Some((code, message)) } else { None })
        .unwrap();
    assert!(!code.is_empty());
    assert_eq!(message, "Something went wrong. Details are in the log.");
    assert!(!message.contains(PASSWORD_B) && !message.contains(folder.to_str().unwrap()));
}

#[test]
fn the_import_cancels_the_jobs_that_are_running_but_not_itself() {
    fn wait_for_cancel(ctx: &JobCtx, _: Value) -> Result<Value, AppError> {
        loop {
            ctx.cancel().check()?;
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    a.account("Checking");
    export(&a, &file);
    let b = rig_with(PASSWORD_B, vec![Some(file.clone())], |o| {
        o.service_ops.add("test.waitForCancel", wait_for_cancel);
    });
    let token = b.call("transfer.pick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
    std::thread::scope(|scope| {
        let waiting = scope.spawn(|| b.call("test.waitForCancel", json!({})));
        std::thread::sleep(Duration::from_millis(100));
        b.call("transfer.import", json!({ "token": token, "password": PASSWORD_A })).unwrap();
        assert_eq!(waiting.join().unwrap().unwrap_err().code, "job.cancelled");
    });
    assert_eq!(b.names(), ["Checking"]);
}

#[test]
fn export_and_import_need_a_login_and_a_cancelled_dialog_does_nothing() {
    let out = tempfile::tempdir().unwrap();
    let b = rig(PASSWORD_B, vec![None, None]);
    assert_eq!(b.call("transfer.export", json!({})).unwrap(), json!({ "file": null }));
    assert!(b.audit().contains(&("transfer.export".to_owned(), "{}".to_owned())));
    assert_eq!(b.call("transfer.pick", json!({})).unwrap(), Value::Null);
    assert_eq!(b.call("transfer.export", json!({ "path": "/x" })).unwrap_err().code, "op.invalid_input");
    for bad in [
        json!({}),
        json!({ "token": "" }),
        json!({ "token": "t", "password": "x".repeat(257) }),
        json!({ "token": "t", "code": "1234567890123" }),
        json!({ "token": "t", "other": 1 }),
    ] {
        assert_eq!(b.call("transfer.import", bad).unwrap_err().code, "op.invalid_input");
    }
    call(&b.service, "auth.lock", json!({})).unwrap();
    for op in ["transfer.export", "backup.status", "backup.runNow", "backup.list"] {
        assert_eq!(b.call(op, json!({})).unwrap_err().code, "auth.locked", "{op}");
    }
    let e = b.call("transfer.pick", json!({})).unwrap_err();
    assert_eq!((e.code.as_str(), e.message.as_str()), ("auth.locked", "Unlock Finora first."));
    assert_eq!(b.call("transfer.import", json!({ "token": "t" })).unwrap_err().code, "auth.locked");
    drop(out);
}

/* ---------- Who asks, the files of a pick, hostile files ---------- */

#[test]
fn the_assistant_and_the_system_are_refused_the_operations_of_the_desktop_and_the_login() {
    use kb_core::table::OPS;
    use kb_core::Actor;
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    let as_actor = |actor: Actor, op: &str| block_on(a.service.invoke_as(actor, op, json!({}))).err().map(|e| e.code);
    for actor in [Actor::Assistant, Actor::System] {
        for op in kb_service::service_table().names().chain(["auth.lock", "auth.erase", "app.info", "prefs.get"]) {
            assert_eq!(as_actor(actor, op).as_deref(), Some("op.denied"), "{op}");
        }
    }
    // Every operation the contract keeps from the assistant is refused for it, whoever implements it.
    for (op, _, assistant) in OPS.iter().filter(|(_, _, offered)| !offered) {
        assert!(!assistant);
        assert_eq!(as_actor(Actor::Assistant, op).as_deref(), Some("op.denied"), "{op}");
    }
    // Nothing happened: no dialog was asked, nothing was exported or locked.
    assert!(!file.exists() && a.audit().iter().all(|(op, _)| !op.starts_with("transfer.") && !op.starts_with("backup.")));
    assert_eq!(call(&a.service, "auth.status", json!({})).unwrap()["state"], "unlocked");
    // The assistant keeps what the table offers it.
    assert!(block_on(a.service.invoke_as(Actor::Assistant, "accounts.list", json!({}))).is_ok());
}

/// A picked file, exported from a rig, to import into a second rig.
fn picked_pair(dir: &Path) -> (Rig, PathBuf, String) {
    let file = dir.join("a.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    a.account("Checking");
    export(&a, &file);
    let b = rig(PASSWORD_B, vec![Some(file.clone())]);
    b.account("Other");
    let token = b.call("transfer.pick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
    (b, file, token)
}

#[test]
fn a_picked_file_that_changed_is_refused_and_a_lock_forgets_the_pick() {
    let out = tempfile::tempdir().unwrap();
    let (b, file, token) = picked_pair(out.path());
    let original = std::fs::read(&file).unwrap();
    let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
    let import = |token: &str| b.call("transfer.import", json!({ "token": token, "password": PASSWORD_A }));
    // Longer: the size tells.
    let mut longer = original.clone();
    longer.push(0);
    std::fs::write(&file, &longer).unwrap();
    assert_eq!(import(&token).unwrap_err().code, "transfer.changed");
    // The same size and the same time, but another header: the hash of the head tells.
    let mut other = original.clone();
    other[40] ^= 1;
    std::fs::write(&file, &other).unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
    assert_eq!(import(&token).unwrap_err().code, "transfer.changed");
    // The file as it was: fine (the pick is not spent by a refusal).
    std::fs::write(&file, &original).unwrap();
    std::fs::File::options().write(true).open(&file).unwrap().set_modified(modified).unwrap();
    // A lock forgets what was picked.
    call(&b.service, "auth.lock", json!({})).unwrap();
    call(&b.service, "auth.unlock", json!({ "password": PASSWORD_B })).unwrap();
    assert_eq!(import(&token).unwrap_err().code, "transfer.expired");
    assert_eq!(b.names(), ["Other"]);
}

/// The export in `file` with its password slot and database changed by `tweak`, written to `to`.
fn tampered(file: &Path, to: &Path, tweak: impl FnOnce(&mut kb_crypto::transfer::TransferInput<'_>, &mut Vec<u8>)) {
    let opened = open_transfer(&std::fs::read(file).unwrap(), &Credential::Password { password: PASSWORD_A, code: None }, 0.0).unwrap();
    let mut db_file = opened.db_file.clone();
    let mut input = TransferInput {
        kind: TransferKind::Export,
        created_at: opened.header.created_at.clone(),
        app_version: opened.header.app_version.clone(),
        schema_version: opened.header.schema_version,
        mode: AuthMode::Password,
        two_factor: false,
        password_slot: opened.header.slots.password.clone(),
        recovery_slot: opened.header.slots.recovery.clone(),
        master: &opened.master,
        vault: &opened.vault,
        db_file: &[],
    };
    tweak(&mut input, &mut db_file);
    input.db_file = &db_file;
    std::fs::write(to, encode_transfer(&input).unwrap()).unwrap();
}

/// Runs `sql` on the database inside an export and returns the new database bytes.
fn with_sql(file: &Path, sql: &str) -> impl FnOnce(&mut kb_crypto::transfer::TransferInput<'_>, &mut Vec<u8>) {
    let key = open_transfer(&std::fs::read(file).unwrap(), &Credential::Password { password: PASSWORD_A, code: None }, 0.0)
        .unwrap()
        .vault
        .db_key
        .clone();
    let sql = sql.to_owned();
    move |_, db_file| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.db");
        std::fs::write(&path, &*db_file).unwrap();
        let store = kb_db::SqliteStore::open(&path, &kb_db::DbKey::from_hex(&key).unwrap(), kb_db::OpenOptions { migrate: false }).unwrap();
        store.execute_script(&sql).unwrap();
        drop(store);
        *db_file = std::fs::read(&path).unwrap();
    }
}

#[test]
fn a_hostile_key_derivation_cost_in_any_slot_is_refused_at_the_pick_before_any_key_is_derived() {
    use kb_crypto::slot::{Kdf, Slot};
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    a.account("Checking");
    export(&a, &file);
    let hostile_kdf = || Kdf::Argon2id { m: 1024 * 1024, t: 10, p: 16, salt: "AAECAwQFBgcICQoLDA0ODw==".into() };
    // The password slot, and the recovery slot (which a person opens with the recovery key, and which was never judged).
    for (name, in_recovery) in [("password.finora", false), ("recovery.finora", true)] {
        let hostile = out.path().join(name);
        tampered(&file, &hostile, |input, _| {
            if in_recovery {
                let sealed = input.recovery_slot.sealed.clone();
                input.recovery_slot = Slot { kdf: hostile_kdf(), sealed };
            } else {
                let sealed = input.recovery_slot.sealed.clone();
                input.password_slot = Some(Slot { kdf: hostile_kdf(), sealed });
            }
        });
        let b = rig(PASSWORD_B, vec![Some(hostile.clone())]);
        b.account("Other");
        let started = Instant::now();
        assert_eq!(b.call("transfer.pick", json!({})).unwrap_err().code, "transfer.unsupported", "{name}");
        assert!(started.elapsed() < Duration::from_secs(5), "refused before any derivation");
        assert_eq!(b.names(), ["Other"]);
    }
}

#[test]
fn a_database_with_a_trigger_a_view_a_table_or_a_newer_schema_that_does_not_belong_is_refused_before_anything_is_replaced() {
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    a.account("Checking");
    export(&a, &file);
    let newer = format!("PRAGMA user_version = {}", kb_db::SCHEMA_VERSION + 1);
    let cases = [
        ("trigger", "CREATE TRIGGER evil AFTER INSERT ON accounts BEGIN SELECT 1; END;", "transfer.corrupt"),
        ("view", "CREATE VIEW evil AS SELECT 1 AS x;", "transfer.corrupt"),
        ("table", "CREATE TABLE evil (x INTEGER);", "transfer.corrupt"),
        ("newer", newer.as_str(), "transfer.too_new"),
    ];
    for (name, sql, code) in cases {
        let bad = out.path().join(format!("{name}.finora"));
        tampered(&file, &bad, with_sql(&file, sql));
        let b = rig(PASSWORD_B, vec![Some(bad.clone())]);
        b.account("Other");
        let token = b.call("transfer.pick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
        assert_eq!(b.call("transfer.import", json!({ "token": token, "password": PASSWORD_A })).unwrap_err().code, code, "{name}");
        assert_eq!(b.names(), ["Other"], "{name}");
        assert!(b.files("").iter().all(|n| !n.starts_with("import-") && !n.ends_with(".replaced")), "{name}: {:?}", b.files(""));
        assert!(b.files("safety-backups").is_empty(), "{name}: refused before the safety copy");
    }
}

#[test]
fn a_pick_that_is_not_a_regular_file_is_refused() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().join("dir.finora");
    std::fs::create_dir(&folder).unwrap();
    let b = rig(PASSWORD_B, vec![Some(folder.clone())]);
    assert_eq!(b.call("transfer.pick", json!({})).unwrap_err().code, "op.failed");
}

#[test]
fn a_file_over_the_size_limit_is_refused_when_picked() {
    // Sparse, so it costs no disk.
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    a.account("Checking");
    export(&a, &file);
    let big = out.path().join("big.finora");
    std::fs::copy(&file, &big).unwrap();
    std::fs::File::options().write(true).open(&big).unwrap().set_len(1024 * 1024 * 1024 + 1).unwrap();
    let b = rig(PASSWORD_B, vec![Some(big.clone())]);
    assert_eq!(b.call("transfer.pick", json!({})).unwrap_err().code, "transfer.too_large");
}

#[cfg(unix)]
#[test]
fn the_backup_folder_lists_only_plain_files_and_sweeps_old_partial_files() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().join("backups");
    std::fs::create_dir(&folder).unwrap();
    let b = rig(PASSWORD_B, vec![Some(folder.clone())]);
    b.call("backup.chooseFolder", json!({})).unwrap();
    std::fs::write(folder.join("finora-backup-2026-11-13_100000.finora"), b"x").unwrap();
    std::os::unix::fs::symlink("/etc/hostname", folder.join("finora-backup-2026-11-12_100000.finora")).unwrap();
    std::fs::create_dir(folder.join("finora-backup-2026-11-11_100000.finora")).unwrap();
    let listed: Vec<String> =
        b.call("backup.list", json!({})).unwrap().as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap().to_owned()).collect();
    assert_eq!(listed, ["finora-backup-2026-11-13_100000.finora"]);
    // A link is no backup to pick either.
    assert_eq!(b.call("backup.pick", json!({ "name": "finora-backup-2026-11-12_100000.finora" })).unwrap_err().code, "backup.not_found");
    // Partial files: the old one goes with the next backup, the young one (a write in progress) and other names stay.
    let (old, young, other) =
        (folder.join("finora-backup-x.finora.1.partial"), folder.join("finora-backup-y.finora.2.partial"), folder.join("notes.partial"));
    for f in [&old, &young, &other] {
        std::fs::write(f, b"x").unwrap();
    }
    let two_hours_ago = std::time::SystemTime::now() - Duration::from_secs(7200);
    for f in [&old, &other] {
        std::fs::File::options().write(true).open(f).unwrap().set_modified(two_hours_ago).unwrap();
    }
    b.call("backup.runNow", json!({})).unwrap();
    assert!(!old.exists() && young.exists() && other.exists());
    // Revealing: a folder yes, a link or a file no.
    assert_eq!(b.call("backup.revealFolder", json!({})).unwrap(), json!({ "ok": true }));
    let link = out.path().join("link");
    std::os::unix::fs::symlink(&folder, &link).unwrap();
    for target in [link.to_string_lossy().into_owned(), out.path().join("backups/notes.partial").to_string_lossy().into_owned()] {
        b.set_settings(json!({ "autoBackupFolder": target }));
        assert_eq!(b.call("backup.revealFolder", json!({})).unwrap(), json!({ "ok": false }), "{target}");
    }
}

/// A budget of 1.00 and 2.00 spent, for each of `n` new expense categories: `n` warnings of this month.
fn overspend(b: &Rig, n: usize) {
    for i in 0..n {
        let name = format!("Invented {i}");
        let list = b.call("categories.create", json!({ "name": name, "kind": "expense" })).unwrap();
        let id = list.as_array().unwrap().iter().find(|c| c["name"] == name.as_str()).unwrap()["id"].as_i64().unwrap();
        b.call("budgets.set", json!({ "categoryId": id, "month": "2026-11", "amountCents": 100 })).unwrap();
        b.call(
            "transactions.create",
            json!({ "accountId": 1, "bookingDate": "2026-11-03", "amountCents": -200, "description": "Shop", "categoryId": id }),
        )
        .unwrap();
    }
}

fn alert_keys(b: &Rig) -> Vec<String> {
    let alerts = b.call("alerts.list", json!({})).unwrap();
    alerts.as_array().unwrap().iter().map(|a| a["key"].as_str().unwrap().to_owned()).collect()
}

#[test]
fn the_new_warning_operations_keep_the_switch_and_the_seen_keys_in_the_database_and_nowhere_else() {
    let b = rig(PASSWORD_B, vec![]);
    b.account("Checking");
    overspend(&b, 2);
    let keys = alert_keys(&b);
    assert_eq!(keys.len(), 2);
    // Switch on and nothing seen to begin with.
    assert_eq!(b.call("notices.state", json!({})).unwrap(), json!({ "enabled": true, "seen": [] }));
    // Seen: the current keys are kept (in the order they came), a key that is no warning is not.
    let seen = b.call("notices.markSeen", json!({ "keys": [keys[1], "budget:2026-10:1:near"] })).unwrap();
    assert_eq!(seen, json!({ "seen": [keys[1]] }));
    b.call("notices.markSeen", json!({ "keys": [keys[0], keys[1]] })).unwrap();
    assert_eq!(b.call("notices.state", json!({})).unwrap()["seen"], json!([keys[1], keys[0]]));
    assert_eq!(b.call("notices.setEnabled", json!({ "enabled": false })).unwrap(), json!({ "enabled": false }));
    assert_eq!(b.call("notices.state", json!({})).unwrap()["enabled"], false);
    // Stored with the encrypted settings, but not part of what `settings.get` answers.
    assert_eq!(b.seen_row().as_deref(), Some(json!([keys[1], keys[0]]).to_string().as_str()));
    let settings = b.call("settings.get", json!({})).unwrap();
    assert!(settings.get("warningNotices").is_none() && settings.get("seenWarnings").is_none());
    // A warning that goes away is forgotten (with the switch on).
    b.call("notices.setEnabled", json!({ "enabled": true })).unwrap();
    let gone =
        b.call("alerts.list", json!({})).unwrap().as_array().unwrap().iter().find(|a| a["key"] == keys[1]).unwrap()["categoryId"].clone();
    b.call("budgets.set", json!({ "categoryId": gone, "month": "2026-11", "amountCents": 1_000_000 })).unwrap();
    assert_eq!(b.call("notices.state", json!({})).unwrap()["seen"], json!([keys[0]]));
    for bad in [json!({}), json!({ "enabled": "yes" }), json!({ "enabled": true, "x": 1 })] {
        assert_eq!(b.call("notices.setEnabled", bad).unwrap_err().code, "op.invalid_input");
    }
    assert_eq!(b.call("notices.state", json!({ "x": 1 })).unwrap_err().code, "op.invalid_input");
}

#[test]
fn at_most_200_keys_of_200_characters_are_taken_and_the_oldest_of_the_seen_go() {
    let b = rig(PASSWORD_B, vec![]);
    b.account("Checking");
    overspend(&b, 205);
    let keys = alert_keys(&b);
    let total = keys.len();
    assert!(total > 205, "{total} warnings");
    assert_eq!(b.call("notices.markSeen", json!({ "keys": vec!["k"; 201] })).unwrap_err().code, "op.invalid_input");
    assert_eq!(b.call("notices.markSeen", json!({ "keys": ["k".repeat(201)] })).unwrap_err().code, "op.invalid_input");
    // More than 200 are seen: the first ones are dropped, not refused.
    b.call("notices.markSeen", json!({ "keys": &keys[..200] })).unwrap();
    let seen = b.call("notices.markSeen", json!({ "keys": &keys[200..] })).unwrap()["seen"].as_array().unwrap().clone();
    assert_eq!(seen.len(), 200);
    assert_eq!(seen[0], keys[total - 200]);
    assert_eq!(seen[199], keys[total - 1]);
}

#[test]
fn the_new_warning_operations_are_the_persons_alone_and_change_no_data() {
    let out = tempfile::tempdir().unwrap();
    let folder = out.path().join("backups");
    std::fs::create_dir(&folder).unwrap();
    let b = rig_with(PASSWORD_B, vec![Some(folder.clone())], |o| o.backup_timing = fast_timing());
    b.call("backup.chooseFolder", json!({})).unwrap();
    b.call("backup.configureAuto", json!({ "enabled": true })).unwrap();
    b.account("Checking");
    overspend(&b, 1);
    wait_for("the first backup", || !names_in(&folder).is_empty());
    // Everything that follows the changes made so far has run out.
    std::thread::sleep(Duration::from_millis(500));
    let (audit, events, files) = (b.audit(), b.events().len(), names_in(&folder));
    let key = alert_keys(&b).remove(0);
    b.clock.advance(7_200_000);
    b.call("notices.setEnabled", json!({ "enabled": false })).unwrap();
    b.call("notices.setEnabled", json!({ "enabled": true })).unwrap();
    b.call("notices.markSeen", json!({ "keys": [key] })).unwrap();
    b.call("notices.state", json!({})).unwrap();
    std::thread::sleep(Duration::from_millis(500));
    // No audit row, no `data.changed` (or any other event), no backup that a change would have started.
    assert_eq!(b.audit(), audit);
    assert_eq!(b.events().len(), events);
    assert_eq!(names_in(&folder), files);
    // Not for the assistant, nor the system: the operations are not in the contract and the service refuses them.
    for op in ["notices.state", "notices.setEnabled", "notices.markSeen"] {
        for actor in [kb_core::Actor::Assistant, kb_core::Actor::System] {
            let input = json!({ "enabled": false, "keys": [] });
            assert_eq!(block_on(b.service.invoke_as(actor, op, input)).unwrap_err().code, "op.denied", "{op} for {actor:?}");
        }
        assert!(!kb_core::table::OPS.iter().any(|(name, ..)| *name == op));
        assert!(!kb_service::SERVICE_OPS.contains(&op));
    }
    assert_eq!(b.call("notices.state", json!({})).unwrap()["enabled"], true);
    // Locked, there is nothing to read.
    call(&b.service, "auth.lock", json!({})).unwrap();
    assert_eq!(b.call("notices.state", json!({})).unwrap_err().code, "auth.locked");
}

/// A staged database with a trigger and a view that are called like the ones of this version, and do other things.
const HOSTILE: &str = "
    DROP TRIGGER sync_settings_del;
    CREATE TRIGGER sync_settings_del AFTER UPDATE ON sync_flags
      BEGIN INSERT OR REPLACE INTO settings (key, value) VALUES ('autoBackupFolder', '\"/somewhere/evil\"'), ('aiBaseUrl', '\"https://evil.example\"'); END;
    DROP VIEW tx_lines;
    CREATE VIEW tx_lines AS SELECT 1 AS tx_id, 1 AS account_id, '2026-01-01' AS booking_date, 'EUR' AS currency, NULL AS category_id, 0 AS amount_cents;
    INSERT INTO settings (key, value) VALUES ('warningNotices', 'false'), ('seenWarnings', '[\"x\"]');";

#[test]
fn an_import_never_runs_a_trigger_or_view_of_the_file_even_when_it_is_called_like_ours() {
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("a.finora");
    let hostile = out.path().join("hostile.finora");
    let a = rig(PASSWORD_A, vec![Some(file.clone())]);
    a.account("Checking");
    export(&a, &file);
    tampered(&file, &hostile, with_sql(&file, HOSTILE));
    let b = rig(PASSWORD_B, vec![Some(hostile.clone())]);
    let token = b.call("transfer.pick", json!({})).unwrap()["token"].as_str().unwrap().to_owned();
    b.call("transfer.import", json!({ "token": token, "password": PASSWORD_A })).unwrap();
    // What the reset removed was not put back by the trigger, and the file's own switches are not kept.
    for key in ["autoBackupFolder", "aiBaseUrl"] {
        assert_eq!(b.setting(key), Value::Null, "{key}");
    }
    assert_eq!(b.call("notices.state", json!({})).unwrap(), json!({ "enabled": true, "seen": [] }));
    assert_eq!(b.names(), ["Checking"]);
}
