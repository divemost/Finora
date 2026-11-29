//! The dialogs of the page: the transaction (edit, create, split, transfer and its exchange cost), the name prompt (save a search,
//! rename), the delete question, the rule from a row and the transfers found between the person's own accounts.
use super::rows::Tx;
use super::{ordered, strings, with_page, Account, Page};
use crate::app::s;
use crate::pages::accounts::form::FormRequest;
use crate::{App, TransactionsState, TxPart, TxTransfer};
use kb_ui::amount::{format_amount, parse_amount};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::collections::HashSet;
use std::rc::Rc;

/// One part of the split being edited.
#[derive(Debug, Clone, Default)]
struct Draft {
    category: Option<i64>,
    amount: String,
}

struct Edit {
    /// `None`: a new transaction.
    tx: Option<Tx>,
    /// The ids behind the category list of the dialog (index 0 is "uncategorised") and their kinds.
    cats: Vec<Option<i64>>,
    kinds: Vec<String>,
    /// The ids behind the account list of the dialog: the active accounts, and the transaction's own when it is archived.
    accounts: Vec<i64>,
}

#[derive(Default)]
pub(crate) struct Dialogs {
    edit: Option<Edit>,
    split: Vec<Draft>,
    delete_one: Option<i64>,
    rule_field: &'static str,
    rule_cats: Vec<i64>,
    rule_token: u64,
    transfers: Vec<Value>,
    picked: HashSet<usize>,
}

impl Dialogs {
    /// The id of the transaction open in the edit dialog (`None` for a new one or no dialog).
    pub(crate) fn open_id(&self) -> Option<i64> {
        self.edit.as_ref().and_then(|e| e.tx.as_ref()).map(|t| t.id)
    }
}

pub fn wire(ui: &App) {
    let t = ui.global::<TransactionsState>();
    t.on_amount_ok(|text| {
        let mut ok = false;
        with_page(|p| ok = parse_amount(&text, &p.amount_format()).is_some_and(|c| c != 0));
        ok
    });
    t.on_cost_ok(|text| {
        let mut ok = false;
        with_page(|p| ok = parse_amount(&text, &p.amount_format()).is_some_and(|c| c >= 0));
        ok
    });
    t.on_refund_hint(|text, category| {
        let mut hint = String::new();
        with_page(|p| {
            let positive = parse_amount(&text, &p.amount_format()).is_some_and(|c| c > 0);
            let expense =
                p.st.borrow().dialogs.edit.as_ref().and_then(|e| e.kinds.get(category as usize).cloned()).is_some_and(|k| k == "expense");
            if positive && expense {
                hint = p.cat().map(|c| c.t("transactions.refundHint")).unwrap_or_default();
            }
        });
        s(hint)
    });
    t.on_edit_save(|account, date, amount, cp, desc, cat, notes| {
        with_page(|p| p.save_edit(account as usize, &date, &amount, &cp, &desc, cat as usize, &notes))
    });
    t.on_edit_close(|| with_page(|p| p.close_edit()));
    t.on_edit_delete(|| {
        with_page(|p| {
            let id = p.st.borrow().dialogs.edit.as_ref().and_then(|e| e.tx.as_ref().map(|t| t.id));
            p.st.borrow_mut().dialogs.delete_one = id;
            p.show_delete(1);
        })
    });
    t.on_split_start(|| {
        with_page(|p| {
            let fmt = p.amount_format();
            let tx = p.edit_tx();
            if let Some(tx) = tx {
                p.st.borrow_mut().dialogs.split =
                    vec![Draft { category: tx.category_id, amount: format_amount(tx.amount_cents, &fmt) }, Draft::default()];
                p.show_split(true);
            }
        })
    });
    t.on_split_add(|| {
        with_page(|p| {
            p.st.borrow_mut().dialogs.split.push(Draft::default());
            p.show_split(true);
        })
    });
    t.on_split_remove(|i| {
        with_page(|p| {
            {
                let mut st = p.st.borrow_mut();
                if (i as usize) < st.dialogs.split.len() {
                    st.dialogs.split.remove(i as usize);
                }
            }
            p.show_split(true);
        })
    });
    t.on_split_category(|i, c| {
        with_page(|p| {
            let id = p.st.borrow().dialogs.edit.as_ref().and_then(|e| e.cats.get(c as usize).copied()).flatten();
            if let Some(d) = p.st.borrow_mut().dialogs.split.get_mut(i as usize) {
                d.category = id;
            }
            p.show_split(false);
        })
    });
    t.on_split_amount(|i, text| {
        with_page(|p| {
            if let Some(d) = p.st.borrow_mut().dialogs.split.get_mut(i as usize) {
                d.amount = text.to_string();
            }
            p.show_split(false);
        })
    });
    t.on_split_save(|| with_page(|p| p.save_split(false)));
    t.on_split_clear(|| with_page(|p| p.save_split(true)));
    t.on_unpair(|| {
        with_page(|p| {
            if let Some(tx) = p.edit_tx() {
                p.op("transfers.unpair", json!({ "id": tx.id }), |p, res| match res {
                    Ok(_) => p.saved_edit(),
                    Err(e) => p.toast_error(&e),
                });
            }
        })
    });
    t.on_cost_edit(|| {
        with_page(|p| {
            if let Some(ui) = p.ui.upgrade() {
                ui.global::<TransactionsState>().set_cost_editing(true);
            }
        })
    });
    t.on_cost_save(|text| {
        with_page(|p| {
            let cents = parse_amount(&text, &p.amount_format());
            let (Some(cents), Some(tx)) = (cents.filter(|c| *c >= 0), p.edit_tx()) else { return };
            p.op("transfers.setCost", json!({ "id": tx.id, "costCents": cents }), |p, res| match res {
                Ok(_) => {
                    if let Some(cat) = p.cat() {
                        p.toast_ok(cat.t("transfers.costSaved"));
                    }
                    p.saved_edit();
                }
                Err(e) => p.toast_error(&e),
            });
        })
    });
    t.on_prompt_close(|| with_page(|p| p.set_prompt("")));
    t.on_prompt_submit(|text| with_page(|p| p.submit_prompt(&text)));
    t.on_delete_cancelled(|| with_page(|p| p.hide_delete()));
    t.on_delete_confirmed(|| with_page(|p| p.confirm_delete()));
    t.on_rule_changed(|pattern, i| with_page(|p| p.preview_rule(&pattern, i as usize)));
    t.on_rule_create(|pattern, i| with_page(|p| p.create_rule(&pattern, i as usize)));
    t.on_rule_close(|| {
        with_page(|p| {
            if let Some(ui) = p.ui.upgrade() {
                ui.global::<TransactionsState>().set_rule_open(false);
            }
        })
    });
    t.on_transfers_close(|| {
        with_page(|p| {
            if let Some(ui) = p.ui.upgrade() {
                ui.global::<TransactionsState>().set_transfers_open(false);
            }
        })
    });
    t.on_transfer_toggled(|i, on| {
        with_page(|p| {
            {
                let mut st = p.st.borrow_mut();
                if on {
                    st.dialogs.picked.insert(i as usize);
                } else {
                    st.dialogs.picked.remove(&(i as usize));
                }
            }
            p.show_transfers();
        })
    });
    t.on_transfers_pair(|| with_page(|p| p.pair_found()));
}

impl Page {
    fn edit_tx(&self) -> Option<Tx> {
        self.st.borrow().dialogs.edit.as_ref().and_then(|e| e.tx.clone())
    }

    /// The Add button: the dialog for a new transaction, or, with no active account to put it in, the account form first and
    /// then the dialog in the account that was made.
    pub(crate) fn add_clicked(self: &Rc<Self>) {
        if self.st.borrow().accounts.iter().any(|a| !a.archived) {
            return self.open_edit(None);
        }
        let Some(ctl) = self.ctl() else { return };
        let intro = Some(ctl.cat.t("accounts.firstHint"));
        let then: crate::pages::accounts::form::Then = Box::new(|c, _, account| {
            if let Some(id) = account["id"].as_i64() {
                super::open_with(c, super::Intent::NewIn(id));
            }
        });
        ctl.open_account_form(FormRequest { account: None, intro, then: Some(then) });
    }

    /// The dialog for a new transaction with `account_id` chosen.
    /// Nothing opens when that account is not one that takes transactions: the dialog never starts in another one.
    pub(crate) fn open_new_in(self: &Rc<Self>, account_id: i64) {
        if !self.st.borrow().accounts.iter().any(|a| a.id == account_id && !a.archived) {
            return;
        }
        self.open_edit(None);
        let (Some(ui), Some(i)) =
            (self.ui.upgrade(), self.st.borrow().dialogs.edit.as_ref().and_then(|e| e.accounts.iter().position(|a| *a == account_id)))
        else {
            return;
        };
        ui.global::<TransactionsState>().set_edit_account(i as i32);
    }

    /// The transaction dialog for a transaction, or for a new one.
    pub(crate) fn open_edit(self: &Rc<Self>, tx: Option<Tx>) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let fmt = self.amount_format();
        let formats = self.formats();
        let state = ui.global::<TransactionsState>();
        let (hide, accounts, today) = {
            let st = self.st.borrow();
            let own = tx.as_ref().map(|t| t.account_id);
            let accounts: Vec<Account> = st.accounts.iter().filter(|a| !a.archived || Some(a.id) == own).cloned().collect();
            (st.hide_numbers, accounts, ctl.cfg.today)
        };
        let mut cats = vec![None];
        let mut kinds = vec![String::new()];
        let mut names = vec![ctl.cat.t("transactions.uncategorized")];
        {
            let st = self.st.borrow();
            let current = tx.as_ref().and_then(|t| t.category_id);
            for c in ordered(&st.categories).filter(|c| !c.archived || Some(c.id) == current) {
                cats.push(Some(c.id));
                kinds.push(c.kind.clone());
                names.push(c.name.clone());
            }
        }
        let shown = |text: &str| if hide { kb_rules::mask::mask_numbers(text) } else { text.to_owned() };
        let mut info = Vec::new();
        if let Some(c) = tx.as_ref().and_then(|t| t.communication.as_deref()).filter(|c| !c.is_empty()) {
            info.push(format!("{}: {}", ctl.cat.t("transactions.communication"), shown(c)));
        }
        if let Some(i) = tx.as_ref().and_then(|t| t.counterparty_iban.as_deref()).filter(|i| !i.is_empty()) {
            info.push(format!("IBAN: {}", kb_rules::iban::shown_account(i, !hide)));
        }
        state.set_edit_new(tx.is_none());
        state.set_edit_title(s(ctl.cat.t(if tx.is_none() { "transactions.add" } else { "transactions.edit" })));
        state.set_edit_accounts(strings(accounts.iter().map(|a| a.name.clone())));
        state.set_edit_categories(strings(names));
        state.set_edit_account(tx.as_ref().and_then(|t| accounts.iter().position(|a| a.id == t.account_id)).unwrap_or(0) as i32);
        let account_ids: Vec<i64> = accounts.iter().map(|a| a.id).collect();
        state.set_edit_date(s(tx
            .as_ref()
            .map_or_else(|| format!("{:04}-{:02}-{:02}", today.0, today.1, today.2), |t| t.booking_date.clone())));
        state.set_edit_amount(s(tx.as_ref().map(|t| format_amount(t.amount_cents, &fmt)).unwrap_or_default()));
        state.set_edit_counterparty(s(tx.as_ref().and_then(|t| t.counterparty_name.clone()).unwrap_or_default()));
        state.set_edit_description(s(tx.as_ref().map(|t| t.description.clone()).unwrap_or_default()));
        state.set_edit_category(
            tx.as_ref().and_then(|t| cats.iter().position(|c| *c == t.category_id && t.category_id.is_some())).unwrap_or(0) as i32,
        );
        state.set_edit_notes(s(tx.as_ref().and_then(|t| t.notes.clone()).unwrap_or_default()));
        state.set_edit_info(s(info.join("\n")));
        state.set_edit_busy(false);
        state.set_split_open(false);
        state.set_split_exists(false);
        state.set_cost_visible(false);
        state.set_cost_editing(false);
        state.set_transfer_text(s(tx
            .as_ref()
            .and_then(|t| t.transfer_account.as_ref())
            .map(|a| ctl.cat.tv("transfers.pairedWith", &[("account", a)]))
            .unwrap_or_default()));
        let split_count = tx.as_ref().map_or(0, |t| t.split_count);
        let (id, paired) = (tx.as_ref().map(|t| t.id), tx.as_ref().is_some_and(|t| t.transfer_account.is_some()));
        let _ = formats;
        {
            let mut st = self.st.borrow_mut();
            st.dialogs.split.clear();
            st.dialogs.edit = Some(Edit { tx, cats, kinds, accounts: account_ids });
        }
        state.set_edit_open(true);
        if let (Some(id), true) = (id, split_count > 0) {
            self.op("transactions.splits", json!({ "id": id }), move |p, res| {
                if let Ok(list) = res {
                    p.st.borrow_mut().dialogs.split = list
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|l| Draft {
                            category: l["categoryId"].as_i64(),
                            amount: format_amount(l["amountCents"].as_i64().unwrap_or(0), &p.amount_format()),
                        })
                        .collect();
                    if let Some(ui) = p.ui.upgrade() {
                        ui.global::<TransactionsState>().set_split_exists(true);
                    }
                    p.show_split(true);
                }
            });
        }
        if let (Some(id), true) = (id, paired) {
            self.op("transfers.cost", json!({ "id": id }), |p, res| {
                let (Ok(v), Some(ui), Some(ctl)) = (res, p.ui.upgrade(), p.ctl()) else { return };
                let Some(currency) = v["currency"].as_str().filter(|_| v["cross"] == true) else { return };
                let cost = v["costCents"].as_i64().filter(|c| *c != 0);
                let (formats, fmt) = (p.formats(), p.amount_format());
                let state = ui.global::<TransactionsState>();
                state.set_cost_text(s(match cost {
                    Some(c) => ctl.cat.tv("transfers.costBooked", &[("amount", &formats.money(c, currency))]),
                    None => ctl.cat.t("transfers.noCostBooked"),
                }));
                state.set_cost_start(s(cost.map(|c| format_amount(c, &fmt)).unwrap_or_default()));
                state.set_cost_unit(s(currency));
                state.set_cost_visible(true);
            });
        }
    }

    pub(crate) fn close_edit(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<TransactionsState>().set_edit_open(false);
        }
        self.st.borrow_mut().dialogs.edit = None;
    }

    /// The dialog's change is saved: it closes and the list reads again.
    fn saved_edit(self: &Rc<Self>) {
        self.close_edit();
        self.reload();
    }

    #[allow(clippy::too_many_arguments)] // the seven values the dialog's callback gives
    fn save_edit(self: &Rc<Self>, account: usize, date: &str, amount: &str, cp: &str, desc: &str, cat: usize, notes: &str) {
        let Some(cents) = parse_amount(amount, &self.amount_format()).filter(|c| *c != 0) else { return };
        let (tx, category, account_id) = {
            let st = self.st.borrow();
            let edit = st.dialogs.edit.as_ref();
            (
                edit.and_then(|e| e.tx.clone()),
                edit.and_then(|e| e.cats.get(cat).copied()).flatten(),
                edit.and_then(|e| e.accounts.get(account).copied()),
            )
        };
        let common = |m: &mut serde_json::Map<String, Value>| {
            m.insert("bookingDate".into(), json!(date));
            m.insert("amountCents".into(), json!(cents));
            m.insert("description".into(), json!(desc));
            m.insert("counterpartyName".into(), if cp.is_empty() { Value::Null } else { json!(cp) });
            m.insert("categoryId".into(), json!(category));
            m.insert("notes".into(), if notes.is_empty() { Value::Null } else { json!(notes) });
        };
        let first = tx.is_none() && self.st.borrow().book_empty;
        let booked = date.to_owned();
        let mut input = serde_json::Map::new();
        let op = match &tx {
            None => {
                let Some(id) = account_id else { return };
                input.insert("accountId".into(), json!(id));
                "transactions.create"
            }
            Some(t) => {
                input.insert("id".into(), json!(t.id));
                "transactions.update"
            }
        };
        common(&mut input);
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<TransactionsState>().set_edit_busy(true);
        }
        self.op(op, Value::Object(input), move |p, res| match res {
            Ok(_) => {
                p.saved_edit();
                if let Some(ctl) = p.ctl().filter(|_| first) {
                    ctl.ready_toast(&booked);
                }
            }
            Err(e) => {
                if let Some(ui) = p.ui.upgrade() {
                    ui.global::<TransactionsState>().set_edit_busy(false);
                }
                p.toast_error(&e);
            }
        });
    }

    // ---- split ----

    /// The split editor shows the drafts (`rebuild`: the rows are made again, for a part added or removed).
    fn show_split(&self, rebuild: bool) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let (Some(tx), fmt, formats) = (self.edit_tx(), self.amount_format(), self.formats()) else { return };
        let state = ui.global::<TransactionsState>();
        let st = self.st.borrow();
        let cats = st.dialogs.edit.as_ref().map(|e| e.cats.clone()).unwrap_or_default();
        if rebuild {
            let rows: Vec<TxPart> = st
                .dialogs
                .split
                .iter()
                .map(|d| TxPart {
                    category: cats.iter().position(|c| *c == d.category && d.category.is_some()).unwrap_or(0) as i32,
                    amount: s(&d.amount),
                })
                .collect();
            state.set_split_parts(ModelRc::new(VecModel::from(rows)));
        }
        let (valid, left, known) = split_state(&st.dialogs.split, tx.amount_cents, &fmt);
        state.set_split_valid(valid);
        state.set_split_balanced(!known || left == 0);
        state.set_split_status(s(if !known {
            String::new()
        } else if left == 0 {
            ctl.cat.t("splits.matches")
        } else {
            ctl.cat.tv("splits.left", &[("amount", &formats.money(left, &tx.currency))])
        }));
        state.set_split_open(true);
    }

    fn save_split(self: &Rc<Self>, remove: bool) {
        let Some(tx) = self.edit_tx() else { return };
        let fmt = self.amount_format();
        let parts: Vec<Value> = if remove {
            Vec::new()
        } else {
            self.st
                .borrow()
                .dialogs
                .split
                .iter()
                .filter_map(|d| Some(json!({ "categoryId": d.category, "amountCents": parse_amount(&d.amount, &fmt)? })))
                .collect()
        };
        self.op("transactions.split", json!({ "id": tx.id, "parts": parts }), |p, res| match res {
            Ok(_) => p.saved_edit(),
            Err(e) => p.toast_error(&e),
        });
    }

    // ---- name prompt ----

    pub(crate) fn ask_name(&self, kind: &str) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let state = ui.global::<TransactionsState>();
        let count = self.st.borrow().selection.count() as i64;
        if kind == "rename" {
            if count == 0 {
                return;
            }
            state.set_prompt_title(s(ctl.cat.t("transactions.rename")));
            state.set_prompt_label(s(ctl.cat.tn("transactions.renamePrompt", Some(count), &[])));
            state.set_prompt_submit_text(s(ctl.cat.t("transactions.rename")));
        } else {
            state.set_prompt_title(s(ctl.cat.t("searches.save")));
            state.set_prompt_label(s(ctl.cat.t("searches.namePrompt")));
            state.set_prompt_submit_text(s(ctl.cat.t("searches.save")));
        }
        state.set_prompt_kind(s(kind));
    }

    fn set_prompt(&self, kind: &str) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<TransactionsState>().set_prompt_kind(s(kind));
        }
    }

    fn submit_prompt(self: &Rc<Self>, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let kind = ui.global::<TransactionsState>().get_prompt_kind();
        if kind == "search" {
            let filter = Value::Object(self.st.borrow().filter.active());
            self.set_prompt("");
            self.op("searches.save", json!({ "name": text, "filter": filter }), |p, res| p.saved_back(res));
        } else if kind == "rename" {
            let name = text.to_owned();
            let Some(txs) = self.selected({
                let name = name.clone();
                move |p| p.submit_prompt(&name)
            }) else {
                return;
            };
            self.set_prompt("");
            let ids: Vec<i64> = txs.iter().map(|t| t.id).collect();
            self.op("transactions.rename", json!({ "ids": ids, "counterpartyName": name }), |p, res| match res {
                Ok(_) => p.clear_selection_and_reload(),
                Err(e) => p.toast_error(&e),
            });
        }
    }

    // ---- delete ----

    pub(crate) fn ask_delete(&self) {
        let count = self.st.borrow().selection.count();
        self.st.borrow_mut().dialogs.delete_one = None;
        self.show_delete(count);
    }

    fn show_delete(&self, count: usize) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        if count == 0 {
            return;
        }
        let state = ui.global::<TransactionsState>();
        state.set_delete_message(s(ctl.cat.tn("transactions.deleteConfirm", Some(count as i64), &[])));
        state.set_delete_open(true);
    }

    fn hide_delete(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<TransactionsState>().set_delete_open(false);
        }
    }

    fn confirm_delete(self: &Rc<Self>) {
        let one = self.st.borrow().dialogs.delete_one;
        let ids: Vec<i64> = match one {
            Some(id) => vec![id],
            None => {
                let Some(txs) = self.selected(|p| p.confirm_delete()) else { return };
                txs.iter().map(|t| t.id).collect()
            }
        };
        self.hide_delete();
        self.op("transactions.delete", json!({ "ids": ids }), |p, res| match res {
            Ok(_) => {
                p.close_edit();
                p.clear_selection_and_reload();
            }
            Err(e) => p.toast_error(&e),
        });
    }

    // ---- rule from a row ----

    pub(crate) fn open_rule(self: &Rc<Self>, tx: &Tx) {
        let (Some(ui), Some(_)) = (self.ui.upgrade(), self.ctl()) else { return };
        let (field, pattern) = match tx.counterparty_name.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            Some(name) => ("counterparty", name.to_owned()),
            None => ("description", tx.description.trim().to_owned()),
        };
        let ids: Vec<i64> = ordered(&self.st.borrow().categories).filter(|c| !c.archived).map(|c| c.id).collect();
        let names: Vec<String> = ordered(&self.st.borrow().categories).filter(|c| !c.archived).map(|c| c.name.clone()).collect();
        let index = tx.category_id.and_then(|id| ids.iter().position(|c| *c == id)).unwrap_or(0);
        {
            let mut st = self.st.borrow_mut();
            st.dialogs.rule_field = field;
            st.dialogs.rule_cats = ids;
        }
        let state = ui.global::<TransactionsState>();
        state.set_rule_pattern(s(&pattern));
        state.set_rule_categories(strings(names));
        state.set_rule_category(index as i32);
        state.set_rule_preview(s(""));
        state.set_rule_busy(false);
        state.set_rule_open(true);
        self.preview_rule(&pattern, index);
    }

    fn preview_rule(self: &Rc<Self>, pattern: &str, index: usize) {
        let (field, category, token) = {
            let mut st = self.st.borrow_mut();
            st.dialogs.rule_token += 1;
            (st.dialogs.rule_field, st.dialogs.rule_cats.get(index).copied(), st.dialogs.rule_token)
        };
        let pattern = pattern.trim().to_owned();
        if pattern.is_empty() {
            if let Some(ui) = self.ui.upgrade() {
                ui.global::<TransactionsState>().set_rule_preview(s(""));
            }
            return;
        }
        self.op("rules.preview", json!({ "field": field, "pattern": pattern, "categoryId": category }), move |p, res| {
            let (Ok(v), Some(ui), Some(cat)) = (res, p.ui.upgrade(), p.cat()) else { return };
            if p.st.borrow().dialogs.rule_token != token {
                return;
            }
            let n = |k: &str| v[k].as_i64().unwrap_or(0).to_string();
            let text = cat.tv(
                "native.tx.rulePreview",
                &[("matches", &n("matches")), ("uncategorised", &n("uncategorised")), ("other", &n("otherCategory"))],
            );
            ui.global::<TransactionsState>().set_rule_preview(s(text));
        });
    }

    fn create_rule(self: &Rc<Self>, pattern: &str, index: usize) {
        let (field, category) = {
            let st = self.st.borrow();
            (st.dialogs.rule_field, st.dialogs.rule_cats.get(index).copied())
        };
        let Some(category) = category else { return };
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<TransactionsState>().set_rule_busy(true);
        }
        let input = json!({ "field": field, "pattern": pattern, "categoryId": category, "applyToExisting": true });
        self.op("rules.create", input, |p, res| {
            if let Some(ui) = p.ui.upgrade() {
                let state = ui.global::<TransactionsState>();
                state.set_rule_busy(false);
                if res.is_ok() {
                    state.set_rule_open(false);
                }
            }
            match res {
                Ok(v) => {
                    if let Some(cat) = p.cat() {
                        p.toast_ok(cat.tn("transactions.ruleCreated", Some(v["applied"].as_i64().unwrap_or(0)), &[]));
                    }
                    p.reload();
                }
                Err(e) => p.toast_error(&e),
            }
        });
    }

    // ---- transfers found ----

    pub(crate) fn open_transfers(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let state = ui.global::<TransactionsState>();
        state.set_transfers_state("loading".into());
        state.set_transfers_open(true);
        self.op("transfers.find", json!({}), |p, res| match res {
            Ok(v) => {
                let list = v.as_array().cloned().unwrap_or_default();
                {
                    let mut st = p.st.borrow_mut();
                    st.dialogs.picked = list.iter().enumerate().filter(|(_, x)| x["confidence"] == "iban").map(|(i, _)| i).collect();
                    st.dialogs.transfers = list;
                }
                p.show_transfers();
            }
            Err(e) => p.toast_error(&e),
        });
    }

    fn show_transfers(&self) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let formats = self.formats();
        let st = self.st.borrow();
        let state = ui.global::<TransactionsState>();
        let rows: Vec<TxTransfer> = st
            .dialogs
            .transfers
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let (currency, in_currency) = (p["currency"].as_str().unwrap_or(""), p["inCurrency"].as_str().unwrap_or(""));
                let cross = currency != in_currency;
                let mut kind = ctl.cat.t(if p["confidence"] == "iban" {
                    "transfers.sure"
                } else if cross {
                    "transfers.maybeFx"
                } else {
                    "transfers.maybe"
                });
                if cross {
                    match p["costCents"].as_i64().filter(|c| *c != 0) {
                        Some(c) => {
                            kind.push_str(&format!(" · {}", ctl.cat.tv("transfers.cost", &[("amount", &formats.money(c, currency))])))
                        }
                        None => kind.push_str(&format!(" · {}", ctl.cat.t("transfers.noCost"))),
                    }
                }
                let route = format!("{} → {}", p["fromAccount"].as_str().unwrap_or(""), p["toAccount"].as_str().unwrap_or(""));
                let amount = formats.money(p["amountCents"].as_i64().unwrap_or(0), currency);
                let date = formats.date(p["date"].as_str().unwrap_or(""));
                TxTransfer {
                    checked: st.dialogs.picked.contains(&i),
                    label: s(format!("{date}, {route}, {amount}")),
                    date: s(date),
                    route: s(route),
                    kind: s(kind),
                    converted: s(if cross {
                        format!("→ {}", formats.money(p["inAmountCents"].as_i64().unwrap_or(0), in_currency))
                    } else {
                        String::new()
                    }),
                    amount: s(amount),
                }
            })
            .collect();
        let none = rows.is_empty();
        state.set_transfers(ModelRc::new(VecModel::from(rows)));
        state.set_transfers_state(if none { "none" } else { "list" }.into());
        let n = st.dialogs.picked.len() as i64;
        state.set_transfers_pair_text(s(ctl.cat.tv("transfers.pair", &[("count", &n.to_string())])));
        state.set_transfers_pair_enabled(n > 0);
    }

    fn pair_found(self: &Rc<Self>) {
        let pairs: Vec<Value> = {
            let st = self.st.borrow();
            st.dialogs
                .transfers
                .iter()
                .enumerate()
                .filter(|(i, _)| st.dialogs.picked.contains(i))
                .map(|(_, p)| {
                    let mut pair = json!({ "outId": p["outId"], "inId": p["inId"] });
                    if let Some(c) = p["costCents"].as_i64() {
                        pair["costCents"] = json!(c);
                    }
                    pair
                })
                .collect()
        };
        if pairs.is_empty() {
            return;
        }
        self.op("transfers.pair", json!({ "pairs": pairs }), |p, res| match res {
            Ok(v) => {
                if let Some(cat) = p.cat() {
                    p.toast_ok(cat.tn("transfers.paired", Some(v["paired"].as_i64().unwrap_or(0)), &[]));
                }
                if let Some(ui) = p.ui.upgrade() {
                    ui.global::<TransactionsState>().set_transfers_open(false);
                }
                p.reload();
            }
            Err(e) => p.toast_error(&e),
        });
    }
}

/// (the parts can be saved, what is left to divide, every part has an amount) of a split draft of a transaction of `total` cents.
fn split_state(parts: &[Draft], total: i64, fmt: &kb_ui::amount::AmountFormat) -> (bool, i64, bool) {
    let cents: Vec<Option<i64>> = parts.iter().map(|d| parse_amount(&d.amount, fmt)).collect();
    let sum: i64 = cents.iter().map(|c| c.unwrap_or(0)).sum();
    let left = total - sum;
    let known = cents.iter().all(Option::is_some);
    (parts.len() >= 2 && cents.iter().all(|c| c.is_some_and(|c| c != 0)) && left == 0, left, known)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_ui::amount::AmountFormat;

    fn d(amount: &str) -> Draft {
        Draft { category: None, amount: amount.into() }
    }

    #[test]
    fn a_split_adds_up_to_the_transaction() {
        let fmt = AmountFormat::DE;
        assert_eq!(split_state(&[d("-30,00"), d("-12,50")], -4250, &fmt), (true, 0, true));
        assert_eq!(split_state(&[d("-30,00"), d("-10,00")], -4250, &fmt), (false, -250, true));
        assert_eq!(split_state(&[d("-42,50")], -4250, &fmt), (false, 0, true), "one part is no split");
        assert!(!split_state(&[d("-42,50"), d("")], -4250, &fmt).2);
    }
}
