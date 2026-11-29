//! Accounts (`Accounts.tsx`): what there is and what is owed, the accounts by group with their actions (check the bank's balance,
//! record the value of an investment, edit, show the transactions), the archived accounts under a toggle, the history as a line,
//! and the two dialogs behind the buttons of an account: the recorded values of an investment (`valuations.*`) and the balances the
//! bank showed (`balances.*`, the `BankBalanceModal` of `BankBalance.tsx`; its code is in `accounts/balance.rs`, its dialog in
//! `ui/pages/accounts/balance.slint`). The form to add or edit an account is shared with other pages (`form`).
//!
//! Intentional differences from `NetWorth.tsx` and `BankBalance.tsx`:
//! - Deleting a recorded value or balance asks first; the renderer deletes at once. There is no Undo: the core has no operation that
//!   brings one back.
//! - The line chart is the design system's `TrendLine`: the same geometry, with the numbers also as a text for a screen reader (the
//!   renderer's SVG has a `title` only). A net worth above 21.4 million is drawn wrong (the chart takes 32-bit cents).
//! - The note of a value has no input limit; the operation's refusal (more than 200 characters) is shown in the dialog.
//! - Account and group lines are read by a screen reader as separate texts (name, kind, gain, value) and a button named after the
//!   account; the renderer's row is a group of divs.
//! - Numbers in the compact axis labels and the gain percentage are grouped with the person's separator (thousands or Indian) like
//!   `formatNumber`; month names are English until the CLDR names are ported (`format::month_short`).
//! - The balance dialog reads and writes `AccountsState` only, so that the import check can open it the same way later.
mod balance;
pub mod form;
#[cfg(test)]
mod tests;
mod value;

use super::year::run;
use crate::app::{s, with, Ctl};
use crate::format::{month_label, month_short, Formats};
use crate::view::{error_text, Res};
use crate::{AccountGroup, AccountLine, AccountsState, App, SegmentOption, ShellState, TrendPoint};
use form::{mask_account, shown_account, FormRequest};
use kb_ui::amount::AmountFormat;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};
use std::cell::RefCell;
use std::rc::Rc;

/// The periods of the history in months (0 = all), in the order of the buttons.
const RANGES: [u32; 4] = [12, 24, 60, 0];
const DEFAULT_RANGE: u32 = 24;

/// The groups the accounts are shown in, in the order of the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Group {
    Everyday,
    Savings,
    Investments,
    Debts,
}

impl Group {
    const ALL: [Group; 4] = [Group::Everyday, Group::Savings, Group::Investments, Group::Debts];

    /// The key of its title (`networth.group.*`).
    fn key(self) -> &'static str {
        match self {
            Group::Everyday => "everyday",
            Group::Savings => "savings",
            Group::Investments => "investments",
            Group::Debts => "debts",
        }
    }
}

/// The group of an account kind: the one place that says it.
pub(crate) fn group_of(kind: &str) -> Group {
    match kind {
        "savings" => Group::Savings,
        "investment" => Group::Investments,
        "credit_card" | "loan" => Group::Debts,
        _ => Group::Everyday,
    }
}

/// An account of the last answers: `accounts.list` and `networth.summary` joined by id.
#[derive(Debug, Clone)]
pub(crate) struct AccountView {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub bank: String,
    pub iban: Option<String>,
    pub currency: String,
    pub archived: bool,
    pub value_cents: i64,
    /// The value in the main currency; none without an exchange rate.
    pub value_main_cents: Option<i64>,
    pub gain_cents: Option<i64>,
    pub invested_cents: Option<i64>,
    pub last_valuation: Option<(String, i64)>,
    /// The date of the last balance the bank showed, and how far it was from what Finora counted.
    pub last_bank: Option<(String, Option<i64>)>,
}

/// An archived account stays in its group while it still holds money; an empty one goes to the archived list.
pub(crate) fn stays_in_group(a: &AccountView) -> bool {
    !a.archived || a.value_cents != 0
}

/// Joins `accounts.list` (every account, with its bank, number and checks) and the accounts of `networth.summary` (their value) by id.
/// An account the summary does not have is worth nothing.
pub(crate) fn merge(list: &Value, summary: &Value) -> Vec<AccountView> {
    let values: Vec<&Value> = summary["accounts"].as_array().into_iter().flatten().collect();
    list.as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            let id = a["id"].as_i64().unwrap_or(0);
            let v = values.iter().find(|v| v["id"].as_i64() == Some(id)).copied().unwrap_or(&Value::Null);
            let last = &a["lastBankBalance"];
            AccountView {
                id,
                name: a["name"].as_str().unwrap_or_default().into(),
                kind: a["kind"].as_str().unwrap_or("other").into(),
                bank: a["bank"].as_str().unwrap_or_default().into(),
                iban: a["iban"].as_str().filter(|i| !i.is_empty()).map(String::from),
                currency: a["currency"].as_str().unwrap_or("EUR").into(),
                archived: a["archived"] == true,
                value_cents: cents(v, "valueCents"),
                value_main_cents: v["valueMainCents"].as_i64(),
                gain_cents: v["gainCents"].as_i64(),
                invested_cents: v["investedCents"].as_i64(),
                last_valuation: v["lastValuation"]["date"].as_str().map(|d| (d.to_string(), cents(&v["lastValuation"], "valueCents"))),
                last_bank: last["date"].as_str().map(|d| (d.to_string(), last["differenceCents"].as_i64())),
            }
        })
        .collect()
}

/// An account of the last answer, for the dialogs.
#[derive(Debug, Clone)]
pub(crate) struct Account {
    pub id: i64,
    pub name: String,
    pub currency: String,
    pub value_cents: i64,
}

/// A recorded value or balance the person asked to delete (its day).
#[derive(Debug, Clone)]
pub(crate) enum Delete {
    Value(String),
    Balance(String),
}

#[derive(Default)]
pub(crate) struct St {
    pub main: String,
    /// The period of the history in months (0 = all).
    pub range: u32,
    pub accounts: Vec<Account>,
    /// The accounts as `accounts.list` gave them (what the form edits).
    pub raw: Vec<Value>,
    pub hide_numbers: bool,
    /// The account of the open dialog.
    pub open: Option<Account>,
    /// The day and the cents of each line of the open dialog's list (what a delete names).
    pub listed: Vec<(String, i64)>,
    pub delete: Option<Delete>,
}

pub(crate) struct Page {
    pub ui: Weak<App>,
    pub ctl: std::rc::Weak<Ctl>,
    pub st: RefCell<St>,
}

thread_local! {
    static PAGE: RefCell<Option<Rc<Page>>> = const { RefCell::new(None) };
}

pub(crate) fn with_page(f: impl FnOnce(&Rc<Page>)) {
    if let Some(p) = PAGE.with(|p| p.borrow().clone()) {
        f(&p);
    }
}

fn with_page_value<T>(f: impl FnOnce(&Rc<Page>) -> T) -> Option<T> {
    PAGE.with(|p| p.borrow().clone()).map(|p| f(&p))
}

pub fn wire(ctl: &Rc<Ctl>, ui: &App) {
    let st = St { main: "EUR".into(), range: DEFAULT_RANGE, ..St::default() };
    PAGE.with(|p| *p.borrow_mut() = Some(Rc::new(Page { ui: ui.as_weak(), ctl: Rc::downgrade(ctl), st: RefCell::new(st) })));
    let state = ui.global::<AccountsState>();
    form::wire(ctl, ui);
    state.on_add(|| with(|c| c.open_account_form(FormRequest::default())));
    state.on_edit(|id| {
        let account = with_page_value(|p| p.st.borrow().raw.iter().find(|a| a["id"].as_i64() == Some(i64::from(id))).cloned());
        if let Some(account) = account.flatten() {
            with(|c| c.open_account_form(FormRequest { account: Some(account), ..FormRequest::default() }));
        }
    });
    state.on_restore(|id| with_page(|p| p.restore(i64::from(id))));
    state.on_show_transactions(|id| {
        with(|c| crate::pages::transactions::open_with(c, crate::pages::transactions::Intent::Account(i64::from(id))))
    });
    state.on_range_picked(|i| {
        with_page(|p| {
            if let Some(range) = RANGES.get(i as usize) {
                p.st.borrow_mut().range = *range;
                p.load();
            }
        })
    });
    state.on_dialog_close(|| with_page(|p| p.close_dialog()));
    state.on_delete_confirmed(|| with_page(|p| p.confirm_delete()));
    state.on_delete_cancelled(|| with_page(|p| p.cancel_delete()));
    value::wire(&state);
    balance::wire(&state);
}

/// The page is opened: the default period, then the settings and the summary.
pub fn show(ctl: &Ctl, ui: &App) {
    let state = ui.global::<AccountsState>();
    state.set_loaded(false);
    state.set_error("".into());
    state.set_dialog("".into());
    state.set_delete_open(false);
    state.set_example_date(s(iso(ctl.cfg.today)));
    {
        let f = ctl.fmt.borrow();
        let rules = ui.global::<crate::Rules>();
        rules.set_amount_decimal(s(&f.decimal));
        rules.set_amount_group(s(&f.group));
        rules.set_date_pattern(s(&f.date));
    }
    with_page(|p| {
        p.st.borrow_mut().range = DEFAULT_RANGE;
        p.st.borrow_mut().open = None;
        p.load();
    });
}

/// The data of the book changed: the summary, and the list of an open dialog, are read again.
pub fn on_data_changed(_ctl: &Rc<Ctl>, ui: &App) {
    if ui.global::<ShellState>().get_page() == "accounts" {
        with_page(|p| {
            p.load();
            p.refresh_dialog();
        });
    }
}

/// Today as `YYYY-MM-DD`.
pub(crate) fn iso(today: (i32, u32, u32)) -> String {
    format!("{:04}-{:02}-{:02}", today.0, today.1, today.2)
}

/// `monthsBetween`: the months from `a` to `b` (both `YYYY-MM`).
fn months_between(a: &str, b: &str) -> i32 {
    let (ay, am) = year_month(a);
    let (by, bm) = year_month(b);
    (by - ay) * 12 + bm - am
}

fn year_month(m: &str) -> (i32, i32) {
    (m.get(..4).and_then(|y| y.parse().ok()).unwrap_or(0), m.get(5..).and_then(|y| y.parse().ok()).unwrap_or(0))
}

/// The period to show when there are `available` months of history: one that reaches back no further than the next shorter one is
/// shown as that shorter one (the effect on `range` in NetWorth.tsx).
fn settle(range: u32, available: Option<i32>) -> u32 {
    let (Some(available), Some(i)) = (available, RANGES.iter().position(|r| *r == range)) else { return range };
    if range == 0 || i == 0 || available > RANGES[i - 1] as i32 {
        return range;
    }
    let mut k = i - 1;
    while k > 0 && available <= RANGES[k - 1] as i32 {
        k -= 1;
    }
    RANGES[k]
}

impl Page {
    pub(crate) fn ctl(&self) -> Option<Rc<Ctl>> {
        self.ctl.upgrade()
    }

    pub(crate) fn op(&self, op: &'static str, input: Value, then: impl FnOnce(&Rc<Page>, Res) + Send + 'static) {
        if let Some(ctl) = self.ctl() {
            run(&ctl, op, input, move |res| with_page(|p| then(p, res)));
        }
    }

    pub(crate) fn formats(&self) -> Formats {
        self.ctl().map(|c| c.fmt.borrow().clone()).unwrap_or_default()
    }

    pub(crate) fn amounts(&self) -> AmountFormat {
        let f = self.formats();
        AmountFormat::from_strs(&f.decimal, &f.group)
    }

    pub(crate) fn toast(&self, tone: &str, message: String) {
        if let Some(ctl) = self.ctl() {
            ctl.toast(tone, message);
        }
    }

    /// The settings (the main currency, whether numbers are hidden), the accounts, then the summary of the period.
    fn load(self: &Rc<Self>) {
        let range = self.st.borrow().range;
        self.op("settings.get", json!({}), move |p, res| {
            // Settings that cannot be read leave the numbers hidden.
            let mut st = p.st.borrow_mut();
            match res {
                Ok(v) => {
                    st.main = v["currency"].as_str().unwrap_or("EUR").into();
                    st.hide_numbers = v["hideAccountNumbers"].as_bool().unwrap_or(true);
                }
                Err(_) => st.hide_numbers = true,
            }
            drop(st);
            p.op("accounts.list", json!({}), move |p, list| {
                // A list that could not be read leaves the one on screen as it is, and says so.
                match list {
                    Ok(l) => p.st.borrow_mut().raw = l.as_array().cloned().unwrap_or_default(),
                    Err(e) => {
                        if let Some(ctl) = p.ctl() {
                            ctl.toast("error", ctl.err_text(&e));
                        }
                    }
                }
                p.op("networth.summary", json!({ "months": range }), move |p, res| p.arrived(range, res));
            });
        });
    }

    /// The summary for `range` is here (dropped when another period has been picked since).
    fn arrived(self: &Rc<Self>, range: u32, res: Res) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        if range != self.st.borrow().range {
            return;
        }
        let state = ui.global::<AccountsState>();
        match res {
            Ok(v) => {
                state.set_error("".into());
                let available = v["firstMonth"].as_str().map(|first| months_between(first, &iso(ctl.cfg.today)[..7]) + 1);
                let settled = settle(range, available);
                if settled != range {
                    // The period picked has no more history than a shorter one: that one is shown as chosen.
                    self.st.borrow_mut().range = settled;
                    self.load();
                    return;
                }
                let (main, hide, raw) = {
                    let st = self.st.borrow();
                    (st.main.clone(), st.hide_numbers, Value::Array(st.raw.clone()))
                };
                let views = merge(&raw, &v);
                self.st.borrow_mut().accounts = views
                    .iter()
                    .map(|a| Account { id: a.id, name: a.name.clone(), currency: a.currency.clone(), value_cents: a.value_cents })
                    .collect();
                state.set_hide_numbers(hide);
                show_summary(&state, &ctl, &main, range, available, &v, &views);
            }
            Err(e) => state.set_error(s(error_text(&ctl.cat, "networth.summary", &e))),
        }
        state.set_loaded(true);
    }

    /// An archived account is brought back.
    fn restore(self: &Rc<Self>, id: i64) {
        self.op("accounts.update", json!({ "id": id, "archived": false }), move |p, res| match res {
            Ok(_) => {
                // The Restore button is gone with the account's row in the archived list: the focus goes to its row in a group.
                if let Some(ui) = p.ui.upgrade() {
                    ui.global::<AccountsState>().set_focus_request(s(format!("edit:{id}")));
                }
                p.load()
            }
            Err(e) => {
                if let Some(ctl) = p.ctl() {
                    ctl.toast("error", ctl.err_text(&e));
                }
            }
        });
    }

    /// Escape or Close: the dialog goes.
    pub(crate) fn close_dialog(&self) {
        {
            let mut st = self.st.borrow_mut();
            (st.open, st.delete) = (None, None);
        }
        if let Some(ui) = self.ui.upgrade() {
            let state = ui.global::<AccountsState>();
            state.set_dialog("".into());
            state.set_delete_open(false);
        }
    }

    /// "Delete" was confirmed: the value or the balance goes (both are rows of the same table, `valuations.delete`).
    fn confirm_delete(self: &Rc<Self>) {
        let open = self.st.borrow().open.clone();
        let what = self.st.borrow_mut().delete.take();
        let (Some(ui), Some(account), Some(what)) = (self.ui.upgrade(), open, what) else { return };
        ui.global::<AccountsState>().set_delete_open(false);
        let (Delete::Value(date) | Delete::Balance(date)) = what.clone();
        self.op("valuations.delete", json!({ "accountId": account.id, "date": date }), move |p, res| match res {
            Ok(_) => {
                match what {
                    Delete::Value(_) => p.load_values(&account),
                    Delete::Balance(_) => p.load_balances(&account),
                }
                p.load();
            }
            Err(e) => {
                if let Some(ctl) = p.ctl() {
                    ctl.toast("error", ctl.err_text(&e));
                }
            }
        });
    }

    /// The question is answered "no": the dialog under it is as it was.
    fn cancel_delete(&self) {
        self.st.borrow_mut().delete = None;
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<AccountsState>().set_delete_open(false);
        }
    }

    /// The question before a delete: `what` is the line, `message` what the question says.
    pub(crate) fn ask_delete(&self, what: Delete, title: String, message: String) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.st.borrow_mut().delete = Some(what);
        let state = ui.global::<AccountsState>();
        state.set_delete_title(s(title));
        state.set_delete_message(s(message));
        state.set_delete_open(true);
    }

    /// The list of the open dialog is read again.
    fn refresh_dialog(self: &Rc<Self>) {
        let (open, name) = (self.st.borrow().open.clone(), self.ui.upgrade().map(|u| u.global::<AccountsState>().get_dialog()));
        match (open, name.as_deref()) {
            (Some(account), Some("value")) => self.load_values(&account),
            (Some(account), Some("balance")) => self.load_balances(&account),
            _ => {}
        }
    }
}

fn cents(v: &Value, key: &str) -> i64 {
    v[key].as_i64().unwrap_or(0)
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// `groupDigits` of the person's format: "1.234.567" (thousands), "12.34.567" (Indian).
fn group_digits(digits: &str, fmt: &Formats) -> String {
    let sep = if fmt.group == " " { "\u{202F}" } else { fmt.group.as_str() };
    if sep.is_empty() || digits.len() <= 3 {
        return digits.to_string();
    }
    let size = if fmt.grouping == "indian" { 2 } else { 3 };
    let (mut rest, last) = digits.split_at(digits.len() - 3);
    let mut parts = vec![last];
    while rest.len() > size {
        let (head, tail) = rest.split_at(rest.len() - size);
        parts.push(tail);
        rest = head;
    }
    parts.push(rest);
    parts.reverse();
    parts.join(sep)
}

/// `formatNumber(value, fmt, digits)`: a plain number in the person's separators, with "−" for a negative one.
pub(crate) fn number(value: f64, digits: u32, fmt: &Formats) -> String {
    let scale = 10f64.powi(digits as i32);
    let units = kb_rules::js_round(value.abs() * scale) as u64;
    let (whole, fraction) = (units / scale as u64, units % scale as u64);
    let mut text = group_digits(&whole.to_string(), fmt);
    if digits > 0 {
        text.push_str(&fmt.decimal);
        text.push_str(&format!("{fraction:0width$}", width = digits as usize));
    }
    if value < 0.0 && units != 0 {
        text.insert(0, '−');
    }
    text
}

/// The symbol of a currency as `currencySymbol` gives it (whatever the person's currency style is).
fn symbol(fmt: &Formats, currency: &str) -> String {
    let plain = Formats { currency_style: "symbol".into(), currency_position: "before".into(), ..fmt.clone() };
    plain.money(0, currency).chars().take_while(|c| !c.is_ascii_digit()).collect::<String>().trim_matches(['\u{A0}', ' ']).to_string()
}

/// `compact` of the chart: "€12k", "€1,2M" for the axis.
fn compact(cents: i64, fmt: &Formats, main: &str) -> String {
    let v = cents as f64 / 100.0;
    let a = v.abs();
    let n = if a >= 1e6 {
        format!("{}M", number(v / 1e6, 1, fmt))
    } else if a >= 1e4 {
        format!("{}k", number(v / 1e3, 0, fmt))
    } else {
        number(v, 0, fmt)
    };
    let sym = symbol(fmt, main);
    if fmt.currency_position.starts_with("before") {
        format!("{sym}{n}")
    } else {
        format!("{n} {sym}")
    }
}

fn signed(cents: i64, fmt: &Formats, currency: &str) -> String {
    format!("{}{}", if cents >= 0 { "+" } else { "" }, fmt.money(cents, currency))
}

/// The numbers of the summary on the screen: the stats, the period buttons, the chart and the groups of accounts.
fn show_summary(state: &AccountsState<'_>, ctl: &Ctl, main: &str, range: u32, available: Option<i32>, v: &Value, views: &[AccountView]) {
    let (cat, fmt) = (&ctl.cat, ctl.fmt.borrow().clone());
    let money = |c: i64| fmt.money(c, main);
    let history: Vec<(&str, i64, i64)> = v["history"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| (h["month"].as_str().unwrap_or("0000-01"), cents(h, "cents"), cents(h, "unconverted")))
        .collect();
    state.set_total(s(money(cents(v, "totalCents"))));
    state.set_assets(s(money(cents(v, "assetsCents"))));
    state.set_debts(s(money(-cents(v, "liabilitiesCents"))));
    let change = match (history.first(), history.last()) {
        (Some(first), Some(last)) if history.len() > 1 => Some(last.1 - first.1),
        _ => None,
    };
    state.set_total_hint(s(change.map_or_else(String::new, |c| {
        cat.tv("networth.change", &[("amount", &signed(c, &fmt, main)), ("months", &(history.len() - 1).to_string())])
    })));
    let unconverted = cents(v, "unconverted");
    state.set_unconverted_text(s(if unconverted > 0 { cat.tn("networth.unconverted", Some(unconverted), &[]) } else { String::new() }));

    // The period buttons: a longer period than the history there is would look the same as a shorter one.
    let options: Vec<SegmentOption> = RANGES
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let empty = *r > 0 && i > 0 && available.is_some_and(|a| a <= RANGES[i - 1] as i32);
            SegmentOption {
                label: s(if *r == 0 { cat.t("networth.all") } else { cat.tn("networth.years", Some(i64::from(r / 12)), &[]) }),
                icon: slint::Image::default(),
                has_icon: false,
                disabled: empty,
                tip: s(if empty { cat.t("networth.noOlder") } else { String::new() }),
            }
        })
        .collect();
    state.set_ranges(model(options));
    state.set_range_index(RANGES.iter().position(|r| *r == range).unwrap_or(1) as i32);

    // The line.
    let values: Vec<i64> = history.iter().map(|h| h.1).collect();
    let axis = kb_ui::charts::TrendAxis::new(&values);
    state.set_lo(axis.lo as f32);
    state.set_hi(axis.hi as f32);
    state.set_ticks(model(axis.ticks.iter().map(|t| *t as f32).collect()));
    state.set_tick_texts(model(axis.ticks.iter().map(|t| s(compact(*t as i64, &fmt, main))).collect()));
    let points: Vec<TrendPoint> = history
        .iter()
        .map(|(month, c, missing)| TrendPoint {
            label: s(format!("{} {}", month_short(year_month(month).1 as u32), month.get(2..4).unwrap_or(""))),
            cents: (*c).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
            value: s(money(*c)),
            note: s(if *missing > 0 { cat.tn("networth.missingRates", Some(*missing), &[]) } else { String::new() }),
        })
        .collect();
    let rows: Vec<(String, String)> = points.iter().map(|p| (p.label.to_string(), p.value.to_string())).collect();
    state.set_chart_summary(s(kb_ui::charts::trend_summary(&rows)));
    state.set_points(model(points));
    let starts = v["firstMonth"].as_str().filter(|_| range == 0 || available.is_some_and(|a| a < range as i32));
    state.set_starts_at(s(starts.map_or_else(String::new, |first| {
        let (y, m) = year_month(first);
        cat.tv("networth.startsAt", &[("month", &month_label(y, m as u32))])
    })));

    // The accounts by group (an archived account only while it still has money in it), then the archived ones.
    let groups: Vec<AccountGroup> = Group::ALL
        .iter()
        .filter_map(|group| {
            let list: Vec<&AccountView> = views.iter().filter(|a| group_of(&a.kind) == *group && stays_in_group(a)).collect();
            if list.is_empty() {
                return None;
            }
            let total: i64 = list.iter().map(|a| a.value_main_cents.unwrap_or(0)).sum();
            Some(AccountGroup {
                title: s(cat.t(&format!("networth.group.{}", group.key()))),
                total: s(money(total)),
                accounts: model(list.iter().map(|a| line(a, ctl, &fmt, main)).collect()),
            })
        })
        .collect();
    let archived: Vec<AccountLine> = views.iter().filter(|a| !stays_in_group(a)).map(|a| line(a, ctl, &fmt, main)).collect();
    state.set_no_accounts(views.is_empty());
    state.set_groups(model(groups));
    state.set_archived_title(s(cat.tv("accounts.archivedTitle", &[("count", &archived.len().to_string())])));
    if archived.is_empty() {
        state.set_archived_open(false);
    }
    state.set_archived(model(archived));
    let request = state.get_focus_request();
    if !request.is_empty() {
        state.set_focus_request(s(settle_focus(&request, views, state.get_archived_open())));
    }
}

/// The form was closed: if it was opened from this page, the focus goes back to the control that opened it.
pub(crate) fn form_closed(ui: &App) {
    let state = ui.global::<AccountsState>();
    let opener = state.get_opener();
    if !opener.is_empty() {
        state.set_focus_request(opener);
        state.set_opener(s(""));
    }
}

/// Where a request to put the focus back goes once the lists are drawn: `edit:<id>` stays while that account has a row to show (the
/// archived ones only under the open toggle), else the archived toggle, else Add account.
fn settle_focus(request: &str, views: &[AccountView], archived_open: bool) -> String {
    let Some(id) = request.strip_prefix("edit:").and_then(|id| id.parse::<i64>().ok()) else { return request.to_owned() };
    if views.iter().any(|a| a.id == id && (archived_open || stays_in_group(a))) {
        request.to_owned()
    } else if views.iter().any(|a| !stays_in_group(a)) {
        "toggle".to_owned()
    } else {
        "add".to_owned()
    }
}

/// An account of a group or of the archived list.
fn line(a: &AccountView, ctl: &Ctl, fmt: &Formats, main: &str) -> AccountLine {
    let cat = &ctl.cat;
    let currency = a.currency.as_str();
    let investment = a.kind == "investment";
    let before: Vec<String> = [cat.t(&format!("accountKind.{}", a.kind)), a.bank.clone()].into_iter().filter(|p| !p.is_empty()).collect();
    let mut after: Vec<String> = Vec::new();
    if currency != main {
        after.push(currency.to_string());
    }
    // What was last checked: the bank's balance, or for an investment the value that was recorded.
    match (&a.last_valuation, &a.last_bank) {
        (Some((date, _)), _) if investment => after.push(cat.tv("networth.valuedOn", &[("date", &fmt.date(date))])),
        (None, _) if investment => {}
        (_, Some((date, _))) => after.push(cat.tv("balance.checkedOn", &[("date", &fmt.date(date))])),
        (_, None) => after.push(cat.t("balance.notChecked")),
    }
    let (before, after) = match &a.iban {
        Some(_) => (
            if before.is_empty() { String::new() } else { format!("{} · ", before.join(" · ")) },
            if after.is_empty() { String::new() } else { format!(" · {}", after.join(" · ")) },
        ),
        None => (before.into_iter().chain(after).collect::<Vec<_>>().join(" · "), String::new()),
    };
    let off = a
        .last_bank
        .as_ref()
        .and_then(|(_, d)| *d)
        .filter(|d| *d != 0)
        .map(|d| cat.tv("balance.off", &[("difference", &fmt.money(d, currency))]));
    let gain_text = a.gain_cents.map(|g| {
        let invested = a.invested_cents.unwrap_or(0);
        let pct = if invested != 0 { format!(" ({}%)", number(g as f64 / invested.abs() as f64 * 100.0, 1, fmt)) } else { String::new() };
        format!("{}{pct}", signed(g, fmt, currency))
    });
    let approx = if currency == main {
        String::new()
    } else {
        a.value_main_cents.map_or_else(|| cat.t("fx.noRateShort"), |m| format!("≈ {}", fmt.money(m, main)))
    };
    // An archived account that holds no money has no balance to check.
    let (action, action_text) = match (a.archived && a.value_cents == 0, investment) {
        (true, _) => ("", String::new()),
        (false, true) => ("value", cat.t("networth.setValue")),
        (false, false) => ("balance", cat.t("accounts.checkBalance")),
    };
    let (action_key, edit_key) = (
        if investment { "accounts.updateValueNamed" } else { "accounts.checkBalanceNamed" },
        if a.archived { "accounts.restoreNamed" } else { "accounts.editNamed" },
    );
    AccountLine {
        id: a.id as i32,
        name: s(&a.name),
        archived: a.archived,
        detail_before: s(before),
        iban_hidden: s(a.iban.as_deref().map(mask_account).unwrap_or_default()),
        iban_shown: s(a.iban.as_deref().map(shown_account).unwrap_or_default()),
        has_iban: a.iban.is_some(),
        detail_after: s(after),
        value: s(fmt.money(a.value_cents, currency)),
        approx: s(approx),
        off: s(off.unwrap_or_default()),
        has_gain: a.gain_cents.is_some(),
        gain: s(gain_text.unwrap_or_default()),
        gain_negative: a.gain_cents.is_some_and(|g| g < 0),
        action: s(action),
        action_text: s(action_text),
        action_label: s(cat.tv(action_key, &[("name", &a.name)])),
        edit_label: s(cat.tv(edit_key, &[("name", &a.name)])),
        show_label: s(cat.tv("accounts.showTransactions", &[("name", &a.name)])),
        eye_label: s(cat.tv("settings.holdToShowNumberOf", &[("name", &a.name)])),
    }
}
