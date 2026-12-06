//! The move from the old app and the import on the first screen, driven through the callbacks of `MoveState` the way the controls
//! call them, against the real core in a temporary folder. The old app's files are made here with its format (`kb_legacy::OLD_FORMAT`)
//! and a cheap Argon2 cost; all data is invented. There is no event loop: the answers of the background calls come back through
//! the queue of `hook`, which the test empties (`pump`); progress is told by calling `on_progress` the way the event would.
use super::{age_days, error_key, is_file_error, on_progress};
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::testkit::hook;
use crate::{App, DateCheck, Lock, MoveState, Recovery, Rules, SettingsState, SetupState, ShellState};
use kb_crypto::recovery::new_recovery_key;
use kb_crypto::slot::{make_slot_with_ids, Argon2Cost, Kdf, SlotKind};
use kb_crypto::transfer::{encode_transfer_with_ids, AuthMode, TransferInput, TransferKind};
use kb_crypto::vault::Vault;
use kb_db::{DbKey, OpenOptions, SqliteStore, Store};
use kb_legacy::OLD_FORMAT;
use kb_service::{block_on, AppError, AppService, CoreOptions, CoreService, FakeDesktop};
use kb_session::device::{DeviceKind, FakeDevice};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use slint::{ComponentHandle, Model};
use std::rc::Rc;
use std::sync::Arc;

/// 2026-11-14T10:00:00Z: the clock of the service stands still here.
const NOW_MS: i64 = 1_794_650_400_000;
const CHEAP: Argon2Cost = Argon2Cost { m: 64, t: 1, p: 1 };
/// The password of the book that is here before a move.
const HERE_PASSWORD: &str = "Tulip-Harbour-Lantern-48";
/// The password of the old app's file.
const OLD_PASSWORD: &str = "Maple-Quartz-Lantern-71";
const NEW_PASSWORD: &str = "Copper-Meadow-Ribbon-41";
const TOTP_SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";

struct Rig {
    ui: App,
    ctl: Rc<Ctl>,
    service: Arc<CoreService>,
    desktop: Arc<FakeDesktop>,
    dir: tempfile::TempDir,
    /// What stands in for the old app's data folder.
    old_folder: tempfile::TempDir,
    files: tempfile::TempDir,
}

impl Rig {
    /// `account`: a book with an account exists and is unlocked (else this is the first start). `device`: Windows Hello can stand
    /// in for the password.
    fn new(account: bool, device: bool) -> Self {
        let (dir, old_folder, files) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let desktop = Arc::new(FakeDesktop::new(vec![]));
        let mut options = CoreOptions::new(dir.path().to_path_buf());
        options.seal = Box::new(FileSeal::new([3; 32]));
        options.device = Box::new(FakeDevice::new(device.then_some(DeviceKind::WindowsHello), true));
        options.clock = Some(Arc::new(ManualClock::new(NOW_MS)));
        options.cost = Some(CHEAP);
        options.desktop = desktop.clone();
        options.legacy_dir = Some(old_folder.path().to_path_buf());
        let service = Arc::new(CoreService::open(options).expect("service"));
        if account {
            block_on(service.invoke("auth.setup", json!({ "mode": "password", "password": HERE_PASSWORD }))).unwrap();
        }
        let _window = crate::testkit::window();
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: "light".into(), language: "en".into(), ..Prefs::default() };
        let cfg = Config {
            data_dir: dir.path().join("app"),
            today: (2026, 11, 14),
            #[cfg(feature = "dev-start")]
            fake_device: false,
            caption_inset: 148.0,
            device_in_service: false,
        };
        let svc: Arc<dyn AppService> = service.clone();
        let ctl = Ctl::attach(&ui, svc, cfg, &prefs);
        hook::install();
        hook::route_controller_calls();
        Self { ui, ctl, service, desktop, dir, old_folder, files }
    }

    /// The first start: no account yet, the Setup screen is shown.
    fn first_start() -> Self {
        let r = Self::new(false, false);
        r.ctl.start();
        hook::pump();
        r
    }

    fn call(&self, op: &str, input: Value) -> Value {
        block_on(self.service.invoke(op, input)).unwrap_or_else(|e| panic!("{op}: {}", e.message))
    }

    fn old_app_is_here(&self, safety_copies: bool) {
        std::fs::write(self.old_folder.path().join(kb_legacy::ACCOUNT_FILE), b"{}").unwrap();
        if safety_copies {
            std::fs::create_dir(self.old_folder.path().join(kb_legacy::SAFETY_FOLDER)).unwrap();
        }
    }

    /// Writes a file and makes the next file dialog answer with it.
    fn offer(&self, file_name: &str, bytes: &[u8]) {
        let path = self.files.path().join(file_name);
        std::fs::write(&path, bytes).unwrap();
        self.desktop.answer_next(vec![Some(path)]);
    }

    fn st(&self) -> MoveState<'_> {
        self.ui.global::<MoveState>()
    }

    fn pref(&self, key: &str) -> Option<Value> {
        let text = std::fs::read(self.dir.path().join("prefs.json")).ok()?;
        serde_json::from_slice::<Value>(&text).ok()?.get(key).cloned()
    }

    fn type_password(&self, password: &str) {
        self.st().set_password(password.into());
        self.st().invoke_fields_edited();
    }

    fn submit(&self) {
        assert!(self.st().get_can_submit(), "the button must work: {}", self.st().get_error());
        self.st().invoke_submit();
        hook::pump();
    }

    /// The first step of the move on the first screen, and the pick of the file offered.
    fn pick_on_first_screen(&self) {
        self.ui.global::<SetupState>().invoke_move_clicked();
        self.st().invoke_choose(false);
        hook::pump();
    }

    fn names(&self) -> Vec<String> {
        self.call("accounts.list", json!({})).as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_owned()).collect()
    }

    fn toasts(&self) -> Vec<String> {
        let model = self.ui.get_toasts();
        (0..model.row_count()).filter_map(|i| model.row_data(i)).map(|t| t.message.to_string()).collect()
    }

    /// The new recovery key on the panel is confirmed the way the person does: ticked, and its last group typed back.
    fn confirm_key(&self) {
        let rec = self.ui.global::<Recovery>();
        let tail = rec.get_key_bottom().rsplit('-').next().unwrap().to_owned();
        rec.set_saved(true);
        rec.set_check(tail.clone().into());
        rec.invoke_edited(true, tail.into());
        assert!(rec.get_ok());
        rec.invoke_done();
    }
}

/// What a file of the old app is made of; the defaults are an export with a password, no 2FA.
struct Spec {
    mode: AuthMode,
    two_factor: bool,
    password: &'static str,
    /// The cost the recovery slot says it has (a hostile file may say anything).
    recovery_cost: Argon2Cost,
    /// Run on the database after it was filled.
    sql: &'static str,
}

impl Default for Spec {
    fn default() -> Self {
        Self { mode: AuthMode::Password, two_factor: false, password: OLD_PASSWORD, recovery_cost: CHEAP, sql: "" }
    }
}

/// An encrypted database of the current schema: three accounts (one archived), and three transactions.
fn database(sql: &str) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let store = SqliteStore::open(&path, &DbKey::from_bytes(&[7; 32]), OpenOptions { migrate: true }).unwrap();
    store
        .execute_script(
            "INSERT INTO accounts (name) VALUES ('Invented'), ('Other invented');
             INSERT INTO accounts (name, archived) VALUES ('Old savings', 1);
             INSERT INTO transactions (account_id, booking_date, amount_cents, fingerprint)
             VALUES (1, '2026-01-05', -1250, 'fp1'), (1, '2026-01-06', 2500, 'fp2'), (2, '2026-01-07', -300, 'fp3')",
        )
        .unwrap();
    if !sql.is_empty() {
        store.execute_script(sql).unwrap();
    }
    drop(store);
    std::fs::read(&path).unwrap()
}

/// A file of the old app and its recovery key.
fn old_file(spec: &Spec) -> (Vec<u8>, String) {
    let master = [0x42; 32];
    let recovery_key = new_recovery_key();
    let totp = if spec.two_factor { format!(r#","totp":{{"secret":"{TOTP_SECRET}","lastStep":-1}}"#) } else { String::new() };
    let vault: Vault = serde_json::from_str(&format!(r#"{{"dbKey":"{}"{totp}}}"#, "07".repeat(32))).unwrap();
    let db = database(spec.sql);
    let mut recovery_slot = make_slot_with_ids(&OLD_FORMAT, &master, &recovery_key, SlotKind::Recovery, CHEAP).unwrap();
    if spec.recovery_cost != CHEAP {
        let Argon2Cost { m, t, p } = spec.recovery_cost;
        recovery_slot.kdf = Kdf::Argon2id { m, t, p, salt: "AAAAAAAAAAAAAAAAAAAAAA==".into() };
    }
    let input = TransferInput {
        kind: TransferKind::Export,
        created_at: "2026-01-02T03:04:05.678Z".into(),
        app_version: "0.22.2 invented".into(),
        schema_version: kb_db::SCHEMA_VERSION,
        mode: spec.mode,
        two_factor: spec.two_factor,
        password_slot: (spec.mode == AuthMode::Password)
            .then(|| make_slot_with_ids(&OLD_FORMAT, &master, spec.password, SlotKind::Password, CHEAP).unwrap()),
        recovery_slot,
        master: &master,
        vault: &vault,
        db_file: &db,
    };
    (encode_transfer_with_ids(&OLD_FORMAT, &input).unwrap(), recovery_key)
}

/// The name of a file of the old app.
fn named(stem: &str) -> String {
    format!("{stem}.{}", kb_legacy::EXTENSION)
}

#[test]
fn the_first_screen_puts_the_old_app_first_only_when_it_is_here() {
    crate::testkit::run(|| {
        let r = Rig::first_start();
        assert_eq!(r.ui.get_screen(), "setup");
        assert!(!r.ui.global::<SetupState>().get_move_found());
        for key in ["auth.groupFresh", "auth.groupBring", "move.choiceTitle", "move.found"] {
            assert_ne!(r.ctl.cat.t(key), key, "{key}");
        }
        assert_eq!(r.ui.global::<SetupState>().get_body(), r.ctl.cat.t("auth.welcomeBodyChoose"));

        let r = Rig::new(false, false);
        r.old_app_is_here(false);
        r.ctl.start();
        hook::pump();
        assert!(r.ui.global::<SetupState>().get_move_found());
    });
}

#[test]
fn import_from_another_computer_is_live_on_the_first_screen_and_has_no_recovery_key_step() {
    crate::testkit::run(|| {
        // A book made elsewhere, exported to a file of this app.
        let elsewhere = Rig::new(true, false);
        let export = elsewhere.files.path().join("export.finora");
        elsewhere.desktop.answer_next(vec![Some(export.clone())]);
        elsewhere.call("accounts.create", json!({ "name": "From elsewhere", "kind": "savings", "currency": "EUR" }));
        elsewhere.call("transfer.export", json!({}));
        assert!(export.is_file());

        let r = Rig::first_start();
        r.desktop.answer_next(vec![Some(export)]);
        let setup = r.ui.global::<SetupState>();
        setup.invoke_import_clicked();
        hook::pump();
        assert_eq!(setup.get_step(), "move");
        let st = r.st();
        assert_eq!((st.get_step().as_str(), st.get_format().as_str(), st.get_file_name().as_str()), ("open", "finora", "export.finora"));
        assert!(st.get_has_password() && !st.get_use_recovery() && !st.get_needs_new());

        // A wrong password: the answer is an error under the fields, with its code, and the secret is gone.
        r.type_password("not the password");
        r.submit();
        assert_eq!((st.get_step().as_str(), st.get_password().as_str()), ("open", ""));
        assert!(
            st.get_error().starts_with(&r.ctl.cat.t("errors.transfer_wrong_credentials")) && st.get_error().contains("EXP-010"),
            "{}",
            st.get_error()
        );
        assert_eq!(st.get_focus_first(), 1);

        // The right one (the password of the book that was exported): imported, no new recovery key, and the app takes the data up.
        r.type_password(HERE_PASSWORD);
        r.submit();
        assert!(r.toasts().contains(&r.ctl.cat.t("transfer.imported")), "{:?}", r.toasts());
        assert_eq!(r.call("auth.status", json!({}))["state"], "unlocked");
        assert!(r.names().contains(&"From elsewhere".to_owned()));
        assert_eq!(st.get_step(), "how", "the flow is wiped");
    });
}

#[test]
fn the_move_goes_through_how_open_busy_key_and_done_on_the_first_start() {
    crate::testkit::run(|| {
        let (bytes, _) = old_file(&Spec::default());
        let r = Rig::first_start();
        r.offer(&named("my-export"), &bytes);
        r.old_app_is_here(true);
        r.ctl.refresh_move_status();
        hook::pump();
        let (st, setup) = (r.st(), r.ui.global::<SetupState>());

        // M1.
        setup.invoke_move_clicked();
        assert_eq!((setup.get_step().as_str(), st.get_step().as_str(), st.get_format().as_str()), ("move", "how", "legacy"));
        assert!(st.get_safety_folder() && !st.get_replacing());
        st.invoke_choose(false);
        hook::pump();

        // M2: the file, its age (the file is old), a password field and no 2FA code.
        assert_eq!(st.get_step(), "open");
        assert_eq!(st.get_file_name(), named("my-export"));
        assert!(st.get_file_info().starts_with(&r.ctl.cat.t("transfer.kindExport")), "{}", st.get_file_info());
        assert!(st.get_old_warning().ends_with("to include them."), "{}", st.get_old_warning());
        assert!(st.get_has_password() && !st.get_two_factor() && !st.get_device_file() && !st.get_needs_new());
        assert!(!st.get_can_submit());

        // A wrong password: the error is inline with its code line, the field is wiped and the file stays picked.
        r.type_password("not the password");
        r.submit();
        assert_eq!((st.get_step().as_str(), st.get_password().as_str()), ("open", ""));
        assert_eq!(st.get_file_name(), named("my-export"));
        assert!(st.get_error().starts_with(&r.ctl.cat.t("move.err.wrong")) && st.get_error().contains("EXP-010"), "{}", st.get_error());
        assert_eq!(st.get_focus_first(), 1);
        assert!(!st.get_file_error());
        // Typing takes the error away.
        r.type_password("x");
        assert_eq!(st.get_error(), "");

        // Busy: the steps move the bar by thirds; the cancel button works until the data is replaced.
        r.type_password(OLD_PASSWORD);
        st.invoke_submit();
        assert_eq!(
            (st.get_step().as_str(), st.get_busy_text().as_str(), st.get_can_cancel()),
            ("busy", r.ctl.cat.t("move.opening").as_str(), true)
        );
        on_progress(&r.ctl, "checking");
        assert_eq!((st.get_busy_text().as_str(), st.get_can_cancel()), (r.ctl.cat.t("move.checking").as_str(), true));
        on_progress(&r.ctl, "moving");
        assert_eq!(
            (st.get_busy_text().as_str(), st.get_busy_value(), st.get_can_cancel()),
            (r.ctl.cat.t("move.moving").as_str(), 1.0, false)
        );
        hook::pump();

        // M3: the new recovery key is on the panel; the secret fields are wiped; "Continue" waits for the confirmation.
        assert_eq!(st.get_step(), "key");
        assert_eq!(st.get_password(), "");
        let rec = r.ui.global::<Recovery>();
        assert!(!rec.get_key_top().is_empty() && !rec.get_key_bottom().is_empty() && !rec.get_ok());
        assert_eq!(r.pref("moveKeyPending"), Some(json!(true)));
        // Cancel does nothing here: the data is moved.
        st.invoke_cancel();
        assert_eq!(st.get_step(), "key");
        r.confirm_key();

        // M4: the counts with their plurals, and the notes that apply. The key is gone from the screen.
        assert_eq!((st.get_step().as_str(), rec.get_key_top().as_str()), ("done", ""));
        assert_eq!(r.pref("moveKeyPending"), Some(json!(false)));
        let cat = &r.ctl.cat;
        let want = cat.tv(
            "move.doneBody",
            &[("transactions", &cat.tn("move.countTransactions", Some(3), &[])), ("accounts", &cat.tn("move.countAccounts", Some(3), &[]))],
        );
        assert_eq!(st.get_done_body(), want);
        assert!(want.contains("3 transactions") && want.contains("3 accounts"), "{want}");
        let notes: Vec<String> = st.get_done_notes().iter().map(|n| n.to_string()).collect();
        assert_eq!(notes, [cat.t("move.doneKasboek")], "no 2FA and nothing dropped");

        // "Open my overview": the app takes up the moved data, which opens with the old password.
        st.invoke_finish();
        hook::pump();
        assert_eq!(r.call("auth.status", json!({}))["state"], "unlocked");
        assert_eq!(r.names(), ["Invented", "Other invented", "Old savings"]);
        assert_eq!(st.get_step(), "how");
        assert_eq!(r.call("transfer.moveStatus", json!({}))["moved"], true);
    });
}

#[test]
fn counts_use_the_singular_and_an_empty_file_says_so() {
    crate::testkit::run(|| {
        for (sql, one) in
            [("DELETE FROM transactions WHERE id > 1; DELETE FROM accounts WHERE id > 1;", true), ("DELETE FROM transactions;", false)]
        {
            let (bytes, _) = old_file(&Spec { sql, ..Spec::default() });
            let r = Rig::first_start();
            r.offer(&named("one"), &bytes);
            r.pick_on_first_screen();
            r.type_password(OLD_PASSWORD);
            r.submit();
            let st = r.st();
            if one {
                assert!(st.get_done_body().ends_with(": 1 transaction and 1 account."), "{}", st.get_done_body());
            } else {
                assert_eq!(st.get_done_body(), r.ctl.cat.t("move.doneEmpty"));
            }
        }
    });
}

#[test]
fn a_file_that_cannot_be_used_asks_for_another_one_and_the_next_file_replaces_it() {
    crate::testkit::run(|| {
        let (good, _) = old_file(&Spec::default());
        let mut damaged = good.clone();
        let at = damaged.len() - 5;
        damaged[at] ^= 1;
        let r = Rig::first_start();
        r.offer(&named("damaged"), &damaged);
        r.pick_on_first_screen();
        let st = r.st();
        r.type_password(OLD_PASSWORD);
        r.submit();
        // Damaged: the text of the move, its code, no fields, and the primary says "Choose file…".
        assert_eq!(st.get_step(), "open");
        assert!(st.get_error().starts_with(&r.ctl.cat.t("move.err.damaged")) && st.get_error().contains("EXP-"), "{}", st.get_error());
        assert!(st.get_file_error());
        assert_eq!(st.get_password(), "");
        // The next file: the error and the state of the old file are gone.
        r.offer(&named("good"), &good);
        st.invoke_choose(false);
        hook::pump();
        assert_eq!((st.get_file_error(), st.get_error().as_str(), st.get_file_name().as_str()), (false, "", named("good").as_str()));
        r.type_password(OLD_PASSWORD);
        r.submit();
        assert_eq!(st.get_step(), "key");
    });
}

#[test]
fn a_file_that_asks_too_much_or_is_not_an_export_is_refused_at_the_pick_on_the_first_step() {
    crate::testkit::run(|| {
        let (costly, _) = old_file(&Spec { recovery_cost: Argon2Cost { m: 512 * 1024, t: 1, p: 1 }, ..Spec::default() });
        let r = Rig::first_start();
        r.offer(&named("costly"), &costly);
        r.pick_on_first_screen();
        let st = r.st();
        assert_eq!(st.get_step(), "how");
        assert!(st.get_error().starts_with(&r.ctl.cat.t("move.err.tooCostly")) && st.get_error().contains("EXP-"), "{}", st.get_error());
        r.offer(&named("junk"), &[7u8; 300]);
        st.invoke_choose(false);
        hook::pump();
        assert_eq!(st.get_step(), "how");
        assert!(st.get_error().starts_with(&r.ctl.cat.t("move.err.notKasboek")), "{}", st.get_error());
        // A cancelled file dialog changes nothing (the queue is empty: the dialog is cancelled).
        st.invoke_choose(false);
        hook::pump();
        assert_eq!(st.get_step(), "how");
    });
}

#[test]
fn cancel_stops_the_move_before_the_data_is_replaced_and_back_goes_to_the_steps_before() {
    crate::testkit::run(|| {
        let (bytes, _) = old_file(&Spec::default());
        let r = Rig::first_start();
        r.offer(&named("a"), &bytes);
        r.pick_on_first_screen();
        let (st, setup) = (r.st(), r.ui.global::<SetupState>());
        r.type_password(OLD_PASSWORD);
        st.invoke_submit();
        assert_eq!(st.get_step(), "busy");
        hook::pump();
        // Put back in the state of a move that runs, then the service answers a stopped move with `job.cancelled`: the fields come
        // back, empty, with no error, and the file stays.
        st.set_step("busy".into());
        r.ctl.move_failed(&r.ui, &AppError::new("job.cancelled", "cancelled"), false, false, true);
        assert_eq!((st.get_step().as_str(), st.get_error().as_str(), st.get_file_name().as_str()), ("open", "", named("a").as_str()));

        // Back from the login details: the first step, nothing picked; Cancel there: the choice.
        st.invoke_back();
        assert_eq!((st.get_step().as_str(), st.get_file_name().as_str(), setup.get_step().as_str()), ("how", "", "move"));
        st.invoke_cancel();
        assert_eq!(setup.get_step(), "choose");
    });
}

#[test]
fn a_move_that_was_stopped_changes_nothing() {
    crate::testkit::run(|| {
        let (bytes, _) = old_file(&Spec::default());
        let r = Rig::new(true, false);
        r.offer(&named("c"), &bytes);
        r.ui.set_screen("shell".into());
        let st = r.st();
        st.invoke_open();
        st.invoke_choose(false);
        hook::pump();
        // Cancel in the dialog before anything was sent closes it and wipes it.
        r.type_password(OLD_PASSWORD);
        st.invoke_cancel();
        assert!(!st.get_dialog_open());
        assert_eq!((st.get_password().as_str(), st.get_file_name().as_str(), st.get_step().as_str()), ("", "", "how"));
        assert_eq!(r.call("transfer.moveStatus", json!({}))["moved"], false);
        assert!(!r.names().contains(&"Invented".to_owned()));
    });
}

#[test]
fn a_recovery_key_on_a_password_file_asks_for_a_new_password() {
    crate::testkit::run(|| {
        let (bytes, key) = old_file(&Spec::default());
        let r = Rig::first_start();
        r.offer(&named("k"), &bytes);
        r.pick_on_first_screen();
        let st = r.st();
        st.invoke_toggle_recovery();
        assert!(st.get_use_recovery() && st.get_needs_new());
        assert_eq!(st.get_new_note(), r.ctl.cat.t("move.recoveryNewPassword"));
        st.set_recovery_key(key.into());
        st.invoke_fields_edited();
        assert!(!st.get_can_submit(), "a new password is needed first");
        st.set_new_a(NEW_PASSWORD.into());
        st.invoke_new_password_edited(NEW_PASSWORD.into());
        st.set_new_b(NEW_PASSWORD.into());
        st.invoke_fields_edited();
        r.submit();
        assert_eq!(st.get_step(), "key");
        // The new password opens the moved data.
        r.call("auth.lock", json!({}));
        assert_eq!(r.call("auth.unlock", json!({ "password": NEW_PASSWORD }))["state"], "unlocked");
    });
}

#[test]
fn a_password_that_breaks_todays_rules_brings_the_new_password_fields() {
    crate::testkit::run(|| {
        let weak = "Finora-Quartz-Lantern-71";
        let (bytes, _) = old_file(&Spec { password: weak, ..Spec::default() });
        let r = Rig::first_start();
        r.offer(&named("w"), &bytes);
        r.pick_on_first_screen();
        let st = r.st();
        assert!(!st.get_needs_new());
        r.type_password(weak);
        r.submit();
        assert_eq!(st.get_step(), "open");
        assert!(st.get_needs_new() && !st.get_file_error());
        assert!(st.get_error().starts_with(&r.ctl.cat.t("move.weakPassword")), "{}", st.get_error());
        assert_eq!(st.get_password(), "");
        r.type_password(weak);
        st.set_new_a(NEW_PASSWORD.into());
        st.invoke_new_password_edited(NEW_PASSWORD.into());
        st.set_new_b(NEW_PASSWORD.into());
        st.invoke_fields_edited();
        r.submit();
        assert_eq!(st.get_step(), "key");
    });
}

#[test]
fn a_passwordless_file_opens_with_its_recovery_key_and_without_a_device_here_it_needs_a_password() {
    crate::testkit::run(|| {
        let (bytes, _) = old_file(&Spec { mode: AuthMode::Device, ..Spec::default() });
        for (device, needs_new) in [(false, true), (true, false)] {
            let r = Rig::new(false, device);
            r.ctl.start();
            hook::pump();
            r.offer(&named("p"), &bytes);
            r.pick_on_first_screen();
            let st = r.st();
            assert!(st.get_device_file() && !st.get_has_password() && st.get_use_recovery());
            assert_eq!(st.get_needs_new(), needs_new, "device: {device}");
        }
    });
}

#[test]
fn two_step_files_ask_for_the_code() {
    crate::testkit::run(|| {
        let (bytes, _) = old_file(&Spec { two_factor: true, ..Spec::default() });
        let r = Rig::first_start();
        r.offer(&named("t"), &bytes);
        r.pick_on_first_screen();
        let st = r.st();
        assert!(st.get_two_factor());
        r.type_password(OLD_PASSWORD);
        assert!(!st.get_can_submit(), "the code is missing");
        st.set_code("12345".into());
        st.invoke_fields_edited();
        assert!(!st.get_can_submit());
        st.set_code("123456".into());
        st.invoke_fields_edited();
        assert!(st.get_can_submit());
    });
}

#[test]
fn settings_opens_the_dialog_replaces_the_book_after_a_safety_copy_and_finishes_on_the_overview() {
    crate::testkit::run(|| {
        let (bytes, _) = old_file(&Spec::default());
        let r = Rig::new(true, false);
        r.offer(&named("s"), &bytes);
        r.call("accounts.create", json!({ "name": "Here before", "kind": "savings", "currency": "EUR" }));
        r.ui.global::<ShellState>().set_page("settings".into());
        r.ui.set_screen("shell".into());
        let st = r.st();
        st.invoke_open();
        hook::pump();
        assert!(st.get_dialog_open() && st.get_replacing());
        assert_eq!(st.get_step(), "how");
        st.invoke_choose(false);
        hook::pump();
        assert_eq!(st.get_step(), "open");
        r.type_password(OLD_PASSWORD);
        r.submit();
        assert_eq!(st.get_step(), "key");
        assert!(st.get_dialog_open());
        let safety: Vec<_> = std::fs::read_dir(r.dir.path().join("safety-backups"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(safety.iter().any(|n| n.starts_with("before-import-")), "{safety:?}");
        r.confirm_key();
        assert_eq!(st.get_step(), "done");
        st.invoke_finish();
        hook::pump();
        assert!(!st.get_dialog_open());
        assert_eq!(r.ui.global::<ShellState>().get_page(), "overview");
        assert_eq!(r.names(), ["Invented", "Other invented", "Old savings"]);
        // The password of the old app opens it now; the one that was here does not.
        r.call("auth.lock", json!({}));
        assert!(block_on(r.service.invoke("auth.unlock", json!({ "password": HERE_PASSWORD }))).is_err());
        assert_eq!(r.call("auth.unlock", json!({ "password": OLD_PASSWORD }))["state"], "unlocked");
    });
}

#[test]
fn a_lock_wipes_the_flow_and_the_key_on_screen() {
    crate::testkit::run(|| {
        let (bytes, _) = old_file(&Spec::default());
        let r = Rig::new(true, false);
        r.offer(&named("l"), &bytes);
        r.ui.set_screen("shell".into());
        let st = r.st();
        st.invoke_open();
        st.invoke_choose(false);
        hook::pump();
        r.type_password(OLD_PASSWORD);
        r.submit();
        assert_eq!(st.get_step(), "key");
        let rec = r.ui.global::<Recovery>();
        assert!(!rec.get_key_top().is_empty());
        r.ctl.forget_session_screens(&r.ui);
        assert!(!st.get_dialog_open());
        assert_eq!((st.get_step().as_str(), st.get_password().as_str(), st.get_file_name().as_str()), ("how", "", ""));
        assert_eq!((rec.get_key_top().as_str(), rec.get_key_bottom().as_str()), ("", ""));
        // The pending mark stays: the toast reminds after the next unlock.
        assert_eq!(r.pref("moveKeyPending"), Some(json!(true)));
    });
}

#[test]
fn the_lock_screen_link_shows_only_while_the_old_app_is_here_and_nothing_was_moved() {
    crate::testkit::run(|| {
        let r = Rig::new(true, false);
        let locked = |r: &Rig| {
            let _ = block_on(r.service.invoke("auth.lock", json!({})));
            r.ctl.start();
            hook::pump();
            r.ui.global::<Lock>().get_move_link()
        };
        assert!(!locked(&r), "no old app here");
        r.old_app_is_here(false);
        assert!(locked(&r));
        assert_eq!(r.ui.get_screen(), "lock");
        // A move that was done takes the link away for good.
        kb_service::update_prefs_key(&r.dir.path().join("prefs.json"), "movedAt", Some(json!("2026-11-14T10:00:00.000Z")));
        assert!(!locked(&r));
    });
}

#[test]
fn after_an_unlock_the_chosen_move_opens_and_an_unsaved_key_is_pointed_out() {
    crate::testkit::run(|| {
        let r = Rig::new(true, false);
        r.ui.set_screen("shell".into());
        let (lock, st) = (r.ui.global::<Lock>(), r.st());
        // The person chose to move on the lock screen: the dialog opens by itself.
        lock.set_move_pending(true);
        r.ctl.move_after_unlock(&r.ui);
        hook::pump();
        assert!(st.get_dialog_open() && !lock.get_move_pending());
        st.invoke_cancel();
        assert!(!st.get_dialog_open());

        // Nothing pending: no toast. A key that was never saved: a toast with the button of the new recovery key.
        r.ctl.move_after_unlock(&r.ui);
        hook::pump();
        assert!(r.ui.get_action_toasts().iter().next().is_none());
        r.call("transfer.moveStatus", json!({}));
        kb_service::update_prefs_key(&r.dir.path().join("prefs.json"), "moveKeyPending", Some(json!(true)));
        r.ctl.move_after_unlock(&r.ui);
        hook::pump();
        let toast = r.ui.get_action_toasts().iter().next().expect("a toast");
        assert_eq!(toast.message, r.ctl.cat.t("move.keyPending"));
        assert_eq!(toast.action, r.ctl.cat.t("settings.newRecoveryKey"));
        r.ui.invoke_toast_action(toast.id);
        assert_eq!(r.ui.global::<SettingsState>().get_tab(), 1);
        assert_eq!(r.ui.global::<ShellState>().get_page(), "settings");
        // A new key made in Security ends the reminder.
        r.ctl.move_key_replaced();
        assert_eq!(r.pref("moveKeyPending"), Some(json!(false)));
    });
}

#[test]
fn the_pieces_are_right() {
    assert_eq!(age_days(0, 23 * 3_600_000), None);
    assert_eq!(age_days(0, 24 * 3_600_000), Some(1));
    assert_eq!(age_days(0, 49 * 3_600_000), Some(2));
    assert_eq!(error_key("transfer.wrong_credentials", true), Some("move.err.wrongRecovery"));
    assert_eq!(error_key("transfer.wrong_credentials", false), Some("move.err.wrong"));
    assert!(is_file_error("move.damaged") && is_file_error("transfer.expired") && !is_file_error("transfer.wrong_credentials"));
}
