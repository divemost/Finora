//! Transactions (`Transactions.tsx`): the filters, the saved searches, the table over the pages of `transactions.list`, the
//! selection and the actions on it. The dialogs (edit, split, transfers, rule, prompts) are in `transactions/dialogs.rs`.
//!
//!
//! Intentional differences from `Transactions.tsx`:
//! - The category of a row is changed through the selection bar (or the dialog), not by a select in every row: a table cell is text.
//! - "Show more" is gone: the table pages through all rows (200 at a time) and shows "…" rows while a page is on its way.
//! - Select all selects at most 5000 rows (the limit of the operations' `ids`), not "the rows loaded".
//! - The date range and the direction (in/out) of `transactions.list` are controls (the renderer's page has none); there is no
//!   amount range because the operation has no such filter.
//! - Deleting asks first and there is no Undo: the core has no operation that restores deleted rows.
//! - Account numbers and card numbers in texts are masked as in the renderer while "hide numbers" is on, but there is no
//!   hold-to-reveal eye, and the fields of the dialog show the real text.
//! - Extra: "Create rule…" from a row (with `rules.preview`), the row menu and keyboard model of the DataTable.
mod dialogs;
mod filter;
mod rows;
mod source;
#[cfg(test)]
mod tests;

use crate::app::{s, Ctl};
use crate::format::{month_label, Formats};
use crate::view::Res;
use crate::{App, MenuItemData, Rules, ShellState, TableColumn, TransactionsState};
use filter::{CategoryFilter, Direction, Filter};
use kb_i18n::Catalog;
use kb_ui::amount::AmountFormat;
use kb_ui::paged::{PagedModel, PAGE_SIZE};
use kb_ui::table::{column_widths, ColumnWidth, Gesture, Selection};
use rows::{PageData, Style, Tx};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use source::Source;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// The most rows one action takes (`ids.max(5000)` of the operations).
const MAX_IDS: usize = 5000;
/// The columns of the CSV, by the keys of `export.col.*` (`csvLabels` of lib/export.ts).
const EXPORT_COLUMNS: [&str; 10] =
    ["date", "account", "counterparty", "iban", "description", "communication", "category", "amount", "currency", "notes"];
/// Months of the month filter.
const MONTHS: usize = 24;
/// The most rows (and selected ids) the assistant is told of (`MAX_CONTEXT_ROWS`).
const MAX_CONTEXT_ROWS: usize = 50;

#[derive(Debug, Clone)]
pub(crate) struct Account {
    pub id: i64,
    pub name: String,
    pub archived: bool,
}

/// What another page wants of this one when it sends the person here (`open_with`): applied once the lookups are read.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Intent {
    /// The transactions of this account (archived or not) and nothing else.
    Account(i64),
    /// The dialog for a new transaction, in this account.
    NewIn(i64),
}

/// Opens the Transactions page with `intent` applied.
pub(crate) fn open_with(ctl: &Ctl, intent: Intent) {
    with_page(|p| p.st.borrow_mut().intent = Some(intent));
    ctl.go("transactions");
}

#[derive(Debug, Clone)]
pub(crate) struct Category {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub archived: bool,
}

/// What the page knows besides its rows.
#[derive(Default)]
pub(crate) struct St {
    pub filter: Filter,
    /// Every account, the active ones first, then the archived.
    pub accounts: Vec<Account>,
    pub intent: Option<Intent>,
    /// The lookups were read again once because the account of `Intent::NewIn` was not in them.
    pub intent_retried: bool,
    /// No account holds data yet: the next transaction added by hand is the first.
    pub book_empty: bool,
    pub categories: Vec<Category>,
    pub saved: Vec<(String, Value)>,
    pub main: String,
    pub hide_numbers: bool,
    pub selection: Selection,
    pub rev: i32,
    pub month_keys: Vec<String>,
    pub filter_cats: Vec<CategoryFilter>,
    pub bar_cats: Vec<i64>,
    pub loaded: bool,
    pub totals_count: usize,
    pub suggest: Option<(String, i64, String)>,
    pub dialogs: dialogs::Dialogs,
}

pub(crate) struct Page {
    pub ui: Weak<App>,
    pub ctl: std::rc::Weak<Ctl>,
    pub st: RefCell<St>,
    pub source: Source,
    pub debounce: Timer,
    pub generation: Cell<u64>,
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
    let style = Rc::new(Style { fmt: Formats::default(), cat: ctl.cat.clone(), hide_numbers: true });
    let source = Source::new(style);
    let model = Rc::new(PagedModel::new(source.clone()));
    source.set_model(&model);
    ui.global::<TransactionsState>().set_rows(model.to_model_rc());
    let page = Rc::new(Page {
        ui: ui.as_weak(),
        ctl: Rc::downgrade(ctl),
        st: RefCell::new(St { main: "EUR".into(), hide_numbers: true, ..St::default() }),
        source: source.clone(),
        debounce: Timer::default(),
        generation: Cell::new(0),
    });
    let weak = Rc::downgrade(&page);
    source.set_request(move |number, generation| {
        let Some(p) = weak.upgrade() else { return };
        let input = p.st.borrow().filter.list_input(PAGE_SIZE, number * PAGE_SIZE);
        p.op("transactions.list", input, move |p, res| p.arrived(generation, number, res));
    });
    PAGE.with(|p| *p.borrow_mut() = Some(page));
    wire_callbacks(ui);
    dialogs::wire(ui);
}

fn wire_callbacks(ui: &App) {
    let t = ui.global::<TransactionsState>();
    t.on_layout_requested(|w| {
        with_page(|p| {
            if let (Some(ui), Some(ctl)) = (p.ui.upgrade(), p.ctl.upgrade()) {
                let c = |k: &str| ctl.cat.t(k);
                let specs = [
                    (c("transactions.date"), ColumnWidth::Fixed(112.0), false),
                    (c("transactions.description"), ColumnWidth::Flex { weight: 2.0, min: 160.0 }, false),
                    (c("transactions.category"), ColumnWidth::Fixed(176.0), false),
                    (c("transactions.amount"), ColumnWidth::Fixed(128.0), true),
                ];
                let widths = column_widths(&specs.iter().map(|c| c.1).collect::<Vec<_>>(), w);
                let columns: Vec<TableColumn> = specs
                    .into_iter()
                    .zip(widths)
                    .map(|((title, _, numeric), width)| TableColumn { title: title.into(), width, numeric })
                    .collect();
                ui.global::<TransactionsState>().set_columns(ModelRc::new(VecModel::from(columns)));
            }
        })
    });
    t.on_is_selected(|row| {
        let mut yes = false;
        with_page(|p| yes = p.st.borrow().selection.contains(row as usize));
        yes
    });
    t.on_select(|row, shift, toggle| with_page(|p| p.select(row as usize, Gesture::from_modifiers(shift, toggle))));
    t.on_select_all(|on| with_page(|p| p.select_all(on)));
    t.on_activated(|row| with_page(|p| p.open_row(row as usize)));
    t.on_row_action(|_, action| with_page(|p| p.row_action(action)));
    t.on_search_edited(|text| {
        with_page(|p| {
            p.st.borrow_mut().filter.search = text.to_string();
            let weak = Rc::downgrade(p);
            p.debounce.start(TimerMode::SingleShot, Duration::from_millis(250), move || {
                if let Some(p) = weak.upgrade() {
                    p.filter_changed();
                }
            });
        })
    });
    t.on_account_picked(|i| {
        with_page(|p| {
            p.st.borrow_mut().filter.account = (i > 0).then(|| p.st.borrow().accounts.get(i as usize - 1).map(|a| a.id)).flatten();
            p.filter_changed();
        })
    });
    t.on_category_picked(|i| {
        with_page(|p| {
            let c = p.st.borrow().filter_cats.get(i as usize).copied().unwrap_or_default();
            p.st.borrow_mut().filter.category = c;
            p.filter_changed();
        })
    });
    t.on_month_picked(|i| {
        with_page(|p| {
            let m = (i > 0).then(|| p.st.borrow().month_keys.get(i as usize - 1).cloned()).flatten();
            p.st.borrow_mut().filter.month = m;
            p.filter_changed();
        })
    });
    t.on_direction_picked(|i| {
        with_page(|p| {
            p.st.borrow_mut().filter.direction = match i {
                1 => Some(Direction::In),
                2 => Some(Direction::Out),
                _ => None,
            };
            p.filter_changed();
        })
    });
    t.on_from_changed(|iso, ok| {
        if ok {
            with_page(|p| {
                p.st.borrow_mut().filter.from = (!iso.is_empty()).then(|| iso.to_string());
                p.filter_changed();
            })
        }
    });
    t.on_to_changed(|iso, ok| {
        if ok {
            with_page(|p| {
                p.st.borrow_mut().filter.to = (!iso.is_empty()).then(|| iso.to_string());
                p.filter_changed();
            })
        }
    });
    t.on_clear_filters(|| {
        with_page(|p| {
            p.st.borrow_mut().filter = Filter::default();
            p.show_filter(true);
            p.filter_changed();
        })
    });
    t.on_saved_picked(|i| {
        with_page(|p| {
            let saved = p.st.borrow().saved.get(i as usize).map(|(_, f)| Filter::from_saved(f));
            if let Some(f) = saved {
                p.st.borrow_mut().filter = f;
                p.show_filter(true);
                p.filter_changed();
            }
        })
    });
    t.on_save_search(|| with_page(|p| p.ask_name("search")));
    t.on_delete_search(|| {
        with_page(|p| {
            let name = p.current_search().map(|i| p.st.borrow().saved[i].0.clone());
            if let Some(name) = name {
                p.op("searches.delete", json!({ "name": name }), |p, res| p.saved_back(res));
            }
        })
    });
    t.on_bulk_category(|i| with_page(|p| p.bulk_category(i as usize)));
    t.on_bulk_rename(|| with_page(|p| p.ask_name("rename")));
    t.on_bulk_pair(|| with_page(|p| p.bulk_pair()));
    t.on_bulk_delete(|| with_page(|p| p.ask_delete()));
    t.on_suggest_dismiss(|| {
        with_page(|p| {
            p.st.borrow_mut().suggest = None;
            p.show_suggest();
        })
    });
    t.on_suggest_create(|| with_page(|p| p.create_suggested_rule()));
    t.on_add_clicked(|| with_page(|p| p.add_clicked()));
    t.on_transfers_clicked(|| with_page(|p| p.open_transfers()));
    t.on_export_clicked(|| with_page(|p| p.export_csv()));
}

/// The page is opened: the words, then the accounts, the categories and the settings, then the rows.
pub fn show(ctl: &Ctl, ui: &App) {
    let rules = ui.global::<Rules>();
    {
        let f = ctl.fmt.borrow();
        rules.set_amount_decimal(s(&f.decimal));
        rules.set_amount_group(s(&f.group));
        rules.set_date_pattern(s(&f.date));
    }
    with_page(|p| {
        let state = ui.global::<TransactionsState>();
        state.set_table_label(s(ctl.cat.t("transactions.title")));
        let words = [ctl.cat.t("native.tx.allTypes"), ctl.cat.t("transactions.in"), ctl.cat.t("transactions.out")];
        state.set_directions(strings(words));
        let today = ctl.cfg.today;
        state.set_example_date(s(format!("{:04}-{:02}-{:02}", today.0, today.1, 1)));
        p.st.borrow_mut().selection.clear();
        p.refresh_lookups();
    });
}

pub fn on_data_changed(_ctl: &Rc<Ctl>, ui: &App) {
    if ui.global::<ShellState>().get_page() == "transactions" {
        with_page(|p| {
            p.st.borrow_mut().selection.clear();
            p.refresh_lookups();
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
        let fmt = self.ctl().map(|c| c.fmt.borrow().clone()).unwrap_or_default();
        AmountFormat::from_strs(&fmt.decimal, &fmt.group)
    }

    pub(crate) fn formats(&self) -> Formats {
        self.ctl().map(|c| c.fmt.borrow().clone()).unwrap_or_default()
    }

    /// Accounts, categories and settings (in that order), then the rows.
    fn refresh_lookups(self: &Rc<Self>) {
        self.op("accounts.list", json!({}), |p, res| {
            p.st.borrow_mut().book_empty = crate::pages::start::book_is_empty(&res);
            match res {
                Ok(v) => {
                    let mut accounts: Vec<Account> = v
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|a| {
                            Some(Account { id: a["id"].as_i64()?, name: a["name"].as_str()?.into(), archived: a["archived"] == true })
                        })
                        .collect();
                    accounts.sort_by_key(|a| a.archived);
                    p.st.borrow_mut().accounts = accounts;
                }
                Err(e) => p.toast_error(&e),
            }
            p.op("categories.list", json!({}), |p, res| {
                match res {
                    Ok(v) => {
                        p.st.borrow_mut().categories = v
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|c| {
                                Some(Category {
                                    id: c["id"].as_i64()?,
                                    name: c["name"].as_str()?.into(),
                                    kind: c["kind"].as_str()?.into(),
                                    archived: c["archived"] == true,
                                })
                            })
                            .collect();
                    }
                    Err(e) => p.toast_error(&e),
                }
                p.op("settings.get", json!({}), |p, res| {
                    if let Ok(v) = res {
                        let mut st = p.st.borrow_mut();
                        st.main = v["currency"].as_str().unwrap_or("EUR").into();
                        st.hide_numbers = v["hideAccountNumbers"].as_bool().unwrap_or(true);
                        st.saved = saved_list(&v["savedSearches"]);
                    }
                    p.lookups_ready();
                });
            });
        });
    }

    fn lookups_ready(self: &Rc<Self>) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        // A new transaction is never opened in another account than the one asked for: when it is not known yet (it was just
        // made), the lookups are read once more, and when it still is not, the request is dropped.
        let missing = {
            let st = self.st.borrow();
            matches!(st.intent, Some(Intent::NewIn(id)) if !st.accounts.iter().any(|a| a.id == id && !a.archived))
        };
        if missing && !std::mem::replace(&mut self.st.borrow_mut().intent_retried, true) {
            return self.refresh_lookups();
        }
        self.st.borrow_mut().intent_retried = false;
        let (hide, fmt) = (self.st.borrow().hide_numbers, ctl.fmt.borrow().clone());
        self.source.set_style(Rc::new(Style { fmt, cat: ctl.cat.clone(), hide_numbers: hide }));
        let state = ui.global::<TransactionsState>();
        {
            let st = self.st.borrow();
            let mut names = vec![ctl.cat.t("transactions.allAccounts")];
            let tag = ctl.cat.t("native.budgets.archivedTag");
            names.extend(st.accounts.iter().map(|a| if a.archived { format!("{} ({tag})", a.name) } else { a.name.clone() }));
            state.set_accounts(strings(names));
            // With no active account the button opens the account form first.
            state.set_can_add(true);
            state.set_can_transfers(st.accounts.iter().filter(|a| !a.archived).count() > 1);
        }
        {
            let mut st = self.st.borrow_mut();
            let mut names = vec![ctl.cat.t("transactions.allCategories"), ctl.cat.t("transactions.uncategorized")];
            let mut keys = vec![CategoryFilter::All, CategoryFilter::None];
            for c in ordered(&st.categories).filter(|c| !c.archived) {
                names.push(c.name.clone());
                keys.push(CategoryFilter::Id(c.id));
            }
            st.filter_cats = keys;
            state.set_categories(strings(names));
            let mut bar = vec![ctl.cat.t("transactions.uncategorized")];
            st.bar_cats = ordered(&st.categories).filter(|c| !c.archived).map(|c| c.id).collect();
            bar.extend(ordered(&st.categories).filter(|c| !c.archived).map(|c| c.name.clone()));
            state.set_bar_categories(strings(bar));
            // The 24 latest months, and the month of a saved search when it is older.
            let today = ctl.cfg.today;
            let mut keys: Vec<String> = (0..MONTHS as i32)
                .map(|i| {
                    let n = today.0 * 12 + today.1 as i32 - 1 - i;
                    format!("{:04}-{:02}", n.div_euclid(12), n.rem_euclid(12) + 1)
                })
                .collect();
            if let Some(m) = st.filter.month.clone().filter(|m| !keys.contains(m)) {
                keys.push(m);
            }
            let mut names = vec![ctl.cat.t("transactions.allDates")];
            names.extend(keys.iter().map(|k| match (k[..4].parse::<i32>(), k[5..].parse::<u32>()) {
                (Ok(y), Ok(m)) => month_label(y, m),
                _ => k.clone(),
            }));
            st.month_keys = keys;
            state.set_months(strings(names));
        }
        let intent = self.st.borrow_mut().intent.take();
        if let Some(Intent::Account(id)) = intent {
            self.st.borrow_mut().filter = Filter { account: Some(id), ..Filter::default() };
        }
        self.show_filter(false);
        self.reload();
        if let Some(Intent::NewIn(id)) = intent {
            self.open_new_in(id);
        }
    }

    /// The controls show the filter (`fill`: also the texts, for a filter that was not typed).
    pub(crate) fn show_filter(&self, fill: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let state = ui.global::<TransactionsState>();
        let st = self.st.borrow();
        let f = &st.filter;
        state.set_account_index(f.account.and_then(|id| st.accounts.iter().position(|a| a.id == id)).map_or(0, |i| i as i32 + 1));
        state.set_category_index(st.filter_cats.iter().position(|c| *c == f.category).unwrap_or(0) as i32);
        state.set_month_index(f.month.as_ref().and_then(|m| st.month_keys.iter().position(|k| k == m)).map_or(0, |i| i as i32 + 1));
        state.set_direction_index(match f.direction {
            None => 0,
            Some(Direction::In) => 1,
            Some(Direction::Out) => 2,
        });
        if fill {
            state.set_search(s(f.search.clone()));
            state.set_date_from(s(f.from.clone().unwrap_or_default()));
            state.set_date_to(s(f.to.clone().unwrap_or_default()));
        }
        let current = st.saved.iter().position(|(_, v)| *v == Value::Object(f.active()));
        let names: Vec<String> = st.saved.iter().map(|(n, _)| n.clone()).collect();
        state.set_saved(strings(names));
        state.set_saved_index(current.map_or(-1, |i| i as i32));
        state.set_has_current_search(current.is_some());
        state.set_can_save_search(current.is_none() && !f.is_empty());
        state.set_filter_active(!f.is_empty());
    }

    /// Export CSV: `export.csv` with the filter on screen (`exportTransactions` of lib/export.ts). The person picks the file in the
    /// save dialog; cancelling it is told too, so that the click is not left without an answer.
    fn export_csv(&self) {
        let (Some(ctl), Some(ui)) = (self.ctl(), self.ui.upgrade()) else { return };
        let name = match self.current_search() {
            Some(i) => self.st.borrow().saved[i].0.clone(),
            None => format!("{:04}-{:02}-{:02}", ctl.cfg.today.0, ctl.cfg.today.1, ctl.cfg.today.2),
        };
        let labels: Vec<String> = EXPORT_COLUMNS.iter().map(|k| ctl.cat.t(&format!("export.col.{k}"))).collect();
        let input = json!({ "filter": self.st.borrow().filter.active(), "labels": labels, "defaultName": format!("Finora {name}.csv") });
        ui.global::<TransactionsState>().set_exporting(true);
        self.op("export.csv", input, |p, res| {
            let (Some(ctl), Some(ui)) = (p.ctl(), p.ui.upgrade()) else { return };
            ui.global::<TransactionsState>().set_exporting(false);
            match res {
                Ok(v) if v["file"].is_string() => ctl.toast("info", ctl.cat.tn("export.saved", v["rows"].as_i64(), &[])),
                Ok(_) => ctl.toast("info", ctl.cat.t("native.tx.exportCancelled")),
                Err(e) => p.toast_error(&e),
            }
        });
    }

    pub(crate) fn current_search(&self) -> Option<usize> {
        let st = self.st.borrow();
        st.saved.iter().position(|(_, v)| *v == Value::Object(st.filter.active()))
    }

    pub(crate) fn saved_back(self: &Rc<Self>, res: Res) {
        match res {
            Ok(v) => {
                self.st.borrow_mut().saved = saved_list(&v);
                self.show_filter(false);
            }
            Err(e) => self.toast_error(&e),
        }
    }

    pub(crate) fn filter_changed(self: &Rc<Self>) {
        self.st.borrow_mut().selection.clear();
        self.show_filter(false);
        self.selection_changed();
        self.reload();
    }

    /// Asks for the first page again (the totals come with it); the rows stay until it is here.
    pub(crate) fn reload(self: &Rc<Self>) {
        self.generation.set(self.source.restart());
    }

    fn arrived(self: &Rc<Self>, generation: u64, number: usize, res: Res) {
        let data = res.and_then(|v| PageData::from_json(&v).ok_or_else(kb_service::AppError::failed));
        match data {
            Ok(data) => {
                if let Some(t) = self.source.arrived(generation, number, data) {
                    self.show_totals(t);
                }
            }
            Err(e) => {
                self.source.failed(generation, number);
                self.toast_error(&e);
            }
        }
    }

    fn show_totals(&self, t: source::Totals) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let state = ui.global::<TransactionsState>();
        let mut st = self.st.borrow_mut();
        st.loaded = true;
        st.totals_count = t.count;
        let filtered = !st.filter.is_empty();
        let fmt = ctl.fmt.borrow();
        let summary = if t.count > 0 {
            format!(
                "{} · {} {} · {} {}",
                ctl.cat.tn("transactions.count", Some(t.count as i64), &[]),
                ctl.cat.t("transactions.in"),
                fmt.money(t.in_cents, &st.main),
                ctl.cat.t("transactions.out"),
                fmt.money(t.out_cents, &st.main)
            )
        } else {
            String::new()
        };
        state.set_summary(s(summary));
        state.set_loaded(true);
        state.set_empty_book(t.count == 0 && !filtered);
        state.set_empty_text(s(if t.count == 0 && filtered { ctl.cat.t("transactions.noMatch") } else { String::new() }));
        // A selection may reach past the end now.
        let rows: Vec<usize> = st.selection.rows().filter(|r| *r >= t.count).collect();
        if !rows.is_empty() {
            st.selection.clear();
        }
        drop(st);
        self.selection_changed();
    }

    // ---- selection ----

    fn select(&self, row: usize, gesture: Gesture) {
        self.st.borrow_mut().selection.apply(row, gesture);
        self.selection_changed();
    }

    fn select_all(&self, on: bool) {
        let total = self.source.total();
        let mut st = self.st.borrow_mut();
        if on {
            st.selection.select_all(total.min(MAX_IDS));
        } else {
            st.selection.clear();
        }
        drop(st);
        self.selection_changed();
    }

    /// The bar, the counts and the rows' marks follow the selection.
    pub(crate) fn selection_changed(&self) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let state = ui.global::<TransactionsState>();
        let mut st = self.st.borrow_mut();
        st.rev += 1;
        let count = st.selection.count();
        state.set_selection_rev(st.rev);
        state.set_selected_count(count as i32);
        state.set_selected_text(s(ctl.cat.tn("transactions.selected", Some(count as i64), &[])));
        let rows: Vec<usize> = st.selection.rows().take(3).collect();
        let pairable = rows.len() == 2 && {
            match (self.source.tx_at(rows[0]), self.source.tx_at(rows[1])) {
                (Some(a), Some(b)) => pairable(&a, &b),
                _ => false,
            }
        };
        state.set_can_pair(pairable);
        let actions = [
            ctl.cat.t("native.tx.actionEdit"),
            ctl.cat.t("transactions.rename"),
            ctl.cat.t("native.tx.actionRule"),
            ctl.cat.t("transactions.delete"),
        ];
        let items: Vec<MenuItemData> = actions
            .into_iter()
            .enumerate()
            .map(|(i, text)| MenuItemData { text: text.into(), danger: i == 3, disabled: false, divider: i == 3 })
            .collect();
        state.set_row_actions(ModelRc::new(VecModel::from(items)));
        // The model has to draw the marks again.
        state.set_selection_rev(st.rev);
    }

    /// The selected transactions; `None` while their pages are on the way (`again` runs when they are here), or when there are
    /// too many for one action.
    pub(crate) fn selected(self: &Rc<Self>, again: impl Fn(&Rc<Page>) + 'static) -> Option<Vec<Tx>> {
        let rows: Vec<usize> = self.st.borrow().selection.rows().collect();
        if rows.len() > MAX_IDS {
            if let Some(ctl) = self.ctl() {
                ctl.toast("error", ctl.cat.tn("native.tx.tooMany", Some(MAX_IDS as i64), &[]));
            }
            return None;
        }
        self.source.txs(&rows, move || with_page(|p| again(p)))
    }

    fn open_row(self: &Rc<Self>, row: usize) {
        if let Some(tx) = self.source.tx_at(row) {
            self.open_edit(Some(tx));
        }
    }

    /// The row menu: Edit, Rename, Create rule, Delete.
    fn row_action(self: &Rc<Self>, action: i32) {
        match action {
            0 => {
                let Some(txs) = self.selected(|p| p.row_action(0)) else { return };
                if let Some(tx) = txs.into_iter().next() {
                    self.open_edit(Some(tx));
                }
            }
            1 => self.ask_name("rename"),
            2 => {
                let Some(txs) = self.selected(|p| p.row_action(2)) else { return };
                if let Some(tx) = txs.into_iter().next() {
                    self.open_rule(&tx);
                }
            }
            _ => self.ask_delete(),
        }
    }

    pub(crate) fn clear_selection_and_reload(self: &Rc<Self>) {
        self.st.borrow_mut().selection.clear();
        self.selection_changed();
        self.reload();
    }

    fn bulk_category(self: &Rc<Self>, index: usize) {
        let Some(txs) = self.selected(move |p| p.bulk_category(index)) else { return };
        let category = if index == 0 { None } else { self.st.borrow().bar_cats.get(index - 1).copied() };
        if index > 0 && category.is_none() {
            return;
        }
        let ids: Vec<i64> = txs.iter().map(|t| t.id).collect();
        // One row with a counterparty: the page offers a rule for it afterwards (the renderer does it for its row's select).
        let suggest = match (&txs[..], category) {
            ([tx], Some(id)) => tx
                .counterparty_name
                .clone()
                .filter(|n| !n.is_empty())
                .and_then(|name| self.st.borrow().categories.iter().find(|c| c.id == id).map(|c| (name, id, c.name.clone()))),
            _ => None,
        };
        self.op("transactions.categorize", json!({ "ids": ids, "categoryId": category }), move |p, res| match res {
            Ok(_) => {
                p.st.borrow_mut().suggest = suggest;
                p.show_suggest();
                p.clear_selection_and_reload();
            }
            Err(e) => p.toast_error(&e),
        });
    }

    pub(crate) fn show_suggest(&self) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let st = self.st.borrow();
        let hide = st.hide_numbers;
        let text = st.suggest.as_ref().map(|(pattern, _, category)| {
            let name = if hide { kb_rules::mask::mask_numbers(pattern) } else { pattern.clone() };
            ctl.cat.tv("transactions.ruleSuggest", &[("name", &name), ("category", category)])
        });
        ui.global::<TransactionsState>().set_suggest_text(s(text.unwrap_or_default()));
    }

    fn create_suggested_rule(self: &Rc<Self>) {
        let Some((pattern, category, _)) = self.st.borrow().suggest.clone() else { return };
        let input = json!({ "field": "counterparty", "pattern": pattern, "categoryId": category, "applyToExisting": true });
        self.op("rules.create", input, |p, res| match res {
            Ok(v) => {
                let applied = v["applied"].as_i64().unwrap_or(0);
                if let Some(cat) = p.cat() {
                    p.toast_ok(cat.tn("transactions.ruleCreated", Some(applied), &[]));
                }
                p.st.borrow_mut().suggest = None;
                p.show_suggest();
                p.reload();
            }
            Err(e) => p.toast_error(&e),
        });
    }

    fn bulk_pair(self: &Rc<Self>) {
        let Some(txs) = self.selected(|p| p.bulk_pair()) else { return };
        let [a, b] = &txs[..] else { return };
        let (out, inn) = if a.amount_cents < 0 { (a, b) } else { (b, a) };
        let input = json!({ "pairs": [{ "outId": out.id, "inId": inn.id }] });
        self.op("transfers.pair", input, |p, res| match res {
            Ok(_) => p.clear_selection_and_reload(),
            Err(e) => p.toast_error(&e),
        });
    }
}

/// Exactly two rows, money out of one account and into another (the same amount, or any amount in another currency): one
/// transfer.
/// What the assistant is told of this page when a message is sent (`usePublishPageContext` of Transactions.tsx): the filter, the
/// selected transactions and the rows on screen (the first 50), by what the page holds of them.
pub(crate) fn page_context() -> Option<Value> {
    let mut context = None;
    with_page(|p| {
        let st = p.st.borrow();
        let account = |id: i64| st.accounts.iter().find(|a| a.id == id).map(|a| a.name.clone());
        let rows: Vec<Value> = (0..p.source.total().min(MAX_CONTEXT_ROWS))
            .filter_map(|row| p.source.tx_at(row))
            .map(|t| {
                json!({
                    "id": t.id,
                    "date": t.booking_date,
                    "amountCents": t.amount_cents,
                    "currency": t.currency,
                    "payee": t.counterparty_name,
                    "description": t.description,
                    "category": t.category_name,
                    "account": account(t.account_id),
                })
            })
            .collect();
        let selected: Vec<i64> = st.selection.rows().filter_map(|row| p.source.tx_at(row)).map(|t| t.id).collect();
        context = Some(json!({
            "page": "transactions",
            "filters": st.filter.active(),
            "selectedIds": selected,
            "openId": st.dialogs.open_id(),
            "rows": rows,
        }));
    });
    context
}

pub(crate) fn pairable(a: &Tx, b: &Tx) -> bool {
    a.account_id != b.account_id
        && a.transfer_account.is_none()
        && b.transfer_account.is_none()
        && a.amount_cents.signum() == -b.amount_cents.signum()
        && (a.currency != b.currency || a.amount_cents == -b.amount_cents)
}

/// The categories in the order of the renderer's lists: spending, income, transfers.
pub(crate) fn ordered(categories: &[Category]) -> impl Iterator<Item = &Category> {
    ["expense", "income", "transfer"].into_iter().flat_map(move |kind| categories.iter().filter(move |c| c.kind == kind))
}

fn saved_list(v: &Value) -> Vec<(String, Value)> {
    v.as_array().into_iter().flatten().filter_map(|x| Some((x["name"].as_str()?.to_owned(), x["filter"].clone()))).collect()
}

#[cfg(test)]
mod unit {
    use super::*;

    fn tx(id: i64, account: i64, cents: i64, currency: &str) -> Tx {
        Tx {
            id,
            account_id: account,
            booking_date: "2026-11-01".into(),
            amount_cents: cents,
            currency: currency.into(),
            description: "x".into(),
            counterparty_name: None,
            counterparty_iban: None,
            communication: None,
            category_id: None,
            category_name: None,
            notes: None,
            transfer_account: None,
            split_count: 0,
        }
    }

    #[test]
    fn transfers_pair_money_out_with_money_in_elsewhere() {
        assert!(pairable(&tx(1, 1, -5000, "EUR"), &tx(2, 2, 5000, "EUR")));
        assert!(!pairable(&tx(1, 1, -5000, "EUR"), &tx(2, 1, 5000, "EUR")), "the same account");
        assert!(!pairable(&tx(1, 1, -5000, "EUR"), &tx(2, 2, 4000, "EUR")), "other amount, same currency");
        assert!(pairable(&tx(1, 1, -5000, "EUR"), &tx(2, 2, 5400, "USD")), "other currency");
        assert!(!pairable(&tx(1, 1, -5000, "EUR"), &tx(2, 2, -5000, "EUR")), "both out");
    }
}
