//! Budgets (`Budgets.tsx`): the budget of every category for a month next to what was spent, the categories and the rules of
//! categorisation. The dialogs are in `budgets/categories.rs` (list, add, rename, archive) and `budgets/rules.rs` (list, order,
//! create, edit, delete, with the preview of what a rule reaches).
//!
//! Intentional differences from `Budgets.tsx`:
//! - A rule can be edited (`rules.update`); the renderer only creates, orders and deletes. Both ask whether the rule also applies
//!   to the uncategorised transactions that match it (the renderer always does).
//! - Deleting a rule asks first and there is no Undo: the core has no operation that restores a deleted rule.
//! - The categories that are over budget are named in a line above the table (a live region), the renderer only colours the row.
//! - There is no highlight of the category a tip pointed to: the page does not take a month or a category when it is opened.
//! - Numbers in a rule (account numbers, card numbers) are masked while "hide numbers" is on and shown while the eye of the rules
//!   dialog is held (one eye for the list, not one per rule); the fields of the forms show the real text.
//! - The table is a list of rows with an amount input in each, not an HTML table: the focus order is name, budget, next row.
//! - The "put it in" list of a rule has the categories that are not archived (the one of the rule being edited stays in it).
mod categories;
mod rows;
mod rules;
#[cfg(test)]
mod tests;

use crate::app::{s, Ctl};
use crate::format::{month_label, Formats, MONTHS};
use crate::view::Res;
use crate::{App, BudgetItem, BudgetsState, Rules, ShellState};
use kb_i18n::Catalog;
use kb_ui::amount::{parse_amount, AmountFormat};
use rows::Line;
use serde_json::{json, Value};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, VecModel, Weak};
use std::cell::RefCell;
use std::rc::Rc;

/// What the page knows besides what is on screen.
#[derive(Default)]
pub(crate) struct St {
    pub year: i32,
    pub month: u32,
    pub lines: Vec<Line>,
    pub model: Option<Rc<VecModel<BudgetItem>>>,
    pub main: String,
    pub hide_numbers: bool,
    pub categories: Vec<categories::Category>,
    pub rename: Option<i64>,
    pub rules: Vec<rules::Rule>,
    pub form: rules::Form,
    pub delete_rule: Option<i64>,
}

pub(crate) struct Page {
    pub ui: Weak<App>,
    pub ctl: std::rc::Weak<Ctl>,
    pub st: RefCell<St>,
    pub debounce: Timer,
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
    let page = Rc::new(Page {
        ui: ui.as_weak(),
        ctl: Rc::downgrade(ctl),
        st: RefCell::new(St { main: "EUR".into(), hide_numbers: true, ..St::default() }),
        debounce: Timer::default(),
    });
    PAGE.with(|p| *p.borrow_mut() = Some(page));
    let b = ui.global::<BudgetsState>();
    b.on_month_changed(|year, month| {
        with_page(|p| {
            {
                let mut st = p.st.borrow_mut();
                st.year = year;
                st.month = month as u32;
                st.model = None;
            }
            p.reload_rows();
        })
    });
    b.on_set_budget(|row, text| with_page(|p| p.set_budget(row as usize, &text)));
    b.on_copy_previous(|| with_page(|p| p.copy_previous()));
    b.on_categories_clicked(|| with_page(|p| p.open_categories()));
    b.on_rules_clicked(|| with_page(|p| p.open_rules()));
    b.on_dialog_close(|| with_page(|p| p.close_dialog()));
    categories::wire(ui);
    rules::wire(ui);
}

/// What the assistant is told of this page when a message is sent (`usePublishPageContext` of Budgets.tsx): the month and the
/// categories with their budget and what was spent (the first 50).
pub(crate) fn page_context() -> Option<Value> {
    let mut context = None;
    with_page(|p| {
        let st = p.st.borrow();
        let rows: Vec<Value> = st
            .lines
            .iter()
            .take(50)
            .map(|l| json!({ "categoryId": l.category_id, "category": l.name, "budgetCents": l.budget, "spentCents": l.spent }))
            .collect();
        context = Some(json!({
            "page": "budgets",
            "filters": { "month": format!("{:04}-{:02}", st.year, st.month) },
            "selectedIds": [],
            "openId": null,
            "rows": rows,
        }));
    });
    context
}

/// The page is opened: the words, this month, then the settings and the rows.
pub fn show(ctl: &Ctl, ui: &App) {
    {
        let f = ctl.fmt.borrow();
        let rules = ui.global::<Rules>();
        rules.set_amount_decimal(s(&f.decimal));
        rules.set_amount_group(s(&f.group));
        rules.set_date_pattern(s(&f.date));
    }
    let state = ui.global::<BudgetsState>();
    state.set_month_names(strings(MONTHS.iter().map(|m| m.chars().take(3).collect::<String>())));
    state.set_today_year(ctl.cfg.today.0);
    state.set_today_month(ctl.cfg.today.1 as i32);
    state.set_table_label(s(ctl.cat.t("budgets.title")));
    state.set_eye_label(s(ctl.cat.t("native.holdToShowNumbers")));
    state.set_kinds(strings(categories::KINDS.iter().map(|k| ctl.cat.t(&format!("categories.kind.{k}")))));
    state.set_dialog("".into());
    state.set_loaded(false);
    with_page(|p| {
        {
            let mut st = p.st.borrow_mut();
            (st.year, st.month) = (ctl.cfg.today.0, ctl.cfg.today.1);
            st.model = None;
            st.lines.clear();
        }
        p.load();
    });
}

/// The data of the book changed: the rows, the settings, and the list of an open dialog are read again.
pub fn on_data_changed(_ctl: &Rc<Ctl>, ui: &App) {
    if ui.global::<ShellState>().get_page() == "budgets" {
        with_page(|p| {
            p.load();
            p.refresh_dialog();
        });
    }
}

pub(crate) fn strings(items: impl IntoIterator<Item = String>) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(items.into_iter().map(SharedString::from).collect::<Vec<_>>()))
}

impl Page {
    pub(crate) fn ctl(&self) -> Option<Rc<Ctl>> {
        self.ctl.upgrade()
    }

    pub(crate) fn cat(&self) -> Option<Rc<Catalog>> {
        self.ctl().map(|c| c.cat.clone())
    }

    /// Runs an operation in the background and hands its answer to `then` on the UI thread.
    pub(crate) fn op(&self, op: &'static str, input: Value, then: impl FnOnce(&Rc<Page>, Res) + Send + 'static) {
        if let Some(ctl) = self.ctl() {
            // The tests have no event loop: their answers come back through a queue the test empties.
            #[cfg(test)]
            if crate::testkit::hook::active() {
                crate::testkit::hook::run(ctl.service.clone(), op, input, Box::new(move |res| with_page(|p| then(p, res))));
                return;
            }
            ctl.run(op, input, move |_, _, res| with_page(|p| then(p, res)));
        }
    }

    pub(crate) fn toast_error(&self, e: &kb_service::AppError) {
        if let Some(ctl) = self.ctl() {
            ctl.toast("error", ctl.error_shown(e));
        }
    }

    pub(crate) fn toast_ok(&self, message: String) {
        if let Some(ctl) = self.ctl() {
            ctl.toast("success", message);
        }
    }

    pub(crate) fn amount_format(&self) -> AmountFormat {
        let fmt = self.formats();
        AmountFormat::from_strs(&fmt.decimal, &fmt.group)
    }

    pub(crate) fn formats(&self) -> Formats {
        self.ctl().map(|c| c.fmt.borrow().clone()).unwrap_or_default()
    }

    pub(crate) fn set_dialog(&self, name: &str) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<BudgetsState>().set_dialog(name.into());
        }
    }

    fn dialog(&self) -> String {
        self.ui.upgrade().map(|ui| ui.global::<BudgetsState>().get_dialog().to_string()).unwrap_or_default()
    }

    /// Escape or Close: the dialog goes; the rows are read again (a category may have been archived or a rule applied).
    fn close_dialog(self: &Rc<Self>) {
        self.set_dialog("");
        self.reload_rows();
    }

    /// The list of the open dialog is read again.
    fn refresh_dialog(self: &Rc<Self>) {
        match self.dialog().as_str() {
            "categories" => self.load_categories(|_| {}),
            "rules" => self.load_rules(|_| {}),
            _ => {}
        }
    }

    fn month_key(&self) -> String {
        let st = self.st.borrow();
        format!("{:04}-{:02}", st.year, st.month)
    }

    /// The settings (money and "hide numbers"), then the rows.
    fn load(self: &Rc<Self>) {
        self.op("settings.get", json!({}), |p, res| {
            if let Ok(v) = res {
                let mut st = p.st.borrow_mut();
                st.main = v["currency"].as_str().unwrap_or("EUR").into();
                st.hide_numbers = v["hideAccountNumbers"].as_bool().unwrap_or(true);
            }
            if let Some(ui) = p.ui.upgrade() {
                ui.global::<BudgetsState>().set_hide_numbers(p.st.borrow().hide_numbers);
            }
            p.show_rules();
            p.reload_rows();
        });
    }

    fn reload_rows(self: &Rc<Self>) {
        let key = self.month_key();
        self.op("budgets.list", json!({ "month": key }), move |p, res| p.rows_arrived(&key, res));
    }

    /// The rows of month `key` are here (they are dropped when the page has moved to another month since).
    fn rows_arrived(self: &Rc<Self>, key: &str, res: Res) {
        if key != self.month_key() {
            return;
        }
        match res {
            Ok(v) => {
                self.st.borrow_mut().lines = rows::parse(&v);
                self.show_rows(key);
            }
            Err(e) => self.toast_error(&e),
        }
    }

    /// The table, its total line and the over-budget sentence. A row that has the same category and budget as before only gets its
    /// spent amount written again: an input the person is in keeps its focus and its text.
    fn show_rows(&self, key: &str) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let (fmt, amounts) = (self.formats(), self.amount_format());
        let mut st = self.st.borrow_mut();
        let items: Vec<BudgetItem> = st.lines.iter().map(|l| rows::item(l, &fmt, &st.main, &amounts, &ctl.cat)).collect();
        let state = ui.global::<BudgetsState>();
        let stable = st.model.as_ref().filter(|m| {
            m.row_count() == items.len()
                && items.iter().enumerate().all(|(i, n)| m.row_data(i).is_some_and(|o| o.name == n.name && o.budget == n.budget))
        });
        match stable {
            Some(model) => {
                for (i, item) in items.into_iter().enumerate() {
                    if model.row_data(i).as_ref() != Some(&item) {
                        model.set_row_data(i, item);
                    }
                }
            }
            None => {
                let model = Rc::new(VecModel::from(items));
                state.set_rows(model.clone().into());
                st.model = Some(model);
            }
        }
        let (budget, spent) = rows::totals(&st.lines);
        state.set_total_budget(s(budget.map_or_else(|| "—".to_owned(), |b| fmt.money(b, &st.main))));
        state.set_total_spent(s(fmt.money(spent, &st.main)));
        state.set_over_text(s(rows::over_text(&st.lines, &ctl.cat)));
        state.set_show_empty_hint(budget.is_none());
        state.set_loaded(true);
        let (y, m) = (key[..4].parse().unwrap_or(st.year), key[5..].parse().unwrap_or(st.month));
        state.set_year(y);
        state.set_month(m as i32);
        state.set_month_label(s(month_label(y, m)));
    }

    /// The input of row `row` lost its focus or took Enter: an empty text takes the budget away, a number sets it.
    fn set_budget(self: &Rc<Self>, row: usize, text: &str) {
        let amounts = self.amount_format();
        let Some((category, current)) = self.st.borrow().lines.get(row).map(|l| (l.category_id, l.budget)) else { return };
        let cents = if text.trim().is_empty() {
            None
        } else {
            match parse_amount(text, &amounts).filter(|c| *c >= 0) {
                Some(c) => Some(c),
                None => {
                    if let Some(ctl) = self.ctl() {
                        ctl.toast("error", ctl.cat.t("budgets.invalid"));
                    }
                    return;
                }
            }
        };
        if cents == current {
            return;
        }
        // Written down at once, so that the answer (the same budgets) only changes the spent amounts.
        self.st.borrow_mut().lines[row].budget = cents;
        let key = self.month_key();
        self.op("budgets.set", json!({ "categoryId": category, "month": key, "amountCents": cents }), move |p, res| match res {
            Ok(v) => p.rows_arrived(&key, Ok(v)),
            Err(e) => {
                p.toast_error(&e);
                p.st.borrow_mut().model = None;
                p.reload_rows();
            }
        });
    }

    fn copy_previous(self: &Rc<Self>) {
        let key = self.month_key();
        self.op("budgets.copyPrevious", json!({ "month": key }), |p, res| match res {
            Ok(v) => {
                if let Some(cat) = p.cat() {
                    p.toast_ok(cat.tn("budgets.copied", Some(v["copied"].as_i64().unwrap_or(0)), &[]));
                }
                p.st.borrow_mut().model = None;
                p.reload_rows();
            }
            Err(e) => p.toast_error(&e),
        });
    }
}
