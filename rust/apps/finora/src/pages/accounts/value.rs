//! The dialog of the recorded values of an investment: the list (`valuations.list`), a new value (`valuations.set`) and deleting one
//! (asked first; `valuations.delete` in `networth.rs`).
use super::{Delete, Page};
use crate::app::s;
use crate::{AccountsState, ValueLine};
use kb_ui::amount::{format_amount, parse_amount};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

pub(super) fn wire(state: &AccountsState<'_>) {
    state.on_value_clicked(|id| super::with_page(|p| p.open_value(i64::from(id))));
    state.on_value_save(|| super::with_page(|p| p.save_value()));
    state.on_value_delete(|i| super::with_page(|p| p.ask_delete_value(i as usize)));
}

impl Page {
    /// "Update value" of an investment: the dialog with today's date and the value it has now, and the values recorded so far.
    fn open_value(self: &Rc<Self>, id: i64) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let Some(account) = self.st.borrow().accounts.iter().find(|a| a.id == id).cloned() else { return };
        let state = ui.global::<AccountsState>();
        let initial = format_amount(account.value_cents, &self.amounts());
        state.set_value_title(s(ctl.cat.tv("networth.valueTitle", &[("name", &account.name)])));
        state.set_value_amount_label(s(ctl.cat.tv("networth.value", &[("currency", &account.currency)])));
        state.set_value_date(s(super::iso(ctl.cfg.today)));
        state.set_value_amount(s(initial.as_str()));
        state.set_value_initial(s(initial));
        state.set_value_note("".into());
        state.set_value_error("".into());
        state.set_value_busy(false);
        state.set_values(ModelRc::default());
        self.st.borrow_mut().open = Some(account.clone());
        state.set_dialog("value".into());
        self.load_values(&account);
    }

    pub(super) fn load_values(self: &Rc<Self>, account: &super::Account) {
        let id = account.id;
        self.op("valuations.list", json!({ "accountId": id }), move |p, res| {
            if let Ok(list) = res {
                p.show_values(id, &list);
            }
        });
    }

    /// The recorded values, newest first (what `valuations.list`, `.set` and `.delete` answer).
    fn show_values(&self, account: i64, list: &Value) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let Some(open) = self.st.borrow().open.clone().filter(|a| a.id == account) else { return };
        let fmt = self.formats();
        let items: Vec<(String, i64, String)> = list
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| {
                (
                    v["date"].as_str().unwrap_or_default().to_owned(),
                    v["valueCents"].as_i64().unwrap_or(0),
                    v["note"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect();
        let lines: Vec<ValueLine> = items
            .iter()
            .map(|(date, cents, note)| ValueLine {
                date: s(fmt.date(date)),
                amount: s(fmt.money(*cents, &open.currency)),
                note: s(note.as_str()),
                label: s(ctl.cat.tv("native.networth.deleteLabel", &[("date", &fmt.date(date))])),
            })
            .collect();
        self.st.borrow_mut().listed = items.into_iter().map(|(d, c, _)| (d, c)).collect();
        ui.global::<AccountsState>().set_values(ModelRc::new(VecModel::from(lines)));
    }

    fn save_value(self: &Rc<Self>) {
        let (Some(ui), Some(ctl), Some(account)) = (self.ui.upgrade(), self.ctl(), self.st.borrow().open.clone()) else { return };
        let state = ui.global::<AccountsState>();
        let Some(cents) = parse_amount(&state.get_value_amount(), &self.amounts()) else {
            state.set_value_error(s(ctl.cat.t("budgets.invalid")));
            return;
        };
        let note = state.get_value_note().trim().to_owned();
        state.set_value_error("".into());
        state.set_value_busy(true);
        let input = json!({
            "accountId": account.id,
            "date": state.get_value_date().as_str(),
            "valueCents": cents,
            "note": if note.is_empty() { Value::Null } else { json!(note) },
        });
        self.op("valuations.set", input, move |p, res| {
            let (Some(ui), Some(ctl)) = (p.ui.upgrade(), p.ctl()) else { return };
            let state = ui.global::<AccountsState>();
            state.set_value_busy(false);
            match res {
                Ok(list) => {
                    p.toast("success", ctl.cat.t("networth.valueSaved"));
                    p.show_values(account.id, &list);
                    p.load();
                }
                Err(e) => state.set_value_error(s(ctl.error_shown(&e))),
            }
        });
    }

    /// The bin of line `i`: asks first.
    fn ask_delete_value(&self, i: usize) {
        let (Some(ctl), Some(account)) = (self.ctl(), self.st.borrow().open.clone()) else { return };
        let Some((date, cents)) = self.st.borrow().listed.get(i).cloned() else { return };
        let fmt = self.formats();
        let message = ctl.cat.tv(
            "native.networth.deleteValueMessage",
            &[("name", &account.name), ("date", &fmt.date(&date)), ("amount", &fmt.money(cents, &account.currency))],
        );
        self.ask_delete(Delete::Value(date), ctl.cat.t("native.networth.deleteValueTitle"), message);
    }
}
