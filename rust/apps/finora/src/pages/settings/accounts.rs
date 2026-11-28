//! Settings -> Accounts: the list of accounts, and the form to add or edit one (`accounts.*`). Archiving is one press. The bank
//! balance dialog (`balances.*`) belongs to the Net worth page.
use super::currencies::{all_currencies, code_index, parse_number};
use super::formats::number;
use crate::app::{s, with, Ctl};
use crate::format::Formats;
use crate::{AccountItem, AccountsState, App};
use kb_i18n::Catalog;
use kb_ui::amount::{parse_amount, AmountFormat};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

/// `ACCOUNT_KINDS` of src/shared/types.ts.
pub const ACCOUNT_KINDS: [&str; 7] = ["current", "savings", "investment", "cash", "credit_card", "loan", "other"];
const INVESTMENT: i32 = 2;

/// What the form holds, as typed.
#[derive(Clone, PartialEq, Debug, Default)]
pub struct Form {
    pub name: String,
    pub bank: String,
    pub iban: String,
    pub currency: String,
    pub kind: usize,
    pub balance: String,
    pub balance_date: String,
    pub fx_cost: String,
}

#[derive(Default)]
struct State {
    accounts: Vec<Value>,
    main_currency: String,
    /// The account being edited; `None` for a new one.
    editing: Option<i64>,
    original_currency: String,
    transactions: i64,
    initial: Form,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let st = ui.global::<AccountsState>();
    st.on_add(|| with(|c| c.open_account_form(None)));
    st.on_edit(|i| with(|c| c.open_account_form(Some(i as usize))));
    st.on_toggle_archive(|i| with(|c| c.toggle_archive(i as usize)));
    st.on_form_edited(|| with(|c| c.account_form_edited()));
    st.on_save(|| with(|c| c.save_account()));
    st.on_cancel(|| with(|c| c.close_account_form()));
}

/// The page is opened: the accounts and the settings are read.
pub fn show(ctl: &Ctl, _ui: &App) {
    let (service, weak) = (ctl.service.clone(), ctl.ui.clone());
    std::thread::spawn(move || {
        let call = |op: &str| kb_service::block_on(service.invoke(op, json!({})));
        let answers = (call("accounts.list"), call("settings.get"));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            with(|c| {
                if let (Ok(accounts), Ok(settings)) = answers {
                    c.show_accounts(&ui, &accounts, &settings);
                }
            })
        });
    });
}

/// The same, now (the screenshots have no event loop).
pub fn load_now(ctl: &Ctl, ui: &App) {
    let call = |op: &str| kb_service::block_on(ctl.service.invoke(op, json!({})));
    if let (Ok(accounts), Ok(settings)) = (call("accounts.list"), call("settings.get")) {
        ctl.show_accounts(ui, &accounts, &settings);
    }
}

pub fn on_data_changed(ctl: &Rc<Ctl>, ui: &App) {
    show(ctl, ui);
}

/// An account number as a whole value while numbers are hidden: `CC…1234` (`maskAccount` of src/shared/iban.ts).
pub fn mask_account(text: &str) -> String {
    let v = kb_rules::iban::fold(text).trim().to_string();
    let masked_already = {
        let rest =
            v.strip_prefix(|c: char| c.is_ascii_alphabetic()).and_then(|r| r.strip_prefix(|c: char| c.is_ascii_alphabetic())).unwrap_or(&v);
        rest.strip_prefix('…').is_some_and(|d| d.len() <= 4 && d.bytes().all(|b| b.is_ascii_digit()))
    };
    if masked_already {
        return v;
    }
    let masked = kb_rules::iban::mask_iban(&v);
    if masked != v {
        return masked;
    }
    let compact: Vec<char> = v.chars().filter(|c| !matches!(c, ' ' | '.' | '-' | '/')).collect();
    if compact.len() <= 4 {
        return "…".into();
    }
    let cc: String = if compact[..2].iter().all(|c| c.is_ascii_alphabetic()) && compact.len() >= 9 {
        compact[..2].iter().collect()
    } else {
        String::new()
    };
    format!("{cc}…{}", compact[compact.len() - 4..].iter().collect::<String>())
}

/// A valid IBAN in groups of four; any other number as it is (`shownAccount` while numbers are not hidden).
pub fn shown_account(text: &str) -> String {
    let compact: String = text.split_whitespace().collect();
    if kb_rules::iban::valid_iban(&compact.to_uppercase()) {
        compact.chars().collect::<Vec<_>>().chunks(4).map(|c| c.iter().collect::<String>()).collect::<Vec<_>>().join(" ")
    } else {
        text.to_string()
    }
}

/// The rows of the list.
pub fn rows(cat: &Catalog, f: &Formats, accounts: &[Value], main: &str) -> Vec<AccountItem> {
    accounts
        .iter()
        .map(|a| {
            let (name, currency) = (a["name"].as_str().unwrap_or(""), a["currency"].as_str().unwrap_or(""));
            let archived = a["archived"].as_bool().unwrap_or(false);
            let iban = a["iban"].as_str().filter(|i| !i.is_empty());
            let before: Vec<String> =
                [cat.t(&format!("accountKind.{}", a["kind"].as_str().unwrap_or("other"))), a["bank"].as_str().unwrap_or("").to_string()]
                    .into_iter()
                    .filter(|p| !p.is_empty())
                    .collect();
            let mut before = before.join(" · ");
            let mut after = String::new();
            if currency != main {
                after = format!("{}{currency}", if iban.is_some() || !before.is_empty() { " · " } else { "" });
            }
            if iban.is_some() {
                before.push_str(" · ");
            }
            let last = &a["lastBankBalance"];
            let money = |cents: i64| f.money(cents, currency);
            let off = last["differenceCents"].as_i64().filter(|d| *d != 0).map(|d| cat.tv("balance.off", &[("difference", &money(d))]));
            AccountItem {
                name: s(name),
                archived,
                before: s(before),
                iban_hidden: s(iban.map(mask_account).unwrap_or_default()),
                iban_shown: s(iban.map(shown_account).unwrap_or_default()),
                has_iban: iban.is_some(),
                after: s(after),
                balance: s(money(a["balanceCents"].as_i64().unwrap_or(0))),
                checked: s(match last["date"].as_str() {
                    Some(d) => cat.tv("balance.checkedOn", &[("date", &f.date(d))]),
                    None => cat.t("balance.notChecked"),
                }),
                off: s(off.unwrap_or_default()),
                archive_text: s(cat.t(if archived { "budgets.restore" } else { "budgets.archive" })),
                eye_label: s(cat.tv("settings.holdToShowNumberOf", &[("name", name)])),
                owner: s(name),
            }
        })
        .collect()
}

/// The form of an account to edit, or of a new one.
pub fn initial_form(f: &Formats, account: Option<&Value>, main: &str, today: &str) -> Form {
    match account {
        None => Form { currency: main.to_string(), balance_date: today.to_string(), ..Form::default() },
        Some(a) => {
            let fx_cost = a["fxCostPct"].as_f64().map(|p| {
                // `formatNumber(p, fmt, 2).replace(/[.,]?0+$/, '')`
                let text = number(f, p, 2);
                text.trim_end_matches('0').trim_end_matches(['.', ',']).to_string()
            });
            Form {
                name: a["name"].as_str().unwrap_or("").into(),
                bank: a["bank"].as_str().unwrap_or("").into(),
                iban: a["iban"].as_str().unwrap_or("").into(),
                currency: a["currency"].as_str().unwrap_or("EUR").into(),
                kind: ACCOUNT_KINDS.iter().position(|k| a["kind"].as_str() == Some(*k)).unwrap_or(0),
                balance: String::new(),
                balance_date: today.into(),
                fx_cost: fx_cost.unwrap_or_default(),
            }
        }
    }
}

/// The exchange cost typed: empty is "not known"; else a percentage from 0 to 20. `Err` when it is none.
pub fn fx_cost_pct(text: &str) -> Result<Option<f64>, ()> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    match parse_number(&t.replace('%', "")) {
        Some(p) if (0.0..=20.0).contains(&p) => Ok(Some(p)),
        _ => Err(()),
    }
}

fn amount_format(f: &Formats) -> AmountFormat {
    AmountFormat::from_strs(&f.decimal, &f.group)
}

/// What the form says about itself: the typed balance in cents, and whether it can be saved.
pub fn check(form: &Form, f: &Formats) -> (Option<i64>, bool, bool) {
    let cents = (!form.balance.trim().is_empty()).then(|| parse_amount(&form.balance, &amount_format(f))).flatten();
    let balance_bad = !form.balance.trim().is_empty() && cents.is_none();
    let fx_bad = fx_cost_pct(&form.fx_cost).is_err();
    let ok = !form.name.trim().is_empty() && !fx_bad && !balance_bad && !(cents.is_some() && form.balance_date.is_empty());
    (cents, balance_bad, ok)
}

/// The operation and its input for the form (`save` of AccountsSection.tsx). The balance is only sent for a new account.
pub fn save_call(form: &Form, f: &Formats, editing: Option<i64>) -> (&'static str, Value) {
    let (cents, _, _) = check(form, f);
    let pct = fx_cost_pct(&form.fx_cost).ok().flatten();
    let iban = if form.iban.is_empty() { Value::Null } else { json!(form.iban) };
    let kind = ACCOUNT_KINDS[form.kind.min(ACCOUNT_KINDS.len() - 1)];
    match editing {
        None => {
            let mut input =
                json!({ "name": form.name, "bank": form.bank, "iban": iban, "currency": form.currency, "kind": kind, "fxCostPct": pct });
            if let Some(cents) = cents {
                input["bankBalance"] = json!({ "date": form.balance_date, "cents": cents });
            }
            ("accounts.create", input)
        }
        Some(id) => (
            "accounts.update",
            json!({ "id": id, "name": form.name, "bank": form.bank, "iban": iban, "currency": form.currency, "kind": kind, "fxCostPct": pct }),
        ),
    }
}

fn read_form(st: &AccountsState) -> Form {
    Form {
        name: st.get_name().into(),
        bank: st.get_bank().into(),
        iban: st.get_iban().into(),
        currency: all_currencies().get(st.get_currency_index().max(0) as usize).cloned().unwrap_or_default(),
        kind: st.get_kind_index().max(0) as usize,
        balance: st.get_balance().into(),
        balance_date: st.get_balance_date().into(),
        fx_cost: st.get_fx_cost().into(),
    }
}

impl Ctl {
    pub fn show_accounts(&self, ui: &App, accounts: &Value, settings: &Value) {
        let list = accounts.as_array().cloned().unwrap_or_default();
        let main = settings["currency"].as_str().unwrap_or("EUR").to_string();
        let cat = self.cat.clone();
        let st = ui.global::<AccountsState>();
        st.set_hide_numbers(settings["hideAccountNumbers"].as_bool().unwrap_or(false));
        st.set_rows(ModelRc::new(VecModel::from(rows(&cat, &self.fmt.borrow(), &list, &main))));
        st.set_empty_text(s(cat.t("settings.noAccounts")));
        st.set_kinds(ModelRc::new(VecModel::from(ACCOUNT_KINDS.iter().map(|k| s(cat.t(&format!("accountKind.{k}")))).collect::<Vec<_>>())));
        STATE.with(|state| {
            let mut state = state.borrow_mut();
            state.accounts = list;
            state.main_currency = main;
        });
    }

    fn today_iso(&self) -> String {
        format!("{:04}-{:02}-{:02}", self.cfg.today.0, self.cfg.today.1, self.cfg.today.2)
    }

    pub(crate) fn open_account_form(&self, row: Option<usize>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let cat = self.cat.clone();
        let (account, main) = STATE.with(|st| {
            let st = st.borrow();
            (row.and_then(|i| st.accounts.get(i).cloned()), st.main_currency.clone())
        });
        let today = self.today_iso();
        let form = initial_form(&self.fmt.borrow(), account.as_ref(), &main, &today);
        STATE.with(|st| {
            let mut st = st.borrow_mut();
            st.editing = account.as_ref().and_then(|a| a["id"].as_i64());
            st.original_currency = form.currency.clone();
            st.transactions = account.as_ref().and_then(|a| a["transactionCount"].as_i64()).unwrap_or(0);
            st.initial = form.clone();
        });
        let st = ui.global::<AccountsState>();
        st.set_is_new(account.is_none());
        st.set_dialog_title(s(cat.t(if account.is_none() { "settings.addAccount" } else { "settings.editAccount" })));
        st.set_name(s(&form.name));
        st.set_bank(s(&form.bank));
        st.set_iban(s(&form.iban));
        st.set_kind_index(form.kind as i32);
        st.set_currency_index(code_index(&form.currency));
        st.set_fx_cost(s(&form.fx_cost));
        st.set_balance(s(""));
        st.set_balance_date(s(&form.balance_date));
        st.set_date_example(s(today));
        st.set_error(s(""));
        st.set_busy(false);
        st.set_dialog_open(true);
        self.account_form_edited();
    }

    fn close_account_form(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<AccountsState>().set_dialog_open(false);
        }
    }

    /// Recomputes what the form says about itself after a change.
    fn account_form_edited(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let cat = self.cat.clone();
        let st = ui.global::<AccountsState>();
        let form = read_form(&st);
        let (_, balance_bad, ok) = check(&form, &self.fmt.borrow());
        let (initial, editing, original, transactions) = STATE.with(|s| {
            let s = s.borrow();
            (s.initial.clone(), s.editing, s.original_currency.clone(), s.transactions)
        });
        st.set_can_save(ok);
        st.set_iban_masked(s(mask_account(&form.iban)));
        st.set_dirty(form != initial);
        st.set_error(s(""));
        st.set_fx_error(s(if fx_cost_pct(&form.fx_cost).is_err() { cat.t("settings.fxCostBad") } else { String::new() }));
        st.set_balance_error(s(if balance_bad { cat.t("budgets.invalid") } else { String::new() }));
        st.set_balance_title(s(cat.t(if form.kind as i32 == INVESTMENT { "balance.newInvestment" } else { "balance.newTitle" })));
        st.set_balance_label(s(cat.tv("balance.amount", &[("currency", &form.currency)])));
        st.set_kind_hint(s(if form.kind as i32 == INVESTMENT { cat.t("settings.accountKindInvestment") } else { String::new() }));
        st.set_currency_hint(s(if editing.is_some() && transactions > 0 && form.currency != original {
            cat.tv("settings.accountCurrencyChange", &[("from", &original), ("to", &form.currency)])
        } else {
            String::new()
        }));
    }

    fn save_account(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<AccountsState>();
        let editing = STATE.with(|s| s.borrow().editing);
        let (op, input) = save_call(&read_form(&st), &self.fmt.borrow(), editing);
        st.set_busy(true);
        self.run(op, input, move |c, ui, res| {
            let st = ui.global::<AccountsState>();
            st.set_busy(false);
            match res {
                Ok(_) => {
                    c.toast("info", c.cat.t(if editing.is_none() { "settings.accountAdded" } else { "settings.accountSaved" }));
                    st.set_dialog_open(false);
                    show(c, ui);
                }
                Err(e) => st.set_error(s(c.err_text(&e))),
            }
        });
    }

    fn toggle_archive(&self, row: usize) {
        let Some(account) = STATE.with(|st| st.borrow().accounts.get(row).cloned()) else { return };
        let input = json!({ "id": account["id"], "archived": !account["archived"].as_bool().unwrap_or(false) });
        self.run("accounts.update", input, |c, ui, res| match res {
            Ok(_) => show(c, ui),
            Err(e) => c.toast("error", c.err_text(&e)),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_service::{block_on, AppService, CoreService};

    fn call(svc: &CoreService, op: &str, input: Value) -> Result<Value, kb_service::AppError> {
        block_on(svc.invoke(op, input))
    }

    fn form(name: &str) -> Form {
        Form { name: name.into(), currency: "EUR".into(), balance_date: "2026-01-02".into(), ..Form::default() }
    }

    #[test]
    fn create_edit_and_archive_through_the_core() {
        let svc = CoreService::temporary(true).unwrap();
        let f = Formats::default();
        let mut new = form("Holiday fund");
        new.bank = "Test Bank".into();
        new.kind = 1;
        new.balance = "1.234,50".into();
        new.fx_cost = "1,5".into();
        let (op, input) = save_call(&new, &f, None);
        assert_eq!(op, "accounts.create");
        assert_eq!(input["bankBalance"], json!({ "date": "2026-01-02", "cents": 123_450 }));
        assert_eq!(input["fxCostPct"], 1.5);
        call(&svc, op, input).unwrap();
        let list = call(&svc, "accounts.list", json!({})).unwrap();
        let account = list.as_array().unwrap().iter().find(|a| a["name"] == "Holiday fund").unwrap().clone();
        assert_eq!(account["kind"], "savings");
        assert_eq!(account["lastBankBalance"]["balanceCents"], 123_450);

        let cat = Catalog::new("en");
        let items = rows(&cat, &f, list.as_array().unwrap(), "EUR");
        assert_eq!(items.len(), 3);

        let mut edit = initial_form(&f, Some(&account), "EUR", "2026-01-02");
        assert_eq!(edit.fx_cost, "1,5");
        edit.name = "Holiday money".into();
        edit.iban = "NL91 ABNA 0417 1643 00".into();
        let (op, input) = save_call(&edit, &f, account["id"].as_i64());
        assert_eq!((op, input.get("bankBalance")), ("accounts.update", None));
        call(&svc, op, input).unwrap();
        call(&svc, "accounts.update", json!({ "id": account["id"], "archived": true })).unwrap();
        let list = call(&svc, "accounts.list", json!({})).unwrap();
        let again = list.as_array().unwrap().iter().find(|a| a["name"] == "Holiday money").unwrap();
        assert_eq!(again["archived"], true);
        assert_eq!(again["iban"].as_str().unwrap().replace(' ', ""), "NL91ABNA0417164300");
        let items = rows(&cat, &f, list.as_array().unwrap(), "EUR");
        assert!(items.iter().any(|i| i.archived && i.archive_text == "Restore"));
    }

    #[test]
    fn the_core_refuses_what_the_form_cannot_see() {
        let svc = CoreService::temporary(true).unwrap();
        let (op, input) = save_call(&form("Twin"), &Formats::default(), None);
        let mut with_iban = input.clone();
        with_iban["iban"] = json!("BE68 5390 0754 7034");
        let err = call(&svc, op, with_iban).unwrap_err();
        assert_eq!(err.code, "accounts.duplicate_iban");
    }

    #[test]
    fn validation_as_the_renderer_does() {
        let f = Formats::default();
        assert!(!check(&form("  "), &f).2);
        let mut bad = form("A");
        bad.fx_cost = "21".into();
        assert!(!check(&bad, &f).2);
        bad.fx_cost = "1,5 %".into();
        assert!(check(&bad, &f).2);
        bad.fx_cost = "abc".into();
        assert_eq!(fx_cost_pct(&bad.fx_cost), Err(()));
        let mut amount = form("A");
        amount.balance = "12x".into();
        assert_eq!(check(&amount, &f), (None, true, false));
        amount.balance = "12,5".into();
        assert_eq!(check(&amount, &f), (Some(1250), false, true));
        amount.balance_date.clear();
        assert!(!check(&amount, &f).2);
    }

    #[test]
    fn numbers_are_masked_like_the_renderer() {
        assert_eq!(mask_account("BE68 5390 0754 7034"), "BE…7034");
        assert_eq!(mask_account("123-4567890-12"), "…9012");
        assert_eq!(mask_account("12"), "…");
        assert_eq!(mask_account("BE…7034"), "BE…7034");
        assert_eq!(shown_account("BE68539007547034"), "BE68 5390 0754 7034");
        assert_eq!(shown_account("123-4567890-12"), "123-4567890-12");
    }
}
