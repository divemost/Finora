//! The bank balance dialog (`BankBalanceModal` of `BankBalance.tsx`): the balances recorded from the bank for an account with what
//! Kasboek expected at each (`balances.list`), a new one (`balances.set`) and deleting one (asked first; the renderer too uses
//! `valuations.delete` for it, the two are rows of the same table). Opened with `Page::open_balance(account id)`.
use super::{Delete, Page};
use crate::app::s;
use crate::format::Formats;
use crate::{BalanceLine, NetworthState};
use kb_i18n::Catalog;
use kb_ui::amount::parse_amount;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

pub(super) fn wire(state: &NetworthState<'_>) {
    state.on_balance_clicked(|id| super::with_page(|p| p.open_balance(i64::from(id))));
    state.on_balance_save(|| super::with_page(|p| p.save_balance()));
    state.on_balance_delete(|i| super::with_page(|p| p.ask_delete_balance(i as usize)));
}

/// `BalanceVerdict`: "Matches what Kasboek counted." (true), or what Kasboek expected, the difference, since when and which way it
/// goes (false); nothing when there was nothing to compare with.
pub(super) fn verdict(
    cat: &Catalog,
    fmt: &Formats,
    currency: &str,
    expected: Option<i64>,
    difference: Option<i64>,
    since: Option<&str>,
) -> Option<(String, bool)> {
    let (expected, difference) = (expected?, difference?);
    if difference == 0 {
        return Some((cat.t("balance.matches"), true));
    }
    let key = if since.is_some() { "balance.differsSince" } else { "balance.differs" };
    let sentence = cat.tv(
        key,
        &[
            ("expected", &fmt.money(expected, currency)),
            ("difference", &fmt.money(difference.abs(), currency)),
            ("date", &since.map_or_else(String::new, |d| fmt.date(d))),
        ],
    );
    let way = cat.t(if difference > 0 { "balance.moreAtBank" } else { "balance.lessAtBank" });
    Some((format!("{sentence} {way}"), false))
}

impl Page {
    /// The dialog of the account `id` (an account of the last summary): today's date, an empty amount, the balances recorded so far.
    pub(crate) fn open_balance(self: &Rc<Self>, id: i64) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let Some(account) = self.st.borrow().accounts.iter().find(|a| a.id == id).cloned() else { return };
        let state = ui.global::<NetworthState>();
        state.set_balance_title(s(ctl.cat.tv("balance.title", &[("name", &account.name)])));
        state.set_balance_amount_label(s(ctl.cat.tv("balance.amount", &[("currency", &account.currency)])));
        state.set_balance_date(s(super::iso(ctl.cfg.today)));
        state.set_balance_amount("".into());
        state.set_balance_error("".into());
        state.set_balance_busy(false);
        state.set_balance_result("".into());
        state.set_balances(ModelRc::default());
        self.st.borrow_mut().open = Some(account.clone());
        state.set_dialog("balance".into());
        self.load_balances(&account);
    }

    pub(super) fn load_balances(self: &Rc<Self>, account: &super::Account) {
        let id = account.id;
        self.op("balances.list", json!({ "accountId": id }), move |p, res| {
            if let Ok(list) = res {
                p.show_balances(id, &list);
            }
        });
    }

    /// The recorded balances, newest first.
    fn show_balances(&self, account: i64, list: &Value) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let Some(open) = self.st.borrow().open.clone().filter(|a| a.id == account) else { return };
        let (fmt, cur) = (self.formats(), open.currency.as_str());
        let items: Vec<&Value> = list.as_array().into_iter().flatten().collect();
        let lines: Vec<BalanceLine> = items
            .iter()
            .map(|b| {
                let date = b["date"].as_str().unwrap_or_default();
                let note = b["note"].as_str().unwrap_or_default();
                let (expected, difference) = (b["expectedCents"].as_i64(), b["differenceCents"].as_i64());
                let status = match difference {
                    None => (String::new(), true),
                    Some(0) => (ctl.cat.t("balance.ok"), true),
                    Some(d) => (ctl.cat.tv("balance.off", &[("difference", &fmt.money(d, cur))]), false),
                };
                BalanceLine {
                    date: s(fmt.date(date)),
                    amount: s(fmt.money(b["balanceCents"].as_i64().unwrap_or(0), cur)),
                    note: s(if note == "From the CSV" { ctl.cat.t("balance.fromCsv") } else { note.to_owned() }),
                    status: s(status.0),
                    status_ok: status.1,
                    verdict: s(match difference {
                        Some(d) if d != 0 => {
                            verdict(&ctl.cat, &fmt, cur, expected, difference, b["since"].as_str()).map(|v| v.0).unwrap_or_default()
                        }
                        _ => String::new(),
                    }),
                    label: s(ctl.cat.tv("native.networth.deleteLabel", &[("date", &fmt.date(date))])),
                }
            })
            .collect();
        self.st.borrow_mut().listed =
            items.iter().map(|b| (b["date"].as_str().unwrap_or_default().to_owned(), b["balanceCents"].as_i64().unwrap_or(0))).collect();
        ui.global::<NetworthState>().set_balances(ModelRc::new(VecModel::from(lines)));
    }

    fn save_balance(self: &Rc<Self>) {
        let (Some(ui), Some(ctl), Some(account)) = (self.ui.upgrade(), self.ctl(), self.st.borrow().open.clone()) else { return };
        let state = ui.global::<NetworthState>();
        let Some(cents) = parse_amount(&state.get_balance_amount(), &self.amounts()) else {
            state.set_balance_error(s(ctl.cat.t("budgets.invalid")));
            return;
        };
        state.set_balance_error("".into());
        state.set_balance_busy(true);
        let input = json!({ "accountId": account.id, "date": state.get_balance_date().as_str(), "balanceCents": cents });
        self.op("balances.set", input, move |p, res| {
            let (Some(ui), Some(ctl)) = (p.ui.upgrade(), p.ctl()) else { return };
            let state = ui.global::<NetworthState>();
            state.set_balance_busy(false);
            match res {
                Ok(result) => {
                    let found = verdict(
                        &ctl.cat,
                        &p.formats(),
                        &account.currency,
                        result["expectedCents"].as_i64(),
                        result["differenceCents"].as_i64(),
                        None,
                    );
                    state.set_balance_result(s(found.as_ref().map_or("", |v| v.0.as_str())));
                    state.set_balance_result_ok(found.is_some_and(|v| v.1));
                    state.set_balance_amount("".into());
                    state.set_balance_date(s(super::iso(ctl.cfg.today)));
                    p.load_balances(&account);
                    p.load();
                }
                Err(e) => state.set_balance_error(s(ctl.err_text(&e))),
            }
        });
    }

    /// The bin of line `i`: asks first.
    fn ask_delete_balance(&self, i: usize) {
        let (Some(ctl), Some(account)) = (self.ctl(), self.st.borrow().open.clone()) else { return };
        let Some((date, cents)) = self.st.borrow().listed.get(i).cloned() else { return };
        let fmt = self.formats();
        let message = ctl.cat.tv(
            "native.networth.deleteBalanceMessage",
            &[("name", &account.name), ("date", &fmt.date(&date)), ("amount", &fmt.money(cents, &account.currency))],
        );
        self.ask_delete(Delete::Balance(date), ctl.cat.t("native.networth.deleteBalanceTitle"), message);
    }
}
