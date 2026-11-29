//! The shared account form against the real core on a temporary database, driven through the callbacks of `AccountFormState` the
//! way the controls call them: what it hands to `then`, the Archive side action and the question before it, the intro.
use super::FormRequest;
use crate::pages::year::testkit::Harness;
use crate::testkit::hook;
use crate::AccountFormState;
use kb_service::{AppService, CoreService};
use serde_json::{json, Value};
use slint::{ComponentHandle, Model};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

fn harness() -> Harness {
    let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
    let h = Harness::new(service, "light", "en");
    h.open("transactions");
    h
}

fn form(h: &Harness) -> AccountFormState<'_> {
    h.ui.global::<AccountFormState>()
}

fn open(h: &Harness, req: FormRequest) {
    h.ctl.open_account_form(req);
    hook::pump();
}

/// An existing account of the temporary database, as `accounts.list` has it.
fn first_account(h: &Harness) -> Value {
    h.call("accounts.list", json!({})).as_array().unwrap()[0].clone()
}

fn account(h: &Harness, id: i64) -> Value {
    h.call("accounts.list", json!({})).as_array().unwrap().iter().find(|a| a["id"] == id).unwrap().clone()
}

fn type_name(h: &Harness, name: &str) {
    form(h).set_name(name.into());
    form(h).invoke_form_edited();
}

fn toasts(h: &Harness) -> Vec<String> {
    h.ui.get_toasts().iter().map(|t| t.message.to_string()).collect()
}

#[test]
fn then_gets_the_new_account_after_create_and_not_after_cancel() {
    crate::testkit::run(|| {
        let h = harness();
        let seen = Rc::new(Cell::new(None));
        let then = {
            let seen = seen.clone();
            Box::new(move |_: &Rc<crate::app::Ctl>, _: &crate::App, account: &Value| seen.set(account["id"].as_i64()))
        };
        open(&h, FormRequest { then: Some(then), ..FormRequest::default() });
        assert!(form(&h).get_dialog_open() && form(&h).get_is_new());
        type_name(&h, "Holiday fund");
        form(&h).invoke_save();
        hook::pump();
        assert!(!form(&h).get_dialog_open());
        let created = h.call("accounts.list", json!({})).as_array().unwrap().iter().find(|a| a["name"] == "Holiday fund").unwrap().clone();
        assert_eq!(seen.get(), created["id"].as_i64());

        let seen = Rc::new(Cell::new(None));
        let then = {
            let seen = seen.clone();
            Box::new(move |_: &Rc<crate::app::Ctl>, _: &crate::App, account: &Value| seen.set(account["id"].as_i64()))
        };
        open(&h, FormRequest { then: Some(then), ..FormRequest::default() });
        type_name(&h, "Never saved");
        form(&h).invoke_cancel();
        assert!(!form(&h).get_dialog_open());
        assert_eq!(seen.get(), None);
        assert!(h.call("accounts.list", json!({})).as_array().unwrap().iter().all(|a| a["name"] != "Never saved"));
    });
}

#[test]
fn editing_an_account_does_not_call_then() {
    crate::testkit::run(|| {
        let h = harness();
        let called = Rc::new(Cell::new(false));
        let then = {
            let called = called.clone();
            Box::new(move |_: &Rc<crate::app::Ctl>, _: &crate::App, _: &Value| called.set(true))
        };
        open(&h, FormRequest { account: Some(first_account(&h)), then: Some(then), ..FormRequest::default() });
        type_name(&h, "Renamed");
        form(&h).invoke_save();
        hook::pump();
        assert!(!form(&h).get_dialog_open() && !called.get());
        assert_eq!(first_account(&h)["name"], "Renamed");
    });
}

#[test]
fn archive_from_edit_archives_and_closes_without_asking_when_clean() {
    crate::testkit::run(|| {
        let h = harness();
        let first = first_account(&h);
        let id = first["id"].as_i64().unwrap();
        open(&h, FormRequest { account: Some(first.clone()), ..FormRequest::default() });
        let actions: Vec<_> = form(&h).get_side_actions().iter().collect();
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].text, "Archive account");
        form(&h).invoke_archive();
        assert!(!form(&h).get_archive_ask_open());
        hook::pump();
        assert!(!form(&h).get_dialog_open());
        assert_eq!(account(&h, id)["archived"], true);
        let name = first["name"].as_str().unwrap();
        assert!(toasts(&h).contains(&format!("{name} archived.")), "{:?}", toasts(&h));
    });
}

#[test]
fn archive_asks_once_when_the_form_has_changes() {
    crate::testkit::run(|| {
        let h = harness();
        let id = first_account(&h)["id"].as_i64().unwrap();
        open(&h, FormRequest { account: Some(account(&h, id)), ..FormRequest::default() });
        type_name(&h, "Changed");
        form(&h).invoke_archive();
        hook::pump();
        assert!(form(&h).get_archive_ask_open() && form(&h).get_dialog_open());
        assert_eq!(account(&h, id)["archived"], false);
        form(&h).invoke_archive_confirmed();
        hook::pump();
        assert!(!form(&h).get_dialog_open() && !form(&h).get_archive_ask_open());
        let archived = account(&h, id);
        assert_eq!(archived["archived"], true);
        assert_ne!(archived["name"], "Changed", "what was typed is not saved");
    });
}

#[test]
fn a_new_or_archived_account_has_no_archive_action_and_the_intro_shows() {
    crate::testkit::run(|| {
        let h = harness();
        open(&h, FormRequest { intro: Some("Add the account first.".into()), ..FormRequest::default() });
        assert_eq!(form(&h).get_intro(), "Add the account first.");
        assert_eq!(form(&h).get_side_actions().row_count(), 0);
        form(&h).invoke_cancel();

        let id = first_account(&h)["id"].as_i64().unwrap();
        h.call("accounts.update", json!({ "id": id, "archived": true }));
        open(&h, FormRequest { account: Some(account(&h, id)), ..FormRequest::default() });
        assert_eq!(form(&h).get_intro(), "");
        assert_eq!(form(&h).get_side_actions().row_count(), 0);
    });
}
