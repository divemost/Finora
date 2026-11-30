//! Recurring (`Recurring.tsx`): the fixed costs and the fixed income found in the transactions, what is paid or still due this
//! month, the price changes, and the payments that are not counted (`recurring.list`, `recurring.hide`). The dialog that changes the
//! category of all payments of one item (with a rule for later ones) is in `recurring/category.rs`.
//!
//! Intentional differences from `Recurring.tsx`:
//! - The row menu is the app's `ContextMenu` opened by the "..." button (the same commands); it is not a browser menu.
//! - "Show payments" opens Transactions with the search set to the name (all other filters cleared), through the filter of that page;
//!   a saved search or a date range that was on screen there is gone.
//! - The "no longer counted" line with Undo stays for 8 seconds, as in the renderer, and is a polite live region: a screen reader
//!   reads it when it appears.
//! - The rule offered with "Change category" is made after the payments moved; if the rule fails the toast says the payments were
//!   moved (as in the renderer). The rule's reach is read with `rules.preview` whenever the category or the box changes.
//! - The row has no hold-to-reveal eye for account numbers: they are masked while "hide numbers" is on, and the dates and amounts
//!   follow the person's Formats.
//! - A cost that went up and income that went up are both marked with the warning colour, exactly as `Recurring.tsx` does (its
//!   `priceChangeCents * sign` test); that looks unintended for income and is kept for parity.
//! - The categories of the dialog are the ones that are not archived (and the item's own).
mod category;
mod items;
#[cfg(test)]
mod tests;

use crate::app::{s, Ctl};
use crate::format::Formats;
use crate::view::Res;
use crate::{App, MenuItemData, RecurringState, ShellState, TransactionsState};
use items::{Item, Style, Summary};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel, Weak};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// How long the "no longer counted" line with Undo stays where the item was.
const UNDO_FOR: Duration = Duration::from_secs(8);

#[derive(Default)]
pub(crate) struct St {
    summary: Summary,
    loaded: bool,
    /// Items hidden a moment ago, with the time their undo line goes.
    just_hidden: Vec<(Item, Instant)>,
    main: String,
    hide_numbers: bool,
    dialog: Option<category::Dialog>,
}

pub(crate) struct Page {
    ui: Weak<App>,
    ctl: std::rc::Weak<Ctl>,
    st: RefCell<St>,
    expiry: Timer,
    /// Counts the previews of the rule, so that only the last one is shown.
    preview_seq: Cell<u64>,
}

thread_local! {
    static PAGE: RefCell<Option<Rc<Page>>> = const { RefCell::new(None) };
}

pub(crate) fn with_page(f: impl FnOnce(&Rc<Page>)) {
    if let Some(p) = PAGE.with(|p| p.borrow().clone()) {
        f(&p);
    }
}

/// The commands of the menu of a row, by the position `row-action` reports.
#[derive(Clone, Copy)]
enum Action {
    NotFixed,
    ShowPayments,
    ChangeCategory,
}

const ACTIONS: [Action; 3] = [Action::NotFixed, Action::ShowPayments, Action::ChangeCategory];

pub fn wire(ctl: &Rc<Ctl>, ui: &App) {
    let page = Rc::new(Page {
        ui: ui.as_weak(),
        ctl: Rc::downgrade(ctl),
        st: RefCell::new(St { main: "EUR".into(), hide_numbers: true, ..St::default() }),
        expiry: Timer::default(),
        preview_seq: Cell::new(0),
    });
    PAGE.with(|p| *p.borrow_mut() = Some(page));
    let r = ui.global::<RecurringState>();
    r.on_row_action(|key, action| {
        with_page(|p| match ACTIONS.get(action as usize) {
            Some(Action::NotFixed) => p.hide(&key, true),
            Some(Action::ShowPayments) => p.show_payments(&key),
            Some(Action::ChangeCategory) => p.open_category(&key),
            None => {}
        })
    });
    r.on_undo(|key| with_page(|p| p.hide(&key, false)));
    r.on_count_again(|key| with_page(|p| p.hide(&key, false)));
    category::wire(ui);
}

/// What the assistant is told of this page when a message is sent (`usePublishPageContext` of Recurring.tsx): the fixed costs
/// shown (the first 50), how many there are in all and the totals of the page (cents, in the filters, which hold numbers too).
pub(crate) fn page_context() -> Option<Value> {
    let mut context = None;
    with_page(|p| {
        let st = p.st.borrow();
        let summary = &st.summary;
        let rows: Vec<Value> = summary
            .items
            .iter()
            .take(50)
            .map(|i| {
                json!({
                    "name": i.name,
                    "direction": if i.incoming { "in" } else { "out" },
                    "frequency": i.frequency,
                    "typicalCents": i.typical,
                    "status": i.status,
                    "nextDate": i.next_date,
                    "category": i.category,
                    "account": i.account,
                })
            })
            .collect();
        let filters = json!({ "monthlyFixedCostsCents": summary.monthly_out, "monthlyIncomeCents": summary.monthly_in, "stillDueThisMonthCents": summary.due });
        context = Some(json!({
            "page": "recurring", "filters": filters, "selectedIds": [], "openId": null, "rows": rows, "rowsTotal": summary.items.len(),
        }));
    });
    context
}

/// The page is opened: the words of the menus, then the settings and the list.
pub fn show(ctl: &Ctl, ui: &App) {
    let state = ui.global::<RecurringState>();
    let menu = |keys: [&str; 3]| {
        let items: Vec<MenuItemData> =
            keys.iter().map(|k| MenuItemData { text: s(ctl.cat.t(k)), danger: false, disabled: false, divider: false }).collect();
        ModelRc::new(VecModel::from(items))
    };
    state.set_actions_out(menu(["recurring.notFixed", "recurring.showPayments", "recurring.changeCategory"]));
    state.set_actions_in(menu(["recurring.notFixedIncome", "recurring.showPayments", "recurring.changeCategory"]));
    state.set_loaded(false);
    state.set_hidden_open(false);
    state.set_category_open(false);
    with_page(|p| {
        {
            let mut st = p.st.borrow_mut();
            st.loaded = false;
            st.just_hidden.clear();
            st.dialog = None;
        }
        p.load();
    });
}

pub fn on_data_changed(_ctl: &Rc<Ctl>, ui: &App) {
    if ui.global::<ShellState>().get_page() == "recurring" {
        with_page(|p| p.load());
    }
}

impl Page {
    pub(crate) fn ctl(&self) -> Option<Rc<Ctl>> {
        self.ctl.upgrade()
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

    pub(crate) fn formats(&self) -> Formats {
        self.ctl().map(|c| c.fmt.borrow().clone()).unwrap_or_default()
    }

    /// The settings (main currency, hide numbers), then the list.
    pub(crate) fn load(self: &Rc<Self>) {
        self.op("settings.get", json!({}), |p, res| {
            if let Ok(v) = res {
                let mut st = p.st.borrow_mut();
                st.main = v["currency"].as_str().unwrap_or("EUR").into();
                st.hide_numbers = v["hideAccountNumbers"].as_bool().unwrap_or(true);
            }
            p.op("recurring.list", json!({}), |p, res| p.listed(res));
        });
    }

    /// The answer of an operation that returns the summary.
    fn listed(&self, res: Res) {
        match res {
            Ok(v) => {
                {
                    let mut st = self.st.borrow_mut();
                    st.summary = Summary::parse(&v);
                    st.loaded = true;
                }
                self.render();
            }
            Err(e) => self.toast_error(&e),
        }
    }

    /// Puts the totals and the lists on screen.
    fn render(&self) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let (fmt, st) = (self.formats(), self.st.borrow());
        let style = Style { cat: &ctl.cat, fmt: &fmt, main: &st.main, hide_numbers: st.hide_numbers };
        let state = ui.global::<RecurringState>();
        let r = &st.summary;
        let just_hidden: Vec<Item> = st.just_hidden.iter().map(|(i, _)| i.clone()).collect();
        state.set_per_month(s(style.money(r.monthly_out)));
        state.set_due(s(style.money(r.due)));
        state.set_due_warn(r.due > 0);
        state.set_income_per_month(s(style.money(r.monthly_in)));
        state.set_empty(st.loaded && r.items.is_empty() && just_hidden.is_empty());
        state.set_sections(ModelRc::new(VecModel::from(style.sections(&r.items, &just_hidden))));
        // An item that was just hidden has its undo line above for a few seconds: not listed here as well.
        let hidden: Vec<Item> = r.hidden.iter().filter(|i| !just_hidden.iter().any(|h| h.key == i.key)).cloned().collect();
        state.set_hidden_title(s(if hidden.is_empty() {
            String::new()
        } else {
            ctl.cat.tv("recurring.hiddenTitle", &[("count", &hidden.len().to_string())])
        }));
        state.set_hidden(ModelRc::new(VecModel::from(style.hidden_lines(&hidden))));
        state.set_loaded(st.loaded);
    }

    /// An item is not counted (`hidden`), or is counted again.
    pub(crate) fn hide(self: &Rc<Self>, key: &str, hidden: bool) {
        let item = {
            let st = self.st.borrow();
            st.summary.items.iter().chain(st.just_hidden.iter().map(|(i, _)| i)).find(|i| i.key == key).cloned()
        };
        self.op("recurring.hide", json!({ "key": key, "hidden": hidden }), move |p, res| match res {
            Ok(v) => {
                {
                    let mut st = p.st.borrow_mut();
                    match item {
                        Some(item) if hidden => {
                            st.just_hidden.retain(|(h, _)| h.key != item.key);
                            st.just_hidden.push((item, Instant::now() + UNDO_FOR));
                        }
                        Some(item) => st.just_hidden.retain(|(h, _)| h.key != item.key),
                        None => {}
                    }
                }
                p.listed(Ok(v));
                p.arm();
            }
            Err(e) => p.toast_error(&e),
        });
    }

    /// Starts the timer for the next undo line that has to go.
    fn arm(self: &Rc<Self>) {
        let next = self.st.borrow().just_hidden.iter().map(|(_, at)| *at).min();
        match next {
            Some(at) => {
                let weak = Rc::downgrade(self);
                self.expiry.start(TimerMode::SingleShot, at.saturating_duration_since(Instant::now()), move || {
                    if let Some(p) = weak.upgrade() {
                        p.expire(Instant::now());
                    }
                });
            }
            None => self.expiry.stop(),
        }
    }

    /// The undo lines whose time is up go; the others stay.
    fn expire(self: &Rc<Self>, now: Instant) {
        self.st.borrow_mut().just_hidden.retain(|(_, at)| *at > now);
        self.render();
        self.arm();
    }

    /// Transactions with the name in the search box and no other filter.
    fn show_payments(&self, key: &str) {
        let (Some(ui), name) = (self.ui.upgrade(), self.st.borrow().summary.items.iter().find(|i| i.key == key).map(|i| i.name.clone()))
        else {
            return;
        };
        let Some(name) = name else { return };
        super::transactions::with_page(|t| {
            let mut st = t.st.borrow_mut();
            st.filter = Default::default();
            st.filter.search.clone_from(&name);
        });
        ui.global::<TransactionsState>().set_search(s(&name));
        ui.global::<ShellState>().invoke_go("transactions".into());
    }
}
