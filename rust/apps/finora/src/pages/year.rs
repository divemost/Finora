//! Year (`Year.tsx`): one year's income, spending and net, the months as bars, the table by category and the totals of every year
//! (`summary.year`); the CSV of the year is `export.csv`.
//!
//! Intentional differences from `Year.tsx`:
//! - "Report (PDF)" is shown but disabled, with the "not available in this version yet" text as its description: `export.pdf` is
//!   not ported (batch B11).
//! - The table does not scroll sideways: the twelve months share the width of the page (at least 32 px each), long names are
//!   cut with "…" and the first column does not stay in place. A line is read by a screen reader as one sentence.
//! - The section heads are written in capitals by the page (CSS does it in the renderer).
//! - The years can be stepped to 1900..=2200 only (the limits of the operation); the arrows stop there.
//! - Month names are English (`format::month_short`) until the CLDR names are ported; the amounts follow the person's formats.
//! - A month above 21.4 million in one of the bars is drawn lower than it is (the chart takes 32-bit cents).
//! - Texts with numbers in them (amounts of the exports, notes) are not masked by "hide numbers": nothing on this page is an
//!   account or card number.
#[cfg(test)]
pub(crate) mod testkit;
#[cfg(test)]
mod tests;

use crate::app::{s, Ctl};
use crate::format::{month_short, Formats};
use crate::view::{error_text, Res};
use crate::{App, MonthDatum, ShellState, YearRow, YearState, YearTotals};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::cell::RefCell;
use std::rc::Rc;

/// The columns of the CSV, by the keys of `export.col.*` (`csvLabels` of lib/export.ts).
const EXPORT_COLUMNS: [&str; 10] =
    ["date", "account", "counterparty", "iban", "description", "communication", "category", "amount", "currency", "notes"];
/// The years `summary.year` accepts.
const YEARS: std::ops::RangeInclusive<i32> = 1900..=2200;

#[derive(Default)]
struct St {
    year: i32,
    /// The main currency, from `settings.get`.
    main: String,
}

struct Page {
    ui: Weak<App>,
    ctl: std::rc::Weak<Ctl>,
    st: RefCell<St>,
}

thread_local! {
    static PAGE: RefCell<Option<Rc<Page>>> = const { RefCell::new(None) };
}

fn with_page(f: impl FnOnce(&Rc<Page>)) {
    if let Some(p) = PAGE.with(|p| p.borrow().clone()) {
        f(&p);
    }
}

/// Runs an operation in the background and hands its answer to `then` on the UI thread (the Net worth page uses it too). The
/// tests have no event loop: their answers come back through the queue of `testkit`, which the test empties.
pub(crate) fn run(ctl: &Ctl, op: &'static str, input: Value, then: impl FnOnce(Res) + Send + 'static) {
    #[cfg(test)]
    if crate::testkit::hook::active() {
        crate::testkit::hook::run(ctl.service.clone(), op, input, Box::new(then));
        return;
    }
    ctl.run(op, input, move |_, _, res| then(res));
}

pub fn wire(ctl: &Rc<Ctl>, ui: &App) {
    let page = Rc::new(Page { ui: ui.as_weak(), ctl: Rc::downgrade(ctl), st: RefCell::new(St { main: "EUR".into(), ..St::default() }) });
    PAGE.with(|p| *p.borrow_mut() = Some(page));
    let state = ui.global::<YearState>();
    state.on_year_picked(|year| with_page(|p| p.pick(year)));
    state.on_export_clicked(|| with_page(|p| p.export_csv()));
}

/// The page is opened: this year, then the settings and the summary.
pub fn show(ctl: &Ctl, ui: &App) {
    let state = ui.global::<YearState>();
    state.set_pdf_note(s(ctl.cat.tv("native.opNotPorted", &[("op", "export.pdf")])));
    state.set_loaded(false);
    state.set_error("".into());
    state.set_year(ctl.cfg.today.0);
    with_page(|p| {
        p.st.borrow_mut().year = ctl.cfg.today.0;
        p.load();
    });
}

/// The data of the book changed: the year is read again.
pub fn on_data_changed(_ctl: &Rc<Ctl>, ui: &App) {
    if ui.global::<ShellState>().get_page() == "year" {
        with_page(|p| p.load());
    }
}

impl Page {
    fn op(&self, op: &'static str, input: Value, then: impl FnOnce(&Rc<Page>, Res) + Send + 'static) {
        if let Some(ctl) = self.ctl.upgrade() {
            run(&ctl, op, input, move |res| with_page(|p| then(p, res)));
        }
    }

    /// The year of an arrow or of "All years".
    fn pick(self: &Rc<Self>, year: i32) {
        if !YEARS.contains(&year) {
            return;
        }
        self.st.borrow_mut().year = year;
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<YearState>().set_year(year);
        }
        self.load();
    }

    /// The settings (the main currency), then the summary of the year.
    fn load(self: &Rc<Self>) {
        let year = self.st.borrow().year;
        self.op("settings.get", json!({}), move |p, res| {
            if let Ok(v) = res {
                p.st.borrow_mut().main = v["currency"].as_str().unwrap_or("EUR").into();
            }
            p.op("summary.year", json!({ "year": year }), move |p, res| p.arrived(year, res));
        });
    }

    /// The summary of `year` is here (dropped when the page has moved to another year since).
    fn arrived(&self, year: i32, res: Res) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl.upgrade()) else { return };
        if year != self.st.borrow().year {
            return;
        }
        let state = ui.global::<YearState>();
        match res {
            Ok(v) => {
                state.set_error("".into());
                show_summary(&state, &ctl, &self.st.borrow().main, year, &v);
            }
            Err(e) => {
                state.set_error(s(error_text(&ctl.cat, "summary.year", &e)));
                state.set_can_export(false);
            }
        }
        state.set_loaded(true);
    }

    /// Export CSV: the transactions of the year (`exportTransactions` with the year as its filter). The person picks the file in the
    /// save dialog; cancelling it is told too, so that the click is not left without an answer.
    fn export_csv(&self) {
        let (Some(ctl), Some(ui)) = (self.ctl.upgrade(), self.ui.upgrade()) else { return };
        let year = self.st.borrow().year;
        let labels: Vec<String> = EXPORT_COLUMNS.iter().map(|k| ctl.cat.t(&format!("export.col.{k}"))).collect();
        let input = json!({
            "filter": { "from": format!("{year}-01-01"), "to": format!("{year}-12-31") },
            "labels": labels,
            "defaultName": format!("Kasboek {year}.csv"),
        });
        ui.global::<YearState>().set_exporting(true);
        self.op("export.csv", input, |p, res| {
            let (Some(ctl), Some(ui)) = (p.ctl.upgrade(), p.ui.upgrade()) else { return };
            ui.global::<YearState>().set_exporting(false);
            match res {
                Ok(v) if v["file"].is_string() => ctl.toast("info", ctl.cat.tn("export.saved", v["rows"].as_i64(), &[])),
                Ok(_) => ctl.toast("info", ctl.cat.t("native.tx.exportCancelled")),
                Err(e) => ctl.toast("error", ctl.err_text(&e)),
            }
        });
    }
}

/// `short` of Year.tsx: money without ",00" (or ".00") at the end of it, and nothing for zero.
fn short(cents: i64, fmt: &Formats, main: &str) -> String {
    if cents == 0 {
        return String::new();
    }
    let text = fmt.money(cents, main);
    // The first ",00" / ".00" that has no digit after it (`/[,.]00(?=\D*$)/`).
    let at = text
        .char_indices()
        .find(|&(i, c)| (c == ',' || c == '.') && text[i + 1..].starts_with("00") && !text[i + 3..].chars().any(|d| d.is_ascii_digit()));
    match at {
        Some((i, _)) => format!("{}{}", &text[..i], &text[i + 3..]),
        None => text,
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn cents(v: &Value, key: &str) -> i64 {
    v[key].as_i64().unwrap_or(0)
}

/// A line of "All years" for a screen reader: "2026: Income €1, Spending €2, Saved €3".
fn sentence(head: &str, parts: &[(&str, &str)]) -> String {
    let body = parts.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>().join(", ");
    format!("{head}: {body}")
}

/// The numbers of the summary on the screen: the three stats, the bars, the table by category and the years.
fn show_summary(state: &YearState<'_>, ctl: &Ctl, main: &str, year: i32, v: &Value) {
    let (cat, fmt) = (&ctl.cat, ctl.fmt.borrow().clone());
    let money = |c: i64| fmt.money(c, main);
    let (income, spending, budgeted) = (cents(v, "incomeCents"), cents(v, "spendingCents"), cents(v, "budgetedCents"));
    let net = income - spending;
    state.set_income(s(money(income)));
    state.set_spending(s(money(spending)));
    state.set_spending_hint(s(if budgeted > 0 { cat.tv("year.budgeted", &[("amount", &money(budgeted))]) } else { String::new() }));
    state.set_net(s(format!("{}{}", if net > 0 { "+" } else { "" }, money(net))));
    state.set_net_tone(
        if net == 0 {
            ""
        } else if net > 0 {
            "accent"
        } else {
            "negative"
        }
        .into(),
    );
    let saved = (income > 0).then(|| kb_rules::js_round(net as f64 / income as f64 * 100.0) as i64);
    state.set_net_hint(s(saved.map_or_else(String::new, |pct| cat.tv("year.saved", &[("pct", &pct.to_string())]))));
    state.set_can_export(income > 0 || spending > 0);

    // The bars.
    let months: Vec<(String, i64, i64)> = v["months"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            let number = m["month"].as_str().and_then(|k| k.get(5..7)).and_then(|k| k.parse().ok()).unwrap_or(1);
            (month_short(number), cents(m, "incomeCents"), cents(m, "spendingCents"))
        })
        .collect();
    state.set_month_top(kb_ui::charts::month_top(&months.iter().map(|m| (m.1, m.2)).collect::<Vec<_>>()));
    let fit = |c: i64| c.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
    let data: Vec<MonthDatum> = months
        .iter()
        .map(|(label, i, sp)| MonthDatum {
            label: s(label.as_str()),
            income: fit(*i),
            spending: fit(*sp),
            income_text: s(money(*i)),
            spending_text: s(money(*sp)),
        })
        .collect();
    state.set_months(model(data));
    let summary: Vec<(String, String, String)> = months.iter().map(|(l, i, sp)| (l.clone(), money(*i), money(*sp))).collect();
    state.set_chart_summary(s(kb_ui::charts::month_summary(&summary, &cat.t("overview.income"), &cat.t("overview.spending"))));
    state.set_month_heads(model(months.iter().map(|m| s(m.0.as_str())).collect()));

    // The table by category: income, then spending, each with its total line.
    let categories: Vec<&Value> = v["categories"].as_array().into_iter().flatten().collect();
    let mut rows: Vec<YearRow> = Vec::new();
    for (kind, title) in [("income", "year.income"), ("expense", "year.spending")] {
        let list: Vec<&Value> = categories.iter().copied().filter(|c| c["kind"] == kind).collect();
        if list.is_empty() {
            continue;
        }
        let head = cat.t(title).to_uppercase();
        rows.push(YearRow {
            kind: "section".into(),
            name: s(head.as_str()),
            cells: model(vec![SharedString::default(); 12]),
            total: SharedString::default(),
            label: s(head.as_str()),
        });
        let line = |kind: &str, name: String, per_month: Vec<i64>, total: i64| {
            let spoken: Vec<String> = months
                .iter()
                .zip(&per_month)
                .filter(|(_, c)| **c != 0)
                .map(|(m, c)| format!("{} {}", m.0, short(*c, &fmt, main)))
                .collect();
            let label = format!(
                "{name}: {}{}{} {}",
                spoken.join(", "),
                if spoken.is_empty() { "" } else { ", " },
                cat.t("year.total"),
                money(total)
            );
            YearRow {
                kind: kind.into(),
                name: s(name.as_str()),
                cells: model(per_month.iter().map(|c| s(short(*c, &fmt, main))).collect()),
                total: s(money(total)),
                label: s(label),
            }
        };
        let mut sums = vec![0i64; 12];
        for c in &list {
            let per_month: Vec<i64> = (0..12).map(|i| c["months"][i].as_i64().unwrap_or(0)).collect();
            for (sum, m) in sums.iter_mut().zip(&per_month) {
                *sum += m;
            }
            let name = c["name"].as_str().filter(|n| !n.is_empty()).map_or_else(|| cat.t("transactions.uncategorized"), str::to_owned);
            rows.push(line("row", name, per_month, cents(c, "totalCents")));
        }
        let all = sums.iter().sum();
        rows.push(line("total", cat.t("year.total"), sums, all));
    }
    state.set_rows(model(rows));

    // All years, the newest first.
    let (income_name, spending_name, net_name) = (cat.t("overview.income"), cat.t("overview.spending"), cat.t("year.net"));
    let years: Vec<YearTotals> = v["years"]
        .as_array()
        .into_iter()
        .flatten()
        .rev()
        .map(|y| {
            let number = y["year"].as_i64().unwrap_or(0) as i32;
            let (i, sp) = (cents(y, "incomeCents"), cents(y, "spendingCents"));
            let n = i - sp;
            let net_text = format!("{}{}", if n > 0 { "+" } else { "" }, money(n));
            YearTotals {
                year: number,
                income: s(money(i)),
                spending: s(money(sp)),
                net: s(net_text.as_str()),
                tone: if n == 0 {
                    ""
                } else if n > 0 {
                    "accent"
                } else {
                    "negative"
                }
                .into(),
                current: number == year,
                label: s(sentence(&number.to_string(), &[(&income_name, &money(i)), (&spending_name, &money(sp)), (&net_name, &net_text)])),
            }
        })
        .collect();
    state.set_years(model(years));
}
