//! Net worth (`NetWorth.tsx`): what there is and what is owed, the history as a line, the accounts by group, and the two dialogs behind
//! the buttons of an account: the recorded values of an investment (`valuations.*`) and the balances the bank showed (`balances.*`,
//! the `BankBalanceModal` of `BankBalance.tsx`; its code is in `networth/balance.rs`, its dialog in `ui/pages/networth/balance.slint`).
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
//! - The balance dialog is shared with nothing yet: Settings → Accounts has no "Bank balance" button in the native app, and the
//!   import check (`ImportBalanceCheck`) comes with the Import page. The dialog reads and writes `NetworthState` only.
mod balance;
#[cfg(test)]
mod tests;
mod value;

use super::year::run;
use crate::app::{s, Ctl};
use crate::format::{month_label, month_short, Formats};
use crate::view::{error_text, Res};
use crate::{AccountGroup, AccountLine, App, NetworthState, SegmentOption, ShellState, TrendPoint};
use kb_ui::amount::AmountFormat;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel, Weak};
use std::cell::RefCell;
use std::rc::Rc;

/// The periods of the history in months (0 = all), in the order of the buttons.
const RANGES: [u32; 4] = [12, 24, 60, 0];
const DEFAULT_RANGE: u32 = 24;
/// The groups of accounts: the kinds in it and the key of its title.
const GROUPS: [(&[&str], &str); 4] = [
    (&["current", "cash", "other"], "everyday"),
    (&["savings"], "savings"),
    (&["investment"], "investments"),
    (&["credit_card", "loan"], "debts"),
];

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

pub fn wire(ctl: &Rc<Ctl>, ui: &App) {
    let st = St { main: "EUR".into(), range: DEFAULT_RANGE, ..St::default() };
    PAGE.with(|p| *p.borrow_mut() = Some(Rc::new(Page { ui: ui.as_weak(), ctl: Rc::downgrade(ctl), st: RefCell::new(st) })));
    let state = ui.global::<NetworthState>();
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
    let state = ui.global::<NetworthState>();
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
    if ui.global::<ShellState>().get_page() == "networth" {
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

    /// The settings (the main currency), then the summary of the period.
    fn load(self: &Rc<Self>) {
        let range = self.st.borrow().range;
        self.op("settings.get", json!({}), move |p, res| {
            if let Ok(v) = res {
                p.st.borrow_mut().main = v["currency"].as_str().unwrap_or("EUR").into();
            }
            p.op("networth.summary", json!({ "months": range }), move |p, res| p.arrived(range, res));
        });
    }

    /// The summary for `range` is here (dropped when another period has been picked since).
    fn arrived(self: &Rc<Self>, range: u32, res: Res) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        if range != self.st.borrow().range {
            return;
        }
        let state = ui.global::<NetworthState>();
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
                let main = self.st.borrow().main.clone();
                self.st.borrow_mut().accounts = accounts(&v);
                show_summary(&state, &ctl, &main, range, available, &v);
            }
            Err(e) => state.set_error(s(error_text(&ctl.cat, "networth.summary", &e))),
        }
        state.set_loaded(true);
    }

    /// Escape or Close: the dialog goes.
    pub(crate) fn close_dialog(&self) {
        {
            let mut st = self.st.borrow_mut();
            (st.open, st.delete) = (None, None);
        }
        if let Some(ui) = self.ui.upgrade() {
            let state = ui.global::<NetworthState>();
            state.set_dialog("".into());
            state.set_delete_open(false);
        }
    }

    /// "Delete" was confirmed: the value or the balance goes (both are rows of the same table, `valuations.delete`).
    fn confirm_delete(self: &Rc<Self>) {
        let open = self.st.borrow().open.clone();
        let what = self.st.borrow_mut().delete.take();
        let (Some(ui), Some(account), Some(what)) = (self.ui.upgrade(), open, what) else { return };
        ui.global::<NetworthState>().set_delete_open(false);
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
            ui.global::<NetworthState>().set_delete_open(false);
        }
    }

    /// The question before a delete: `what` is the line, `message` what the question says.
    pub(crate) fn ask_delete(&self, what: Delete, title: String, message: String) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.st.borrow_mut().delete = Some(what);
        let state = ui.global::<NetworthState>();
        state.set_delete_title(s(title));
        state.set_delete_message(s(message));
        state.set_delete_open(true);
    }

    /// The list of the open dialog is read again.
    fn refresh_dialog(self: &Rc<Self>) {
        let (open, name) = (self.st.borrow().open.clone(), self.ui.upgrade().map(|u| u.global::<NetworthState>().get_dialog()));
        match (open, name.as_deref()) {
            (Some(account), Some("value")) => self.load_values(&account),
            (Some(account), Some("balance")) => self.load_balances(&account),
            _ => {}
        }
    }
}

fn accounts(v: &Value) -> Vec<Account> {
    v["accounts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| Account {
            id: a["id"].as_i64().unwrap_or(0),
            name: a["name"].as_str().unwrap_or_default().into(),
            currency: a["currency"].as_str().unwrap_or("EUR").into(),
            value_cents: a["valueCents"].as_i64().unwrap_or(0),
        })
        .collect()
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
fn show_summary(state: &NetworthState<'_>, ctl: &Ctl, main: &str, range: u32, available: Option<i32>, v: &Value) {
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

    // The accounts by group (an archived account only while it still has money in it).
    let all: Vec<&Value> = v["accounts"].as_array().into_iter().flatten().collect();
    let groups: Vec<AccountGroup> = GROUPS
        .iter()
        .filter_map(|(kinds, key)| {
            let list: Vec<&Value> = all
                .iter()
                .copied()
                .filter(|a| kinds.contains(&a["kind"].as_str().unwrap_or("")) && (a["archived"] != true || cents(a, "valueCents") != 0))
                .collect();
            if list.is_empty() {
                return None;
            }
            let total: i64 = list.iter().map(|a| a["valueMainCents"].as_i64().unwrap_or(0)).sum();
            Some(AccountGroup {
                title: s(cat.t(&format!("networth.group.{key}"))),
                total: s(money(total)),
                accounts: model(list.iter().map(|a| line(a, ctl, &fmt, main)).collect()),
            })
        })
        .collect();
    state.set_no_accounts(all.is_empty());
    state.set_groups(model(groups));
}

/// An account of a group.
fn line(a: &Value, ctl: &Ctl, fmt: &Formats, main: &str) -> AccountLine {
    let cat = &ctl.cat;
    let currency = a["currency"].as_str().unwrap_or("EUR");
    let kind = a["kind"].as_str().unwrap_or("other");
    let name = a["name"].as_str().unwrap_or_default();
    let mut subtitle = cat.t(&format!("accountKind.{kind}"));
    if let Some(on) = a["lastValuation"]["date"].as_str() {
        subtitle.push_str(&format!(" · {}", cat.tv("networth.valuedOn", &[("date", &fmt.date(on))])));
    }
    let gain = a["gainCents"].as_i64();
    let gain_text = gain.map(|g| {
        let invested = cents(a, "investedCents");
        let pct = if invested != 0 { format!(" ({}%)", number(g as f64 / invested.abs() as f64 * 100.0, 1, fmt)) } else { String::new() };
        format!("{}{pct}", signed(g, fmt, currency))
    });
    let approx = if currency == main {
        String::new()
    } else {
        a["valueMainCents"].as_i64().map_or_else(|| cat.t("fx.noRateShort"), |m| format!("≈ {}", fmt.money(m, main)))
    };
    let investment = kind == "investment";
    AccountLine {
        id: a["id"].as_i64().unwrap_or(0) as i32,
        name: s(name),
        archived: a["archived"] == true,
        subtitle: s(subtitle),
        has_gain: gain.is_some(),
        gain: s(gain_text.unwrap_or_default()),
        gain_negative: gain.is_some_and(|g| g < 0),
        value: s(fmt.money(cents(a, "valueCents"), currency)),
        approx: s(approx),
        investment,
        action: s(cat.t(if investment { "networth.setValue" } else { "balance.button" })),
        owner: s(name),
    }
}
