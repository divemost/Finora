//! New warnings: the seen keys (saved in the encrypted settings and pruned), when a toast, the dot or nothing shows (window in
//! front, locked, dialog, Overview, switch), the name of the Overview item, and the failed automatic backup. No event loop: the
//! answers of the background calls come back through the queue of `hook`, which the test empties.
use super::*;
use crate::pages::year::testkit::Harness;
use crate::testkit::hook;
use kb_service::{AppEvent, AppService, CoreService};
use serde_json::json;
use slint::Model;
use std::sync::Arc;

fn situation<'a>(page: &'a str) -> Situation<'a> {
    Situation { enabled: true, count: 1, unlocked: true, in_front: true, page, dialog_open: false }
}

#[test]
fn the_window_is_in_front_when_it_has_the_focus_and_is_not_minimised() {
    assert!(window_in_front(true, false));
    assert!(!window_in_front(false, false));
    assert!(!window_in_front(true, true));
}

#[test]
fn what_a_new_warning_does() {
    let act = |f: &dyn Fn(&mut Situation)| {
        let mut st = situation("budgets");
        f(&mut st);
        notice_action(&st)
    };
    assert_eq!(act(&|_| {}), NoticeAction::Toast);
    // The Overview shows the rows: seen, no toast.
    assert_eq!(act(&|s| s.page = "overview"), NoticeAction::Seen);
    // A dialog keeps the button out of reach.
    assert_eq!(act(&|s| s.dialog_open = true), NoticeAction::None);
    // Behind other windows, minimised or locked: nothing pops up, and nothing is seen.
    assert_eq!(act(&|s| s.in_front = false), NoticeAction::None);
    assert_eq!(act(&|s| (s.in_front, s.page) = (false, "overview")), NoticeAction::None);
    assert_eq!(act(&|s| s.unlocked = false), NoticeAction::None);
    // The switch is off, or nothing is new.
    assert_eq!(act(&|s| s.enabled = false), NoticeAction::None);
    assert_eq!(act(&|s| s.count = 0), NoticeAction::None);
}

#[test]
fn the_overview_item_is_named_with_the_number_of_new_warnings() {
    assert_eq!(overview_label("Overview", 0, ""), "Overview");
    assert_eq!(overview_label("Overview", 2, "2 new warnings"), "Overview, 2 new warnings");
}

struct Fx {
    h: Harness,
    category: i64,
}

impl Fx {
    fn new() -> Self {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, "light", "en");
        hook::route_controller_calls();
        let list = h.call("categories.list", json!({}));
        let category = list.as_array().unwrap().iter().find(|c| c["kind"] == "expense").unwrap()["id"].as_i64().unwrap();
        Self { h, category }
    }

    /// A budget of 100.00 for this month with this much spent.
    fn spend(&self, cents: i64) {
        self.h.call("budgets.set", json!({ "categoryId": self.category, "month": "2026-11", "amountCents": 10_000 }));
        self.h.call(
            "transactions.create",
            json!({ "accountId": 1, "bookingDate": "2026-11-03", "amountCents": -cents, "description": "Shop", "categoryId": self.category }),
        );
    }

    fn open(&self, page: &str) {
        self.h.ui.set_screen("shell".into());
        self.h.ui.global::<crate::ShellState>().set_page(page.into());
    }

    fn check(&self) {
        self.h.ctl.check_notices();
        hook::pump();
    }

    fn warnings(&self) -> usize {
        self.h.call("alerts.list", json!({})).as_array().unwrap().len()
    }

    fn seen(&self) -> Vec<String> {
        self.h.call("notices.state", json!({}))["seen"].as_array().unwrap().iter().map(|k| k.as_str().unwrap().to_owned()).collect()
    }

    fn toasts(&self) -> Vec<crate::ToastActionItem> {
        self.h.ui.get_action_toasts().iter().collect()
    }

    fn dot(&self) -> bool {
        self.h.ui.global::<crate::ShellState>().get_overview_dot()
    }

    fn name(&self) -> String {
        self.h.ui.global::<crate::ShellState>().get_overview_label().to_string()
    }

    fn front(&self, on: bool) {
        self.h.ctl.window_changed(on, false);
    }
}

#[test]
fn a_new_warning_waits_for_the_window_then_shows_one_toast_with_show_and_the_dot() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.spend(8_500);
        assert_eq!(fx.warnings(), 1);
        fx.open("transactions");
        fx.check();
        // Behind other windows: the dot (and its name) are there, nothing pops up.
        assert!(fx.dot());
        assert_eq!(fx.name(), "Overview, 1 new warning");
        assert!(fx.toasts().is_empty());
        // The window comes to the front: one toast, a warning with "Show", not an alert.
        fx.front(true);
        let toasts = fx.toasts();
        assert_eq!(toasts.len(), 1);
        assert_eq!((toasts[0].tone.as_str(), toasts[0].action.as_str()), ("warning", "Show"));
        assert!(toasts[0].message.contains("85% of the budget used (€85,00 of €100,00)"), "{}", toasts[0].message);
        // The same warning is never announced twice.
        fx.front(false);
        fx.front(true);
        assert_eq!(fx.toasts().len(), 1);
        // "Show" opens the page of the warning and marks it seen: the dot goes and the key is saved.
        fx.h.ctl.run_toast_action(toasts[0].id);
        hook::pump();
        assert_eq!(fx.h.ui.global::<crate::ShellState>().get_page(), "budgets");
        assert!(!fx.dot());
        assert_eq!(fx.name(), "");
        assert!(fx.toasts().is_empty());
        assert_eq!(fx.seen().len(), 1);
    });
}

#[test]
fn several_new_warnings_make_one_toast_with_their_number_that_opens_the_overview() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.spend(8_500);
        // A second warning: another category over its budget.
        let other = fx.h.call("categories.list", json!({})).as_array().unwrap().iter().filter(|c| c["kind"] == "expense").nth(1).unwrap()
            ["id"]
            .as_i64()
            .unwrap();
        fx.h.call("budgets.set", json!({ "categoryId": other, "month": "2026-11", "amountCents": 10_000 }));
        fx.h.call(
            "transactions.create",
            json!({ "accountId": 1, "bookingDate": "2026-11-04", "amountCents": -12_000, "description": "Shop", "categoryId": other }),
        );
        assert_eq!(fx.warnings(), 2);
        fx.open("accounts");
        fx.front(true);
        fx.check();
        let toasts = fx.toasts();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].message, "2 new warnings");
        assert_eq!(fx.name(), "Overview, 2 new warnings");
        fx.h.ctl.run_toast_action(toasts[0].id);
        hook::pump();
        // On the Overview with the window in front they are seen at once.
        assert_eq!(fx.h.ui.global::<crate::ShellState>().get_page(), "overview");
        assert!(!fx.dot());
        assert_eq!(fx.seen().len(), 2);
    });
}

#[test]
fn no_toast_on_the_overview_or_with_a_dialog_open_and_seen_keys_are_saved_then_pruned() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.spend(8_500);
        fx.front(true);
        // A dialog is open (the report dialog): only the dot.
        fx.open("transactions");
        fx.h.ui.global::<crate::ReportState>().set_open(true);
        fx.check();
        assert!(fx.dot() && fx.toasts().is_empty());
        fx.h.ui.global::<crate::ReportState>().set_open(false);
        // The Overview: no toast, the warning is seen, saved and the dot goes.
        fx.h.ctl.go("overview");
        hook::pump();
        assert!(fx.toasts().is_empty());
        assert!(!fx.dot());
        let key = fx.seen();
        assert_eq!(key.len(), 1, "{key:?}");
        assert!(key[0].starts_with("budget:2026-11:"), "{key:?}");
        // After a restart (a new look at the saved state) it is not new.
        fx.open("transactions");
        fx.check();
        assert!(!fx.dot() && fx.toasts().is_empty());
        // The budget grows: the warning is gone, and its key is forgotten.
        fx.h.call("budgets.set", json!({ "categoryId": fx.category, "month": "2026-11", "amountCents": 100_000 }));
        fx.check();
        assert!(fx.seen().is_empty());
    });
}

#[test]
fn with_the_switch_off_there_is_no_toast_and_no_dot() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.spend(8_500);
        fx.front(true);
        fx.open("transactions");
        fx.h.call("notices.setEnabled", json!({ "enabled": false }));
        fx.check();
        assert!(!fx.dot() && fx.toasts().is_empty());
        assert_eq!(fx.name(), "");
        // Nothing was marked seen either, so the warning is new again when the switch goes on.
        assert!(fx.seen().is_empty());
        fx.h.call("notices.setEnabled", json!({ "enabled": true }));
        fx.check();
        assert!(fx.dot());
        assert_eq!(fx.toasts().len(), 1);
    });
}

#[test]
fn a_locked_app_forgets_the_warnings_and_shows_nothing() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.spend(8_500);
        fx.front(true);
        fx.open("transactions");
        fx.check();
        assert!(fx.dot());
        fx.h.ctl.forget_session_screens(&fx.h.ui);
        assert!(!fx.dot() && fx.toasts().is_empty());
        // A late answer on the lock screen does nothing.
        fx.h.ui.set_screen("lock".into());
        fx.check();
        assert!(!fx.dot() && fx.toasts().is_empty());
    });
}

#[test]
fn a_failed_automatic_backup_is_an_error_toast_with_its_code_and_report() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.open("overview");
        fx.h.ctl.on_event(&fx.h.ui, AppEvent::BackupFailed { code: "backup.write_failed".into(), message: "x".into() });
        let toasts = fx.toasts();
        assert_eq!(toasts.len(), 1);
        assert_eq!((toasts[0].tone.as_str(), toasts[0].action.as_str()), ("error", "Report"));
        assert!(toasts[0].message.contains("BAK-004"), "{}", toasts[0].message);
    });
}

#[test]
fn an_automatic_backup_that_worked_is_silent() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.open("overview");
        fx.h.ctl.on_event(&fx.h.ui, AppEvent::BackupCompleted { file: "/tmp/x.finora".into(), automatic: true });
        assert!(fx.toasts().is_empty() && fx.h.ui.get_toasts().row_count() == 0);
    });
}

#[test]
fn the_first_backup_after_switching_them_on_says_it_was_saved() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.open("overview");
        fx.h.ctl.on_event(&fx.h.ui, AppEvent::BackupCompleted { file: "/tmp/x.finora".into(), automatic: false });
        let toasts: Vec<_> = fx.h.ui.get_toasts().iter().collect();
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].tone, "success");
        assert!(toasts[0].message.contains("/tmp/x.finora"), "{}", toasts[0].message);
    });
}

#[test]
fn show_moves_the_focus_to_the_heading_of_the_page_it_opens() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.spend(8_500);
        fx.front(true);
        fx.open("transactions");
        fx.check();
        let focus = fx.h.ui.global::<crate::PageFocus>();
        assert!(!focus.get_title_focused());
        let toasts = fx.toasts();
        fx.h.ctl.run_toast_action(toasts[0].id);
        hook::pump();
        fx.h.window.dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
        kb_ui::shot::open(&fx.h.window, &fx.h.ui, 1100, 700, 1.0);
        drop(kb_ui::shot::pixels(&fx.h.window));
        // The heading takes the request a moment after the page showed.
        std::thread::sleep(std::time::Duration::from_millis(120));
        slint::platform::update_timers_and_animations();
        drop(kb_ui::shot::pixels(&fx.h.window));
        assert_eq!(fx.h.ui.global::<crate::ShellState>().get_page(), "budgets");
        assert!(focus.get_title_focused());
        assert!(!focus.get_pending());
    });
}

#[test]
#[ignore = "writes screenshots: needs NOTICES_SHOTS"]
fn screenshots() {
    crate::testkit::run(|| {
        let Ok(dir) = std::env::var("NOTICES_SHOTS") else { return };
        let out = |name: &str| std::path::PathBuf::from(&dir).join(format!("{name}-light.png"));
        let snap = |fx: &Fx, w: u32, h: u32, name: &str| {
            kb_ui::shot::open(&fx.h.window, &fx.h.ui, w, h, 1.0);
            hook::pump();
            slint::platform::update_timers_and_animations();
            kb_ui::shot::write_png(&fx.h.window, &out(name));
        };
        let fx = Fx::new();
        fx.spend(8_500);
        fx.front(true);
        fx.open("transactions");
        fx.check();
        snap(&fx, 1100, 700, "toast-and-dot");
        let fx = Fx::new();
        fx.spend(8_500);
        fx.open("settings");
        fx.h.ui.global::<crate::SettingsState>().set_tab(0);
        crate::pages::show(&fx.h.ctl, &fx.h.ui, "settings");
        fx.check();
        snap(&fx, 1100, 2700, "settings-switch");
    });
}

#[test]
fn only_the_latest_of_overlapping_checks_counts_and_none_after_a_lock() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.spend(8_500);
        fx.open("transactions");
        // Two checks that overlap: the answer of the first is dropped.
        fx.h.ctl.check_notices();
        fx.h.ctl.check_notices();
        hook::pump();
        assert_eq!(fx.h.ctl.notices.borrow().loads, 1);
        assert!(fx.dot());
        // A check that a lock overtakes: its answer is dropped, nothing shows on the lock screen.
        fx.h.ctl.check_notices();
        fx.h.ctl.forget_session_screens(&fx.h.ui);
        hook::pump();
        assert_eq!(fx.h.ctl.notices.borrow().loads, 1);
        assert!(!fx.dot());
    });
}

#[test]
fn show_does_nothing_while_a_dialog_is_open() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.spend(8_500);
        fx.front(true);
        fx.open("transactions");
        fx.check();
        let toasts = fx.toasts();
        assert_eq!(toasts.len(), 1);
        fx.h.ui.global::<crate::ReportState>().set_open(true);
        fx.h.ctl.run_toast_action(toasts[0].id);
        hook::pump();
        // Not taken to Budgets, not seen, no focus request.
        assert_eq!(fx.h.ui.global::<crate::ShellState>().get_page(), "transactions");
        assert!(fx.dot() && fx.seen().is_empty());
        assert!(!fx.h.ui.global::<crate::PageFocus>().get_pending());
    });
}

#[test]
fn a_warning_toast_goes_when_its_warning_is_seen_or_a_dialog_opens() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.spend(8_500);
        fx.front(true);
        fx.open("transactions");
        fx.check();
        assert_eq!(fx.toasts().len(), 1);
        // The Overview is shown with the warning in front of the person: seen, so the toast goes.
        fx.h.ctl.go("overview");
        hook::pump();
        assert!(fx.toasts().is_empty() && !fx.dot());

        // A dialog opens while another warning toast is on screen: the toast goes (its button is out of reach).
        let fx = Fx::new();
        fx.spend(8_500);
        fx.front(true);
        fx.open("transactions");
        fx.check();
        assert_eq!(fx.toasts().len(), 1);
        fx.h.ctl.watch_warning_toast();
        assert_eq!(fx.toasts().len(), 1);
        fx.h.ui.global::<crate::ReportState>().set_open(true);
        fx.h.ctl.watch_warning_toast();
        assert!(fx.toasts().is_empty());
        assert!(fx.dot());
    });
}

#[test]
fn what_was_announced_stays_announced_after_a_lock() {
    crate::testkit::run(|| {
        let fx = Fx::new();
        fx.spend(8_500);
        fx.front(true);
        fx.open("transactions");
        fx.check();
        assert_eq!(fx.toasts().len(), 1);
        fx.h.ctl.forget_session_screens(&fx.h.ui);
        assert!(fx.toasts().is_empty());
        fx.open("transactions");
        fx.check();
        // The dot is back, the toast is not.
        assert!(fx.dot());
        assert!(fx.toasts().is_empty());
    });
}
