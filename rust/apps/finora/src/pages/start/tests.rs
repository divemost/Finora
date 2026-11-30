//! Get started against the real core on a temporary database, driven through the callbacks of `StartState` the way the controls
//! call them. A reload after a change (`Ctl::reload` runs on a thread and needs the event loop) is stood in for by `show`, which
//! fetches the Overview again and hands it to `show_overview` as the reload does. Also here, ignored by default: the screenshots
//! (`P7_SHOTS=dir P7_THEME=light|dark P7_LANG=en|de`).
use super::*;
use crate::pages::year::testkit::Harness;
use crate::testkit::hook;
use crate::{AccountFormState, ImportState, TransferState};
use kb_service::{AppService, CoreService};
use kb_ui::shot;
use serde_json::json;
use std::sync::Arc;

fn harness_with(theme: &str, lang: &str) -> Harness {
    let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
    Harness::new(service, theme, lang)
}

fn harness() -> Harness {
    harness_with("light", "en")
}

fn state(h: &Harness) -> StartState<'_> {
    h.ui.global::<StartState>()
}

/// The Overview is fetched and shown, as after the app's reload.
fn show(h: &Harness) {
    let data = crate::view::fetch(h.service.as_ref(), 2026, 11, &mut |_, _, _| {});
    h.ctl.show_overview(&h.ui, data, false);
    h.ui.global::<ShellState>().set_page("overview".into());
    h.ui.set_screen("shell".into());
    hook::pump();
}

fn archive_all(h: &Harness) {
    for a in h.call("accounts.list", json!({})).as_array().unwrap() {
        h.call("accounts.update", json!({ "id": a["id"], "archived": true }));
    }
}

fn page(h: &Harness) -> String {
    h.ui.global::<ShellState>().get_page().to_string()
}

/// Draws a frame so that the components behind `if` exist and their `init` has run.
fn draw(h: &Harness) {
    shot::open(&h.window, &h.ui, 1440, 900, 1.0);
    hook::pump();
    for _ in 0..3 {
        drop(shot::pixels(&h.window));
    }
}

#[test]
fn the_month_of_a_date() {
    assert_eq!(month_of("2026-11-03"), Some((2026, 11)));
    assert_eq!(month_of("2026-13-03"), None);
    assert_eq!(month_of("nonsense"), None);
}

#[test]
fn the_screen_follows_the_accounts() {
    let list = |v: serde_json::Value| Ok(v);
    let none = list(json!({ "accounts": [] }));
    assert_eq!(screen(&Err(kb_service::AppError::failed()), &none), Screen::Overview);
    assert_eq!(screen(&list(json!([])), &none), Screen::Start);
    assert_eq!(screen(&list(json!([{ "transactionCount": 0, "lastBankBalance": null, "archived": false }])), &none), Screen::Start);
    assert_eq!(screen(&list(json!([{ "transactionCount": 3, "lastBankBalance": null, "archived": true }])), &none), Screen::Overview);
    assert_eq!(screen(&list(json!([{ "transactionCount": 0, "lastBankBalance": { "date": "2026-11-01" } }])), &none), Screen::Overview);
    assert_eq!(
        screen(&list(json!([{ "transactionCount": 0, "lastBankBalance": null }, { "transactionCount": 1 }])), &none),
        Screen::Overview
    );
    // An investment value counts as data; so does anything that could not be read.
    let valued = list(
        json!({ "accounts": [{ "id": 1, "lastValuation": null }, { "id": 2, "lastValuation": { "date": "2026-11-01", "valueCents": 5000 } }] }),
    );
    let empty = list(json!([{ "transactionCount": 0, "lastBankBalance": null }]));
    assert_eq!(screen(&empty, &valued), Screen::Overview);
    assert_eq!(screen(&empty, &list(json!({ "accounts": [{ "id": 1, "lastValuation": null }] }))), Screen::Start);
    assert_eq!(screen(&empty, &Err(kb_service::AppError::failed())), Screen::Overview);
    assert!(book_is_empty(&empty) && !book_is_empty(&Err(kb_service::AppError::failed())));
}

#[test]
fn an_investment_value_brings_the_overview() {
    crate::testkit::run(|| {
        let h = harness();
        let id = h.call("accounts.create", json!({ "name": "Shares", "kind": "investment", "currency": "EUR" }))["id"].as_i64().unwrap();
        show(&h);
        assert!(state(&h).get_visible());
        h.call("valuations.set", json!({ "accountId": id, "date": "2026-11-10", "valueCents": 250_000 }));
        show(&h);
        assert!(!state(&h).get_visible());
    });
}

#[test]
fn an_empty_book_shows_get_started_and_a_transaction_brings_the_overview_back() {
    crate::testkit::run(|| {
        let h = harness();
        show(&h);
        assert!(state(&h).get_visible());
        assert!(!state(&h).get_needs_account());
        assert_eq!(state(&h).get_step_text(), "");
        assert_eq!(state(&h).get_privacy(), "Everything stays on this computer, encrypted.");

        h.call("transactions.create", json!({ "accountId": 1, "bookingDate": "2026-11-03", "amountCents": -450, "description": "Coffee" }));
        show(&h);
        assert!(!state(&h).get_visible());
    });
}

#[test]
fn the_overview_tip_follows_the_preference_and_its_close_button_ends_it() {
    crate::testkit::run(|| {
        let h = harness();
        let ov = h.ui.global::<crate::Ov>();
        h.call("transactions.create", json!({ "accountId": 1, "bookingDate": "2026-11-03", "amountCents": -450, "description": "Coffee" }));
        show(&h);
        assert!(!ov.get_first_tip_visible(), "a missing value hides the tip");

        h.ctl.first_tip(false);
        assert_eq!(h.call("prefs.get", json!({}))["firstTipDone"], false);
        show(&h);
        assert!(ov.get_first_tip_visible());
        assert_eq!(ov.get_first_tip_text(), "Tip: give uncategorised transactions a category, and your budgets fill in by themselves.");

        ov.invoke_first_tip_close();
        assert!(!ov.get_first_tip_visible());
        assert_eq!(h.call("prefs.get", json!({}))["firstTipDone"], true);
        show(&h);
        assert!(!ov.get_first_tip_visible());
    });
}

#[test]
fn a_toast_with_a_button_runs_its_action_once_and_goes_away() {
    crate::testkit::run(|| {
        let h = harness();
        let ran = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = ran.clone();
        h.ctl.action_toast("success", "Done".into(), "Undo".into(), move |_| seen.set(seen.get() + 1));
        let toasts = h.ui.get_action_toasts();
        assert_eq!(slint::Model::row_count(&toasts), 1);
        let id = slint::Model::row_data(&toasts, 0).unwrap().id;
        h.ui.invoke_toast_action(id);
        h.ui.invoke_toast_action(id);
        assert_eq!(ran.get(), 1);
        assert_eq!(slint::Model::row_count(&toasts), 0);

        h.ctl.action_toast("success", "Again".into(), "Undo".into(), |_| panic!("not pressed"));
        h.ui.invoke_dismiss_toast(slint::Model::row_data(&toasts, 0).unwrap().id);
        assert_eq!(slint::Model::row_count(&toasts), 0);
    });
}

#[test]
fn locking_removes_a_toast_with_a_button_and_its_action() {
    crate::testkit::run(|| {
        let h = harness();
        h.ctl.action_toast("success", "Done".into(), "Show".into(), |_| panic!("not pressed"));
        let id = slint::Model::row_data(&h.ui.get_action_toasts(), 0).unwrap().id;
        h.ctl.forget_session_screens(&h.ui);
        assert_eq!(slint::Model::row_count(&h.ui.get_action_toasts()), 0);
        h.ui.invoke_toast_action(id);
    });
}

#[test]
fn a_checked_bank_balance_is_data_too() {
    crate::testkit::run(|| {
        let h = harness();
        h.call("balances.set", json!({ "accountId": 1, "date": "2026-11-10", "balanceCents": 100_000 }));
        show(&h);
        assert!(!state(&h).get_visible());
    });
}

#[test]
fn without_an_active_account_the_card_asks_for_one_then_offers_the_file() {
    crate::testkit::run(|| {
        let h = harness();
        archive_all(&h);
        show(&h);
        assert!(state(&h).get_visible() && state(&h).get_needs_account());
        assert_eq!(state(&h).get_step_text(), "Step 1 of 2 · Which account is this for?");

        state(&h).invoke_add_account_clicked();
        hook::pump();
        let form = h.ui.global::<AccountFormState>();
        assert!(form.get_dialog_open() && form.get_is_new());
        assert_eq!(form.get_intro(), "Transactions belong to an account. Add that account first.");
        form.set_name("Current account".into());
        form.invoke_form_edited();
        form.invoke_save();
        hook::pump();
        assert!(!form.get_dialog_open());
        assert!(!state(&h).get_needs_account());
        assert_eq!(state(&h).get_step_text(), "Step 2 of 2 · ✓ Current account added");

        // The reload that follows the new account keeps step 2.
        show(&h);
        assert!(state(&h).get_visible() && !state(&h).get_needs_account());
        assert_eq!(state(&h).get_step_text(), "Step 2 of 2 · ✓ Current account added");

        // "Choose file…" opens Import with the new account picked.
        state(&h).invoke_import_clicked();
        hook::pump();
        assert_eq!(page(&h), "import");
        let id =
            h.call("accounts.list", json!({})).as_array().unwrap().iter().find(|a| a["name"] == "Current account").unwrap()["id"].clone();
        let imp = h.ui.global::<ImportState>();
        assert!(imp.get_has_accounts());
        let picked = slint::Model::row_data(&imp.get_accounts(), imp.get_account_index() as usize).unwrap();
        assert!(picked.starts_with("Current account"), "{picked} ({id})");
    });
}

#[test]
fn adding_by_hand_without_an_account_asks_for_one_first_and_then_opens_the_new_transaction() {
    crate::testkit::run(|| {
        let h = harness();
        archive_all(&h);
        show(&h);
        state(&h).invoke_manual_clicked();
        hook::pump();
        let form = h.ui.global::<AccountFormState>();
        assert!(form.get_dialog_open());
        form.set_name("Wallet".into());
        form.invoke_form_edited();
        form.invoke_save();
        hook::pump();
        assert_eq!(page(&h), "transactions");
        assert!(h.ui.global::<crate::TransactionsState>().get_edit_open());
    });
}

#[test]
fn adding_by_hand_with_an_account_opens_the_new_transaction_in_it() {
    crate::testkit::run(|| {
        let h = harness();
        show(&h);
        state(&h).invoke_manual_clicked();
        hook::pump();
        assert_eq!(page(&h), "transactions");
        assert!(h.ui.global::<crate::TransactionsState>().get_edit_open());
    });
}

#[test]
fn restore_opens_the_restore_dialog_and_import_goes_to_the_page() {
    crate::testkit::run(|| {
        let h = harness();
        show(&h);
        state(&h).invoke_restore_clicked();
        let transfer = h.ui.global::<TransferState>();
        assert!(transfer.get_dialog_open());
        assert_eq!(transfer.get_dialog_title(), "Restore a backup or move computers");

        state(&h).invoke_import_clicked();
        assert_eq!(page(&h), "import");
    });
}

#[test]
fn the_assistant_link_opens_the_panel_and_asks_for_the_message_box() {
    crate::testkit::run(|| {
        let h = harness();
        show(&h);
        assert!(state(&h).get_assistant_visible());
        state(&h).invoke_assistant_clicked();
        assert!(h.ui.global::<ShellState>().get_assistant_open());
        assert!(h.ui.global::<crate::AssistantPanelState>().get_focus_request());

        h.call("settings.update", json!({ "assistantEnabled": false }));
        show(&h);
        assert!(!state(&h).get_assistant_visible());
    });
}

#[test]
fn the_title_takes_the_focus_unless_a_dialog_is_open() {
    crate::testkit::run(|| {
        let h = harness();
        h.ui.global::<ShellState>().set_page("transactions".into());
        h.ui.set_screen("shell".into());
        draw(&h);
        show(&h);
        draw(&h);
        assert!(state(&h).get_title_focused());

        // A dialog that is open keeps its focus when the page appears under it.
        let h = harness();
        h.ui.global::<ShellState>().set_page("transactions".into());
        h.ui.set_screen("shell".into());
        draw(&h);
        h.ui.global::<AccountFormState>().set_dialog_open(true);
        let data = crate::view::fetch(h.service.as_ref(), 2026, 11, &mut |_, _, _| {});
        h.ctl.show_overview(&h.ui, data, false);
        h.ui.global::<ShellState>().set_page("overview".into());
        draw(&h);
        assert!(state(&h).get_visible());
        assert!(!state(&h).get_title_focused());
    });
}

#[test]
fn the_file_card_takes_the_focus_after_an_account_was_added() {
    crate::testkit::run(|| {
        let h = harness();
        archive_all(&h);
        h.ui.global::<ShellState>().set_page("overview".into());
        draw(&h);
        show(&h);
        draw(&h);
        state(&h).invoke_add_account_clicked();
        hook::pump();
        let form = h.ui.global::<AccountFormState>();
        form.set_name("Current".into());
        form.invoke_form_edited();
        form.invoke_save();
        hook::pump();
        draw(&h);
        assert!(state(&h).get_import_focused());
    });
}

#[test]
fn the_overview_accounts_card_leads_to_the_accounts_page() {
    crate::testkit::run(|| {
        let h = harness();
        h.call("transactions.create", json!({ "accountId": 1, "bookingDate": "2026-11-03", "amountCents": -450, "description": "Coffee" }));
        show(&h);
        draw(&h);
        // The ghost button in the header of the accounts card goes through the shell's `go`.
        h.ui.global::<ShellState>().invoke_go("accounts".into());
        hook::pump();
        assert_eq!(page(&h), "accounts");
    });
}

/// The Get started view in its states (`P7_SHOTS`, `P7_THEME`, `P7_LANG`).
#[test]
#[ignore = "writes screenshots: needs P7_SHOTS"]
fn screenshots() {
    crate::testkit::run(|| {
        let (Ok(dir), theme, lang) = (
            std::env::var("P7_SHOTS"),
            std::env::var("P7_THEME").unwrap_or("light".into()),
            std::env::var("P7_LANG").unwrap_or("en".into()),
        ) else {
            return;
        };
        let out = |name: &str| std::path::PathBuf::from(&dir).join(format!("{name}-{theme}-{lang}.png"));
        let snap = |h: &Harness, name: &str, width: u32| {
            shot::open(&h.window, &h.ui, width, 900, 1.0);
            hook::pump();
            slint::platform::update_timers_and_animations();
            shot::write_png(&h.window, &out(name));
        };
        for (name, width) in [("overview-start", 1440), ("overview-start-narrow", 780)] {
            let h = harness_with(&theme, &lang);
            h.ui.global::<ShellState>().set_page("overview".into());
            show(&h);
            snap(&h, name, width);
        }
        for (name, width) in [("overview-start-account", 1440), ("overview-start-account-narrow", 780)] {
            let h = harness_with(&theme, &lang);
            archive_all(&h);
            h.ui.global::<ShellState>().set_page("overview".into());
            show(&h);
            snap(&h, name, width);
        }
        let h = harness_with(&theme, &lang);
        archive_all(&h);
        h.ui.global::<ShellState>().set_page("overview".into());
        show(&h);
        state(&h).invoke_add_account_clicked();
        hook::pump();
        let form = h.ui.global::<AccountFormState>();
        form.set_name("Current account".into());
        form.invoke_form_edited();
        form.invoke_save();
        hook::pump();
        snap(&h, "overview-start-added", 1440);
        // The Overview that follows, with its "All accounts" button.
        h.call("transactions.create", json!({ "accountId": 1, "bookingDate": "2026-11-03", "amountCents": -450, "description": "Coffee" }));
        show(&h);
        snap(&h, "overview-accounts", 1440);
        // The tip after a first import, and the toast after a first transaction by hand.
        h.ctl.first_tip(false);
        show(&h);
        snap(&h, "overview-tip", 1440);
        h.ctl.ready_toast("2026-11-03");
        snap(&h, "overview-ready-toast", 1440);
    });
}
