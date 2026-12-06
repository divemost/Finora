//! The Data tab (transfer, backups, memory, insights, about) against the real core in a temporary folder, driven through the
//! callbacks of the globals the way the controls call them, with a `FakeDesktop` for the file and folder dialogs. There is no event
//! loop in a test: the answers of the background calls come back through the queue of `hook`, which the test empties (`pump`).
//! Also here, ignored by default: the screenshots (`P7_SHOTS=dir P7_THEME=light|dark P7_LANG=en|de`).
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::testkit::hook;
use crate::{AboutState, App, BackupsState, DateCheck, InsightsState, MemoryState, Rules, ShellState, TransferState};
use kb_service::{block_on, AppService, CoreService, DesktopCall, FakeDesktop, NoHttp, DEMO_PASSWORD};
use serde_json::{json, Value};
use slint::{ComponentHandle, Model};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

/// 2026-11-14T10:00:00Z: the clock of the service stands still here.
const NOW_MS: i64 = 1_794_650_400_000;

struct Harness {
    ui: App,
    ctl: Rc<Ctl>,
    service: Arc<CoreService>,
    desktop: Arc<FakeDesktop>,
    dir: tempfile::TempDir,
}

impl Harness {
    /// A service with one account and the dialogs answering `answers` in the order they are asked.
    fn new(theme: &str, lang: &str, answers: Vec<Option<PathBuf>>) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let desktop = Arc::new(FakeDesktop::new(answers));
        let service = Arc::new(CoreService::scenario(dir.path().join("data"), NOW_MS, desktop.clone(), Arc::new(NoHttp)).expect("service"));
        let _window = crate::testkit::window();
        super::super::about::use_desktop(desktop.clone());
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: theme.into(), language: lang.into(), ..Prefs::default() };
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
        Self { ui, ctl, service, desktop, dir }
    }

    /// The Settings page is opened: every section reads what it shows.
    fn open(&self) {
        crate::pages::show(&self.ctl, &self.ui, "settings");
        self.ui.global::<ShellState>().set_page("settings".into());
        self.ui.set_screen("shell".into());
        hook::pump();
    }

    fn call(&self, op: &str, input: Value) -> Value {
        block_on(self.service.invoke(op, input)).unwrap_or_else(|e| panic!("{op}: {}", e.message))
    }

    fn toasts(&self) -> Vec<String> {
        let model = self.ui.get_toasts();
        (0..model.row_count()).filter_map(|i| model.row_data(i)).map(|t| t.message.to_string()).collect()
    }

    fn account_names(&self) -> Vec<String> {
        let list = self.call("accounts.list", json!({}));
        list.as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap().to_owned()).collect()
    }

    /// Types the password into the dialog and presses "Import".
    fn log_in_with_password(&self, password: &str) {
        let t = self.ui.global::<TransferState>();
        t.set_password(password.into());
        t.invoke_fields_edited();
        assert!(t.get_can_submit());
        t.invoke_submit();
        hook::pump();
    }
}

fn path_text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn an_export_is_imported_again_and_replaces_the_data_after_the_login_prompt() {
    crate::testkit::run(|| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("my-export.finora");
        let h = Harness::new("light", "en", vec![Some(file.clone()), Some(file.clone())]);
        h.open();
        h.call("accounts.create", json!({ "name": "Savings", "kind": "savings", "currency": "EUR" }));
        let t = h.ui.global::<TransferState>();

        // Export: the save dialog is asked, the file is written, the toast names the file.
        t.invoke_export();
        hook::pump();
        assert!(file.is_file());
        assert!(h.toasts().iter().any(|m| m == &h.ctl.cat.tv("transfer.exported", &[("file", &path_text(&file))])), "{:?}", h.toasts());

        // The data changes after the export.
        h.call("accounts.create", json!({ "name": "Holiday", "kind": "cash", "currency": "EUR" }));
        assert_eq!(h.account_names(), ["Holiday", "Savings"]);

        // Import: the file is chosen, the dialog asks for the login details and warns that everything is replaced.
        t.invoke_import_open();
        assert!(t.get_dialog_open());
        assert_eq!(t.get_step(), "choose");
        assert_eq!(t.get_dialog_title(), h.ctl.cat.t("transfer.import"));
        t.invoke_choose_file();
        hook::pump();
        assert_eq!(t.get_step(), "login");
        assert_eq!(t.get_file_name(), "my-export.finora");
        assert!(t.get_file_info().starts_with(&h.ctl.cat.t("transfer.kindExport")), "{}", t.get_file_info());
        assert!(t.get_has_password() && !t.get_use_recovery() && !t.get_needs_new_password());
        assert!(!t.get_can_submit(), "nothing typed yet");

        // A wrong password: the answer is an error under the fields (no toast), and the secret is gone from the screen. Nothing
        // was replaced.
        let toasts = h.toasts();
        t.set_password("not the password".into());
        t.invoke_fields_edited();
        t.invoke_submit();
        hook::pump();
        assert_eq!(t.get_password(), "");
        assert_eq!(t.get_step(), "login");
        assert!(t.get_dialog_open());
        let wrong = h.ctl.cat.t("errors.transfer_wrong_credentials");
        assert!(t.get_error().starts_with(&wrong) && t.get_error().contains("EXP-010"), "{}", t.get_error());
        assert_eq!(h.toasts(), toasts, "no toast for a wrong password");
        assert_eq!(h.account_names(), ["Holiday", "Savings"]);
        // Typing again takes the error away.
        t.set_password("x".into());
        t.invoke_fields_edited();
        assert_eq!(t.get_error(), "");

        // The right one, sent with Enter in the field: the data is the exported data, the dialog closes and nothing secret is
        // left.
        t.set_password(DEMO_PASSWORD.into());
        t.invoke_fields_edited();
        let window = crate::testkit::window();
        kb_ui::shot::open(&window, &h.ui, 1000, 800, 1.0);
        for _ in 0..3 {
            drop(kb_ui::shot::pixels(&window));
        }
        kb_ui::shot::press(&window, "Enter");
        hook::pump();
        assert_eq!(h.account_names(), ["Savings"]);
        assert!(!t.get_dialog_open());
        assert_eq!(
            (t.get_password(), t.get_code(), t.get_recovery_key(), t.get_new_a(), t.get_new_b()),
            ("".into(), "".into(), "".into(), "".into(), "".into())
        );
        assert!(h.toasts().contains(&h.ctl.cat.t("transfer.imported")));
        assert!(h.toasts().iter().all(|m| !m.contains(DEMO_PASSWORD) && !m.contains("not the password")));
        // The two dialogs of the desktop were the save dialog and the open dialog.
        assert!(matches!(h.desktop.calls().as_slice(), [DesktopCall::SaveFile { .. }, DesktopCall::OpenFile { .. }]));
    });
}

#[test]
fn an_export_opens_with_the_recovery_key_and_a_cancelled_dialog_changes_nothing() {
    crate::testkit::run(|| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("recovery.finora");
        // The save dialog is cancelled, then answers; the open dialog is cancelled, then answers.
        let h = Harness::new("light", "en", vec![None, Some(file.clone()), None, Some(file.clone())]);
        h.open();
        let t = h.ui.global::<TransferState>();
        t.invoke_export();
        hook::pump();
        assert!(!file.exists() && h.toasts().is_empty());
        let key = h.call("auth.newRecoveryKey", json!({ "current": DEMO_PASSWORD }))["recoveryKey"].as_str().unwrap().to_owned();
        t.invoke_export();
        hook::pump();
        assert!(file.is_file());

        h.call("accounts.create", json!({ "name": "Later", "kind": "cash", "currency": "EUR" }));
        t.invoke_import_open();
        t.invoke_choose_file();
        hook::pump();
        assert_eq!(t.get_step(), "choose", "a cancelled open dialog leaves the first step");
        t.invoke_choose_file();
        hook::pump();
        assert_eq!(t.get_step(), "login");

        // The recovery key instead of the password; a key that is not complete does not enable the button.
        t.invoke_toggle_recovery();
        assert!(t.get_use_recovery());
        t.set_recovery_key("ABCD-EFGH".into());
        t.invoke_fields_edited();
        assert!(!t.get_can_submit());
        t.set_recovery_key(key.as_str().into());
        t.invoke_fields_edited();
        assert!(t.get_can_submit());
        t.invoke_submit();
        hook::pump();
        assert_eq!(t.get_recovery_key(), "");
        assert!(!t.get_dialog_open());
        assert!(!h.account_names().contains(&"Later".to_owned()));
        assert!(h.toasts().iter().all(|m| !m.contains(&key)));
    });
}

#[test]
fn cancelling_the_import_dialog_drops_the_file_and_what_was_typed() {
    crate::testkit::run(|| {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("x.finora");
        let h = Harness::new("light", "en", vec![Some(file.clone()), Some(file.clone())]);
        h.open();
        let t = h.ui.global::<TransferState>();
        t.invoke_export();
        hook::pump();
        t.invoke_import_open();
        t.invoke_choose_file();
        hook::pump();
        t.set_password("typed secret".into());
        t.invoke_cancel();
        assert!(!t.get_dialog_open());
        assert_eq!(t.get_password(), "");
        assert_eq!(t.get_step(), "choose");
        // Without a file the button of the dialog does nothing even when pressed.
        let before = h.toasts().len();
        t.invoke_submit();
        hook::pump();
        assert_eq!(h.toasts().len(), before);
    });
}

#[test]
fn a_backup_folder_is_chosen_a_backup_made_listed_and_restored_with_confirmation_of_the_login() {
    crate::testkit::run(|| {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("Backups folder");
        std::fs::create_dir(&folder).unwrap();
        // The switch asks for a folder first: cancelled, then chosen; "Choose…" is the same dialog.
        let h = Harness::new("light", "en", vec![None, Some(folder.clone())]);
        h.open();
        let b = h.ui.global::<BackupsState>();
        assert_eq!(b.get_folder_text(), h.ctl.cat.t("settings.noFolder"));
        assert!(!b.get_auto_enabled() && b.get_folder() == "" && b.get_rows().row_count() == 0);

        b.set_auto_enabled(true);
        b.invoke_auto_toggled(true);
        hook::pump();
        assert!(!b.get_auto_enabled(), "no folder chosen: the switch goes back off");

        b.invoke_choose_folder();
        hook::pump();
        // The folder is shown as the path, as it is.
        assert_eq!(b.get_folder(), path_text(&folder));
        assert_eq!(b.get_folder_text(), path_text(&folder));

        h.call("accounts.create", json!({ "name": "Before", "kind": "cash", "currency": "EUR" }));
        b.invoke_run_now();
        hook::pump();
        let saved = h.ctl.cat.tv("settings.backupSaved", &[("file", &path_text(&folder.join("finora-backup-")))]);
        let prefix = saved.trim_end_matches(&path_text(&folder.join("finora-backup-"))).to_owned();
        assert!(h.toasts().iter().any(|m| m.starts_with(&prefix) && m.contains("finora-backup-")), "{:?}", h.toasts());
        assert_eq!(b.get_rows().row_count(), 1);
        let row = b.get_rows().row_data(0).unwrap();
        assert_eq!(row.tier, h.ctl.cat.t("settings.tier.recent"));
        assert!(row.recent && row.size.ends_with(" KB"));
        assert_eq!(b.get_more_text(), "");

        // The folder can be opened with the system's program.
        b.invoke_open_folder();
        hook::pump();
        assert_eq!(h.desktop.calls().last(), Some(&DesktopCall::OpenPath(folder.clone())));

        // More than six backups: the list is cut and "Show all" shows the rest.
        for day in 1..=8 {
            std::fs::copy(
                std::fs::read_dir(&folder).unwrap().next().unwrap().unwrap().path(),
                folder.join(format!("finora-backup-2026-10-{day:02}_090000.finora")),
            )
            .unwrap();
        }
        h.ctl.reload_backups();
        hook::pump();
        assert_eq!(b.get_rows().row_count(), 6);
        assert_eq!(b.get_more_text(), h.ctl.cat.tn("settings.showAllBackups", Some(9), &[]));
        b.invoke_toggle_all();
        assert_eq!(b.get_rows().row_count(), 9);
        assert_eq!(b.get_more_text(), h.ctl.cat.t("settings.showFewer"));
        b.invoke_toggle_all();

        // The newest backup is restored: the dialog is the import dialog, the file is prepared by the service (no path).
        h.call("accounts.create", json!({ "name": "After", "kind": "cash", "currency": "EUR" }));
        b.invoke_restore(0);
        hook::pump();
        let t = h.ui.global::<TransferState>();
        assert!(t.get_dialog_open() && t.get_step() == "login");
        assert_eq!(t.get_dialog_title(), h.ctl.cat.t("settings.restoreTitle"));
        assert!(t.get_file_name().starts_with("finora-backup-"));
        assert!(t.get_file_info().starts_with(&h.ctl.cat.t("transfer.kindBackup")), "{}", t.get_file_info());
        assert!(!t.get_can_submit());
        h.log_in_with_password(DEMO_PASSWORD);
        assert_eq!(h.account_names(), ["Before"]);
        // A backup brings its automatic-backup setting along switched off: the notice says so and only "Continue" closes the dialog.
        assert!(t.get_dialog_open() && t.get_step() == "notice", "{:?}", h.toasts());
        assert!(t.get_notice().contains(&h.ctl.cat.t("transfer.reset.autoBackup")), "{}", t.get_notice());
        t.invoke_notice_done();
        assert!(!t.get_dialog_open());
    });
}

#[test]
fn the_memory_adds_changes_and_forgets_and_refuses_numbers() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en", vec![]);
        h.open();
        let m = h.ui.global::<MemoryState>();
        assert!(m.get_enabled(), "the memory is on in a new book");
        let limit = h.call("memory.list", json!({}))["limit"].as_u64().unwrap().to_string();
        assert_eq!(m.get_count_text(), h.ctl.cat.tv("memory.items", &[("count", "0"), ("limit", &limit)]));

        m.set_new_text("  I get paid on the 25th ".into());
        m.invoke_add();
        hook::pump();
        assert_eq!(m.get_rows().row_count(), 1);
        let row = m.get_rows().row_data(0).unwrap();
        assert_eq!((row.text.as_str(), row.by.as_str()), ("I get paid on the 25th", h.ctl.cat.t("memory.byYou").as_str()));
        assert_eq!(m.get_new_text(), "", "the field is emptied after an add");

        // A number that looks like an account is refused, in the person's language; what was typed stays to be corrected.
        m.set_new_text("my iban is BE68 5390 0754 7034".into());
        m.invoke_add();
        hook::pump();
        assert_eq!(m.get_rows().row_count(), 1);
        assert_eq!(m.get_new_text(), "my iban is BE68 5390 0754 7034");
        assert_eq!(h.toasts().last().map(String::as_str), Some(h.ctl.cat.t("memory.refused").as_str()));

        // Change one, and a change to a number is refused too.
        m.invoke_edit(0);
        assert_eq!((m.get_editing(), m.get_edit_text()), (0, "I get paid on the 25th".into()));
        m.set_edit_text("I get paid on the 26th".into());
        m.invoke_save_edit();
        hook::pump();
        assert_eq!(m.get_editing(), -1);
        assert_eq!(m.get_rows().row_data(0).unwrap().text, "I get paid on the 26th");
        m.invoke_edit(0);
        m.set_edit_text("card 4111 1111 1111 1111".into());
        m.invoke_save_edit();
        hook::pump();
        assert_eq!(m.get_editing(), 0, "refused: the field stays open");
        assert_eq!(m.get_rows().row_data(0).unwrap().text, "I get paid on the 26th");
        m.invoke_cancel_edit();
        assert_eq!(m.get_editing(), -1);

        // Forget one, then everything after the question.
        m.set_new_text("Colruyt is Groceries".into());
        m.invoke_add();
        hook::pump();
        assert_eq!(m.get_rows().row_count(), 2);
        m.invoke_forget(0);
        hook::pump();
        assert_eq!(m.get_rows().row_count(), 1);
        m.invoke_forget_all();
        assert!(m.get_forget_all_open());
        assert_eq!(m.get_forget_all_text(), h.ctl.cat.tv("memory.forgetAllText", &[("count", "1")]));
        m.invoke_forget_all_confirmed();
        hook::pump();
        assert!(!m.get_forget_all_open());
        assert_eq!(m.get_rows().row_count(), 0);
        assert_eq!(h.call("memory.list", json!({}))["items"], json!([]));

        // Off and on again: the switch is what is saved.
        m.set_enabled(false);
        m.invoke_toggled(false);
        hook::pump();
        assert!(!m.get_enabled(), "{:?}", h.toasts());
        assert_eq!(h.call("memory.list", json!({}))["enabled"], json!(false));
        m.set_enabled(true);
        m.invoke_toggled(true);
        hook::pump();
        assert_eq!(h.call("memory.list", json!({}))["enabled"], json!(true));
    });
}

#[test]
fn the_tips_switch_is_a_preference_and_hidden_tips_come_back() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en", vec![]);
        h.open();
        let i = h.ui.global::<InsightsState>();
        assert!(i.get_enabled());
        assert_eq!(i.get_hint(), h.ctl.cat.t("settings.insightsHint"), "the assistant is on in a new book");
        h.call("settings.update", json!({ "assistantEnabled": false }));
        h.open();
        assert_eq!(i.get_hint(), h.ctl.cat.t("settings.insightsHintLocal"));
        i.set_enabled(false);
        i.invoke_toggled(false);
        hook::pump();
        assert_eq!(h.call("prefs.get", json!({}))["insights"], json!(false));
        i.invoke_restore();
        hook::pump();
        assert!(h.toasts().contains(&h.ctl.cat.t("settings.insightsRestored")), "{:?}", h.toasts());
    });
}

#[test]
fn about_shows_the_version_the_data_folder_and_an_update_row_ready_to_check() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en", vec![]);
        h.open();
        let a = h.ui.global::<AboutState>();
        let version = h.call("app.info", json!({}))["version"].as_str().unwrap().to_owned();
        assert_eq!(a.get_version(), h.ctl.cat.tv("settings.version", &[("version", &format!("{version} (native)"))]));
        assert_eq!(a.get_data_dir(), path_text(&h.dir.path().join("data")));
        hook::pump();
        assert_eq!(a.get_update_hint(), h.ctl.cat.t("native.about.updateIdle"));
        assert!(a.get_update_can_check() && a.get_update_action().is_empty());
        // The notices open through the desktop (no notices file sits next to the test program: the web page opens).
        a.invoke_open_notices();
        assert!(matches!(h.desktop.calls().as_slice(), [DesktopCall::OpenUrl(u)] if u.starts_with("https://")), "{:?}", h.desktop.calls());
    });
}

/// The sections in their states (`P7_SHOTS`, `P7_THEME`, `P7_LANG`).
#[test]
#[ignore = "writes screenshots: needs P7_SHOTS"]
fn screenshots() {
    use kb_ui::shot;
    crate::testkit::run(|| {
        let (Ok(dir), theme, lang) = (
            std::env::var("P7_SHOTS"),
            std::env::var("P7_THEME").unwrap_or("light".into()),
            std::env::var("P7_LANG").unwrap_or("en".into()),
        ) else {
            return;
        };
        let scratch = tempfile::tempdir().unwrap();
        let folder = scratch.path().join("Documents").join("Finora backups");
        std::fs::create_dir_all(&folder).unwrap();
        let export = scratch.path().join("finora-export.finora");
        let h = Harness::new(&theme, &lang, vec![Some(folder.clone()), Some(export.clone()), Some(export.clone())]);
        h.ctl.set_theme(&h.ui, theme == "dark");
        h.call("memory.setEnabled", json!({ "enabled": true }));
        for text in ["I get paid on the 25th", "Colruyt is Groceries", "Never on a Sunday"] {
            h.call("memory.add", json!({ "text": text }));
        }
        h.open();
        let window = crate::testkit::window();
        shot::open(&window, &h.ui, 1440, 1400, 1.0);
        let out = |name: &str| PathBuf::from(&dir).join(format!("{name}-{theme}-{lang}.png"));
        let snap = |name: &str| {
            hook::pump();
            slint::platform::update_timers_and_animations();
            shot::write_png(&window, &out(name));
        };
        let tab = |n: i32| h.ui.global::<crate::SettingsState>().set_tab(n);
        let b = h.ui.global::<BackupsState>();
        b.invoke_choose_folder();
        hook::pump();
        b.invoke_run_now();
        hook::pump();
        for day in 1..=8 {
            let first = std::fs::read_dir(&folder).unwrap().next().unwrap().unwrap().path();
            std::fs::copy(first, folder.join(format!("finora-backup-2026-10-{day:02}_090000.finora"))).unwrap();
        }
        h.ctl.reload_backups();
        hook::pump();
        tab(2);
        snap("data-tab");
        tab(0);
        snap("general-insights");
        tab(3);
        snap("assistant-memory");
        h.ui.global::<MemoryState>().invoke_edit(1);
        snap("memory-edit");
        tab(4);
        snap("about");
        tab(2);
        h.ui.global::<TransferState>().invoke_export();
        hook::pump();
        h.ui.global::<TransferState>().invoke_import_open();
        snap("import-choose");
        h.ui.global::<TransferState>().invoke_choose_file();
        snap("import-login");
        h.ui.global::<TransferState>().invoke_toggle_recovery();
        snap("import-recovery");
        h.ui.global::<MemoryState>().set_forget_all_text(h.ctl.cat.tv("memory.forgetAllText", &[("count", "3")]).into());
        h.ui.global::<TransferState>().invoke_cancel();
        h.ui.global::<MemoryState>().set_forget_all_open(true);
        tab(3);
        snap("memory-forget-all");
    });
}
