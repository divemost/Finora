//! Import (`Import.tsx`, `import-parts/`): choose a CSV or XML (CAMT) file, review its rows in the table (filters, include and skip,
//! fix a date, amount or category, the columns of the file), commit, and the list of earlier imports with Undo. The dialogs (row,
//! columns, undo) are in `import/dialogs.rs`, the reading of the open import in `import/preview.rs`.
//!
//! The renderer's page reads the chosen file in the page and sends it to `import.analyze`; this page does the same: the file comes
//! from the Desktop's open dialog (on a worker thread), is read with the same size limits (10 MB CSV, 20 MB XML) and sniffed by its
//! first bytes like `fileKindOf`.
//!
//! Intentional differences from `Import.tsx`:
//! - No drop of files onto the page: Slint 1.19 (core and winit backend) delivers no file-drop events, so the drop zone is a card
//!   with a "Choose a file" button.
//! - A PDF statement has its own button ("Choose a PDF statement…"): the file is read like the others (20 MB limit) and sent to
//!   `import.analyzePdf`, which reads it in the reader process; the page shows "Reading the PDF… page n of m" from the
//!   `import.pdfProgress` events with a Cancel button (`import.pdfCancel`), then the same review as a CSV file. A PDF chosen with the
//!   other button is read the same way (the kind comes from the first bytes). "Flip signs" is the toggle of the columns dialog.
//! - The assistant's check and consent (`import.assist*`, batch B8) are not ported: their buttons are shown disabled with the "not
//!   available in this version yet" text, in the places that batch plugs in.
//! - Rows cannot be tinted (a table cell is text): a problem row starts its status with "⚠", the status column holds the issues, and
//!   the line under the table spells out the focused row (all issues, the transaction a duplicate matches, the account number).
//! - The include box of a row is the table's selection box (Space or a click on the box flips it); the header box includes the rows
//!   shown that are not ready, duplicates and problems excepted, or skips all of them. The category is chosen in the row dialog, which
//!   also fixes the date and the amount of any row (not only the unreadable ones); open it with Enter, a double click or the row menu.
//! - "Show more" is gone: the table is virtualised over all rows of the filter.
//! - Undo from the result banner asks first, like the list of earlier imports.
//! - The balance check after a commit is shown as text; entering a bank balance to compare with is left to the Accounts page.
//!   "Add account" (no account yet) opens the shared account form and picks the new account.
//! - Account numbers in descriptions are masked while "hide numbers" is on, without the hold-to-reveal eye.
mod dialogs;
mod preview;
#[cfg(test)]
mod tests;

use crate::app::{s, Ctl};
use crate::pages::accounts::form::FormRequest;
use crate::pages::start;
use crate::pages::transactions::{ordered, strings, Category};
use crate::view::Res;
use crate::{App, BatchItem, ImportState, MenuItemData, Rules, ShellState, TableColumn};
use kb_i18n::Catalog;
use kb_service::{AppService, Desktop};
use kb_ui::amount::AmountFormat;
use kb_ui::table::{column_widths, ColumnWidth};
use preview::{Filter, Preview, Style};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::cell::RefCell;
use std::io::Read;
use std::rc::Rc;
use std::sync::Arc;

/// The most rows one `import.updateRows` takes.
const MAX_CHANGES: usize = 5000;
const CSV_LIMIT: u64 = 10 * 1024 * 1024;
const OTHER_LIMIT: u64 = 20 * 1024 * 1024;
/// The first bytes that decide PDF, XML or text (`SNIFF_BYTES`).
const SNIFF: usize = 512;

/// One earlier import of `import.batches`.
#[derive(Debug, Clone)]
pub(crate) struct Batch {
    id: i64,
    file_name: String,
    account_name: String,
    remaining: i64,
    committed_at: String,
}

/// What the last commit did.
#[derive(Debug, Clone)]
pub(crate) struct Done {
    batch_id: i64,
    imported: i64,
    remaining: i64,
    currency: String,
    result: Value,
    /// The first import into a book with no data: the result is the "Your overview is ready" card.
    first: bool,
    account: String,
}

#[derive(Default)]
pub(crate) struct St {
    pub accounts: Vec<(i64, String)>,
    pub categories: Vec<Category>,
    pub hide_numbers: bool,
    pub batches: Vec<Batch>,
    pub preview: Option<Preview>,
    pub filter_list: Vec<Filter>,
    pub filter: Option<Filter>,
    pub visible: Vec<usize>,
    pub done: Option<Done>,
    pub undo: Option<(i64, i64)>,
    /// No account holds data yet (read with the accounts).
    pub book_empty: bool,
    /// An account to pick as soon as the list has it (the one just added).
    pub select: Option<i64>,
    pub rev: i32,
    pub dialogs: dialogs::Dialogs,
}

pub(crate) struct Page {
    pub ui: Weak<App>,
    pub ctl: std::rc::Weak<Ctl>,
    pub st: RefCell<St>,
    pub desktop: RefCell<Arc<dyn Desktop>>,
}

thread_local! {
    static PAGE: RefCell<Option<Rc<Page>>> = const { RefCell::new(None) };
}

pub(crate) fn with_page(f: impl FnOnce(&Rc<Page>)) {
    if let Some(p) = PAGE.with(|p| p.borrow().clone()) {
        f(&p);
    }
}

/// Whether an import is the "Your overview is ready" moment: the first of a book, and it brought something in.
fn ready_moment(first_of_the_book: bool, imported: i64) -> bool {
    first_of_the_book && imported > 0
}

/// Picks `id` in the account selector once the list has it, and reads the list again.
pub(crate) fn select_account(id: i64) {
    with_page(|p| {
        p.st.borrow_mut().select = Some(id);
        p.refresh();
    });
}

pub fn wire(ctl: &Rc<Ctl>, ui: &App) {
    let page = Rc::new(Page {
        ui: ui.as_weak(),
        ctl: Rc::downgrade(ctl),
        st: RefCell::new(St { hide_numbers: true, ..St::default() }),
        desktop: RefCell::new(Arc::new(crate::desktop::SystemDesktop::new())),
    });
    PAGE.with(|p| *p.borrow_mut() = Some(page));
    wire_callbacks(ui);
    dialogs::wire(ui);
}

fn wire_callbacks(ui: &App) {
    let t = ui.global::<ImportState>();
    t.on_choose_clicked(|| with_page(|p| p.choose(false)));
    t.on_choose_pdf_clicked(|| with_page(|p| p.choose(true)));
    t.on_pdf_cancel_clicked(|| with_page(|p| p.cancel_pdf()));
    t.on_add_account_clicked(|| with_page(|p| p.add_account()));
    t.on_done_view(|| with_page(|p| p.go("transactions")));
    t.on_done_show(|| {
        with_page(|p| {
            let month = p.st.borrow().done.as_ref().and_then(|d| d.result["lastDate"].as_str().and_then(start::month_of));
            if let Some(ctl) = p.ctl() {
                ctl.show_month(month);
            }
        })
    });
    t.on_done_undo(|| {
        with_page(|p| {
            let done = p.st.borrow().done.clone();
            if let Some(d) = done {
                p.ask_undo(d.batch_id, d.remaining);
            }
        })
    });
    t.on_batch_undo(|i| {
        with_page(|p| {
            let batch = p.st.borrow().batches.get(i as usize).cloned();
            if let Some(b) = batch {
                p.ask_undo(b.id, b.remaining);
            }
        })
    });
    t.on_undo_confirmed(|| with_page(|p| p.undo_confirmed()));
    t.on_undo_cancelled(|| with_page(|p| p.close_undo()));
    t.on_cancel_clicked(|| with_page(|p| p.discard()));
    t.on_commit_clicked(|| with_page(|p| p.commit()));
    t.on_filter_picked(|i| {
        with_page(|p| {
            let filter = p.st.borrow().filter_list.get(i as usize).copied();
            p.st.borrow_mut().filter = filter;
            p.render_rows();
        })
    });
    t.on_cursor_changed(|i| with_page(|p| p.show_detail(i)));
    t.on_layout_requested(|w| with_page(|p| p.layout(w)));
    t.on_is_selected(|row| {
        let mut yes = false;
        with_page(|p| yes = p.row_at(row).is_some_and(|r| r.status == "ready"));
        yes
    });
    t.on_select(|row, _, toggle| {
        if toggle {
            with_page(|p| p.set_included(row as usize, None));
        }
    });
    t.on_select_all(|on| with_page(|p| p.include_all(on)));
    t.on_activated(|row| with_page(|p| p.open_row(row as usize)));
    t.on_row_action(|row, action| {
        with_page(|p| match action {
            0 => p.open_row(row as usize),
            1 => p.set_included(row as usize, Some(true)),
            _ => p.set_included(row as usize, Some(false)),
        })
    });
}

/// The page is opened: the words, then the lookups, the batches and the import that is open.
pub fn show(ctl: &Ctl, ui: &App) {
    let rules = ui.global::<Rules>();
    {
        let f = ctl.fmt.borrow();
        rules.set_amount_decimal(s(&f.decimal));
        rules.set_amount_group(s(&f.group));
        rules.set_date_pattern(s(&f.date));
    }
    let state = ui.global::<ImportState>();
    let c = |k: &str| ctl.cat.t(k);
    state.set_table_label(s(c("import.reviewTitle")));
    state.set_any_bank(s(c("import.anyBankLocal")));
    state.set_ai_hint(s(ctl.cat.tv("native.opNotPorted", &[("op", "import.assist")])));
    state.set_check_label(s(c("import.checkWithClaude")));
    let today = ctl.cfg.today;
    state.set_example_date(s(format!("{:04}-{:02}-{:02}", today.0, today.1, 1)));
    let actions = [c("native.tx.actionEdit"), c("import.includeRow"), c("native.import.skipRow")];
    let items: Vec<MenuItemData> =
        actions.into_iter().map(|text| MenuItemData { text: text.into(), danger: false, disabled: false, divider: false }).collect();
    state.set_row_actions(ModelRc::new(VecModel::from(items)));
    with_page(|p| p.refresh());
}

/// `import.pdfProgress` of the reader.
pub fn on_pdf_progress(page: u64, pages: u64) {
    with_page(|p| p.pdf_progress(page, pages));
}

pub fn on_data_changed(_ctl: &Rc<Ctl>, ui: &App) {
    if ui.global::<ShellState>().get_page() == "import" {
        with_page(|p| p.refresh());
    }
}

/// `Buffer`-free base64 of the file (the operations take it as text).
fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `fileKindOf`: "pdf", "xml" or "csv" by the first bytes of the file, not by its name.
pub(crate) fn file_kind(head: &[u8]) -> &'static str {
    if head.starts_with(b"%PDF-") {
        return "pdf";
    }
    let at = |i: usize| head.get(i).copied();
    let (mut start, mut width, mut low) = (0, 1, 0);
    if head.starts_with(&[0xef, 0xbb, 0xbf]) {
        start = 3;
    } else if head.starts_with(&[0xff, 0xfe]) {
        (start, width) = (2, 2);
    } else if head.starts_with(&[0xfe, 0xff]) {
        (start, width, low) = (2, 2, 1);
    } else if at(0).is_some_and(|b| b != 0) && at(1) == Some(0) {
        width = 2;
    } else if at(0) == Some(0) && at(1).is_some_and(|b| b != 0) {
        (width, low) = (2, 1);
    }
    let mut i = start;
    while i + width <= head.len() {
        match head[i + low] {
            0x20 | 0x09 | 0x0a | 0x0d => i += width,
            c => return if c == b'<' { "xml" } else { "csv" },
        }
    }
    "csv"
}

/// What choosing a file came to.
pub(crate) enum Opened {
    Cancelled,
    TooBig(u64),
    Unreadable,
    Analysed(Res),
}

/// The dialog (PDF files only when `pdf`), the file and `import.analyze` / `import.analyzeXml` / `import.analyzePdf`: runs on a
/// worker thread (the dialog and the reading wait). `reading` is called just before a PDF is sent to be read.
pub(crate) fn open_and_analyze(
    service: &dyn AppService,
    desktop: &dyn Desktop,
    (title, label): (&str, &str),
    account: i64,
    pdf: bool,
    reading: &dyn Fn(),
) -> Opened {
    let filters: [(&str, &[&str]); 1] = if pdf { [("PDF", &["pdf"])] } else { [(label, &["csv", "txt", "xml"])] };
    let Some(path) = desktop.open_file(title, &filters) else { return Opened::Cancelled };
    let Ok(file) = std::fs::File::open(&path) else { return Opened::Unreadable };
    let name = path.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    // A file is read once, up to the limit plus a byte: a larger one is refused without reading it all.
    let mut head = Vec::new();
    let mut file = file;
    if file.by_ref().take(SNIFF as u64).read_to_end(&mut head).is_err() {
        return Opened::Unreadable;
    }
    let kind = file_kind(&head);
    let limit = if kind == "csv" { CSV_LIMIT } else { OTHER_LIMIT };
    let mut bytes = head;
    if file.take(limit + 1).read_to_end(&mut bytes).is_err() {
        return Opened::Unreadable;
    }
    if bytes.len() as u64 > limit {
        return Opened::TooBig(limit / 1024 / 1024);
    }
    let input = json!({ "fileName": name, "contentBase64": base64(&bytes), "accountId": account });
    let op = match kind {
        "pdf" => {
            reading();
            "import.analyzePdf"
        }
        "xml" => "import.analyzeXml",
        _ => "import.analyze",
    };
    Opened::Analysed(kb_service::block_on(service.invoke(op, input)))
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

    /// The card of a database without accounts: the shared form with its intro, then the new account is the one to import into.
    fn add_account(&self) {
        let Some(ctl) = self.ctl() else { return };
        let intro = Some(ctl.cat.t("accounts.firstHint"));
        let then: crate::pages::accounts::form::Then = Box::new(|_, _, account| {
            if let Some(id) = account["id"].as_i64() {
                select_account(id);
                with_page(|p| {
                    if let Some(ui) = p.ui.upgrade() {
                        ui.global::<ImportState>().set_focus_choose(true);
                    }
                });
            }
        });
        ctl.open_account_form(FormRequest { account: None, intro, then: Some(then) });
    }

    fn go(&self, page: &str) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<ShellState>().invoke_go(page.into());
        }
    }

    pub(crate) fn amount_format(&self) -> AmountFormat {
        let fmt = self.ctl().map(|c| c.fmt.borrow().clone()).unwrap_or_default();
        AmountFormat::from_strs(&fmt.decimal, &fmt.group)
    }

    pub(crate) fn style(&self) -> Option<Style> {
        let ctl = self.ctl()?;
        let st = self.st.borrow();
        let currency = st.preview.as_ref().map_or_else(|| "EUR".to_owned(), |p| p.currency.clone());
        let categories = st.categories.iter().map(|c| (c.id, c.name.clone())).collect();
        let fmt = ctl.fmt.borrow().clone();
        Some(Style { fmt, cat: ctl.cat.clone(), hide_numbers: st.hide_numbers, currency, categories })
    }

    /// The row shown at a table row.
    fn row_at(&self, row: i32) -> Option<preview::Row> {
        let st = self.st.borrow();
        let index = *st.visible.get(usize::try_from(row).ok()?)?;
        st.preview.as_ref()?.rows.get(index).cloned()
    }

    // ---- loading ----

    /// Accounts, categories, settings, batches, then the open import.
    pub(crate) fn refresh(self: &Rc<Self>) {
        self.op("accounts.list", json!({}), |p, res| {
            if let Ok(v) = &res {
                let mut st = p.st.borrow_mut();
                st.book_empty = start::book_is_empty(&res);
                st.accounts = v
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|a| a["archived"] != true)
                    .filter_map(|a| {
                        let name = a["name"].as_str()?;
                        let shown = match a["bank"].as_str().filter(|b| !b.is_empty()) {
                            Some(bank) => format!("{name} · {bank}"),
                            None => name.to_owned(),
                        };
                        Some((a["id"].as_i64()?, shown))
                    })
                    .collect();
            }
            p.op("categories.list", json!({}), |p, res| {
                if let Ok(v) = res {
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
                p.op("settings.get", json!({}), |p, res| {
                    if let Ok(v) = res {
                        p.st.borrow_mut().hide_numbers = v["hideAccountNumbers"].as_bool().unwrap_or(true);
                    }
                    p.op("import.batches", json!({}), |p, res| {
                        match res {
                            Ok(v) => p.st.borrow_mut().batches = parse_batches(&v),
                            Err(e) => p.toast_error(&e),
                        }
                        p.op("import.current", json!({}), |p, res| {
                            if let Ok(v) = res {
                                p.adopt(Preview::from_json(&v), false);
                            }
                            p.render_start();
                        });
                    });
                });
            });
        });
    }

    /// The open import is this one (`None`: none is open). A different import starts with its own filter, and the columns dialog
    /// opens for one without columns.
    pub(crate) fn adopt(self: &Rc<Self>, preview: Option<Preview>, fresh: bool) {
        let same = {
            let st = self.st.borrow();
            matches!((&st.preview, &preview), (Some(a), Some(b)) if a.session_id == b.session_id)
        };
        let ask_columns = preview.as_ref().is_some_and(|p| p.mapping.is_none() && p.table_found && (fresh || !same));
        {
            let mut st = self.st.borrow_mut();
            if !same {
                st.filter = preview.as_ref().map(Preview::first_filter);
            }
            st.preview = preview;
        }
        self.render_review();
        if ask_columns {
            self.open_columns();
        }
    }

    // ---- the start view ----

    pub(crate) fn render_start(&self) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let state = ui.global::<ImportState>();
        {
            let mut st = self.st.borrow_mut();
            if let Some(i) = st.select.and_then(|id| st.accounts.iter().position(|a| a.0 == id)) {
                st.select = None;
                state.set_account_index(i as i32);
            }
        }
        let st = self.st.borrow();
        let fmt = ctl.fmt.borrow();
        state.set_loaded(true);
        state.set_has_accounts(!st.accounts.is_empty());
        state.set_accounts(strings(st.accounts.iter().map(|a| a.1.clone())));
        if state.get_account_index() < 0 || state.get_account_index() as usize >= st.accounts.len() {
            state.set_account_index(0);
        }
        let items: Vec<BatchItem> = st
            .batches
            .iter()
            .map(|b| {
                let local = kb_service::to_local_iso(&b.committed_at);
                BatchItem {
                    title: s(format!("{} → {}", b.file_name, b.account_name)),
                    detail: s(format!(
                        "{} · {}",
                        ctl.cat.tn("import.rows", Some(b.remaining), &[]),
                        fmt.date_time(local.as_deref().unwrap_or(&b.committed_at))
                    )),
                    undo_label: s(ctl.cat.tv("native.import.undoBatch", &[("file", &b.file_name)])),
                    can_undo: b.remaining > 0,
                }
            })
            .collect();
        state.set_batches(ModelRc::new(VecModel::from(items)));
        match &st.done {
            Some(d) => {
                let (text, lines, warning) = done_texts(&ctl.cat, &fmt, d);
                state.set_done_visible(true);
                state.set_done_first(d.first);
                state.set_done_title(s(ctl.cat.t("overview.start.doneTitle")));
                state.set_done_body(s(ctl.cat.tn("overview.start.doneBody", Some(d.imported), &[("account", &d.account)])));
                state.set_done_text(s(text));
                state.set_done_lines(strings(lines));
                state.set_done_warning(s(warning));
            }
            None => state.set_done_visible(false),
        }
    }

    /// Choose a file (a PDF statement with `pdf`): the dialog and the analysis run on a worker thread.
    fn choose(self: &Rc<Self>, pdf: bool) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let state = ui.global::<ImportState>();
        let account = self.st.borrow().accounts.get(state.get_account_index().max(0) as usize).map(|a| a.0);
        // A second file while one is being opened is ignored.
        let Some(account) = account.filter(|_| !state.get_busy()) else { return };
        state.set_busy(true);
        let (title, label) = (ctl.cat.t("native.import.openTitle"), ctl.cat.t("native.import.fileFilter"));
        let (service, desktop) = (ctl.service.clone(), self.desktop.borrow().clone());
        #[cfg(test)]
        if crate::testkit::hook::active() {
            let opened = open_and_analyze(&*service, &*desktop, (&title, &label), account, pdf, &|| self.reading_started());
            return self.opened(opened);
        }
        let weak = self.ui.clone();
        std::thread::spawn(move || {
            let started = weak.clone();
            let reading = move || {
                let _ = started.upgrade_in_event_loop(|_| with_page(|p| p.reading_started()));
            };
            let opened = open_and_analyze(&*service, &*desktop, (&title, &label), account, pdf, &reading);
            let _ = weak.upgrade_in_event_loop(move |_| with_page(|p| p.opened(opened)));
        });
    }

    /// A PDF is being read: before its first page is reported there is only "Reading the PDF…".
    fn reading_started(&self) {
        let (Some(ui), Some(cat)) = (self.ui.upgrade(), self.cat()) else { return };
        let state = ui.global::<ImportState>();
        state.set_reading_text(s(cat.t("import.pdf.reading")));
        state.set_reading(true);
    }

    /// `import.pdfProgress`: the page the reader is on (only while a PDF is being read).
    pub(crate) fn pdf_progress(&self, page: u64, pages: u64) {
        let (Some(ui), Some(cat)) = (self.ui.upgrade(), self.cat()) else { return };
        let state = ui.global::<ImportState>();
        if state.get_reading() {
            state.set_reading_text(s(cat.tv("import.pdf.readingPage", &[("page", &page.to_string()), ("pages", &pages.to_string())])));
        }
    }

    /// Cancel while reading: the read ends with `import.pdf_cancelled`, which `opened` takes as the person's own choice.
    fn cancel_pdf(&self) {
        self.op("import.pdfCancel", json!({}), |p, res| {
            if let Err(e) = res {
                p.toast_error(&e);
            }
        });
    }

    pub(crate) fn opened(self: &Rc<Self>, opened: Opened) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let state = ui.global::<ImportState>();
        state.set_busy(false);
        state.set_reading(false);
        match opened {
            Opened::Cancelled => {}
            Opened::TooBig(mb) => ctl.toast("error", ctl.cat.tv("native.import.tooBig", &[("mb", &mb.to_string())])),
            Opened::Unreadable => ctl.toast("error", ctl.cat.t("native.import.unreadable")),
            // Cancelling is the person's own choice: back to the start without a message.
            Opened::Analysed(Err(e)) if e.code == "import.pdf_cancelled" => {}
            Opened::Analysed(Err(e)) => self.toast_error(&e),
            Opened::Analysed(Ok(v)) => match Preview::from_json(&v) {
                Some(p) => {
                    self.st.borrow_mut().done = None;
                    self.adopt(Some(p), true);
                    self.render_start();
                }
                None => self.toast_error(&kb_service::AppError::failed()),
            },
        }
    }

    // ---- the review ----

    /// Everything of the review (and which view shows).
    pub(crate) fn render_review(self: &Rc<Self>) {
        let (Some(ui), Some(ctl), Some(style)) = (self.ui.upgrade(), self.ctl(), self.style()) else { return };
        let state = ui.global::<ImportState>();
        let st = self.st.borrow();
        let Some(p) = st.preview.as_ref() else {
            state.set_view("start".into());
            return;
        };
        state.set_view("review".into());
        let mut badges = vec![format!("{} → {}", p.file_name, p.account_name)];
        if p.layout {
            badges.push(ctl.cat.t("import.layoutRecognised"));
        }
        match p.kind.as_str() {
            "xml" => badges.push("XML".into()),
            "pdf" => badges.push("PDF".into()),
            _ => {}
        }
        if p.mapping.is_some() && p.mapping_source != "none" && !p.mapping_source.is_empty() && p.mapping_source != "assistant" {
            badges.push(ctl.cat.t(&format!("import.source.{}", p.mapping_source)));
        }
        state.set_subtitle(s(badges.join(" · ")));
        let known = p.all_known();
        state.set_all_known(known);
        let (from, to) = (p.stats.file_from.as_deref().map(|d| style.fmt.date(d)), p.stats.file_to.as_deref().map(|d| style.fmt.date(d)));
        state.set_all_known_text(s(ctl
            .cat
            .tv("import.allKnown", &[("from", from.as_deref().unwrap_or("—")), ("to", to.as_deref().unwrap_or("—"))])));
        state.set_summary(s(if known { String::new() } else { style.summary(p) }));
        let banner = style.banner(p);
        state.set_banner(s(banner.as_ref().map(|b| b.0.clone()).unwrap_or_default()));
        state.set_banner_warn(banner.is_some_and(|b| b.1));
        state.set_notes(strings(style.notes(p)));
        state.set_has_mapping(p.mapping.is_some());
        state.set_can_commit(p.stats.ready > 0);
        state.set_commit_text(s(ctl.cat.tn("import.commit", Some(p.stats.ready as i64), &[])));
        let filters = p.filters();
        let options: Vec<crate::SegmentOption> = filters
            .iter()
            .map(|(f, n)| {
                let name = ctl.cat.t(&f.status().map_or("import.all".to_owned(), |k| format!("import.status.{k}")));
                crate::SegmentOption {
                    label: s(format!("{name} {n}")),
                    icon: Default::default(),
                    has_icon: false,
                    disabled: false,
                    tip: SharedString::new(),
                }
            })
            .collect();
        state.set_filters(ModelRc::new(VecModel::from(options)));
        let list: Vec<Filter> = filters.iter().map(|f| f.0).collect();
        let current = st.filter.and_then(|f| list.iter().position(|x| *x == f)).unwrap_or(0);
        state.set_filter_index(current as i32);
        drop(st);
        self.st.borrow_mut().filter_list = list;
        self.render_rows();
    }

    /// The rows of the filter.
    pub(crate) fn render_rows(&self) {
        let (Some(ui), Some(ctl), Some(style)) = (self.ui.upgrade(), self.ctl(), self.style()) else { return };
        let state = ui.global::<ImportState>();
        let mut st = self.st.borrow_mut();
        let Some(p) = st.preview.as_ref() else { return };
        let filter = st.filter.unwrap_or(Filter::All);
        let visible = p.visible(filter);
        let rows: Vec<crate::TableRowData> = visible.iter().map(|i| style.row(&p.rows[*i])).collect();
        let included = visible.iter().filter(|i| p.rows[**i].status == "ready").count();
        state.set_empty_text(s(if rows.is_empty() { ctl.cat.t("transactions.noMatch") } else { String::new() }));
        state.set_rows(ModelRc::new(VecModel::from(rows)));
        state.set_selected_count(included as i32);
        st.rev += 1;
        state.set_selection_rev(st.rev);
        state.set_cursor(-1);
        state.set_detail(SharedString::new());
        st.visible = visible;
    }

    fn show_detail(&self, cursor: i32) {
        let (Some(ui), Some(style)) = (self.ui.upgrade(), self.style()) else { return };
        let text = self.row_at(cursor).map(|r| style.detail(&r)).unwrap_or_default();
        ui.global::<ImportState>().set_detail(s(text));
    }

    fn layout(&self, width: f32) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let c = |k: &str| ctl.cat.t(k);
        let specs = [
            (c("transactions.date"), ColumnWidth::Fixed(104.0), false),
            (c("transactions.description"), ColumnWidth::Flex { weight: 2.0, min: 160.0 }, false),
            (c("transactions.category"), ColumnWidth::Fixed(136.0), false),
            (c("transactions.amount"), ColumnWidth::Fixed(112.0), true),
            (c("import.statusCol"), ColumnWidth::Flex { weight: 1.5, min: 140.0 }, false),
        ];
        let widths = column_widths(&specs.iter().map(|c| c.1).collect::<Vec<_>>(), width);
        let columns: Vec<TableColumn> =
            specs.into_iter().zip(widths).map(|((title, _, numeric), width)| TableColumn { title: title.into(), width, numeric }).collect();
        ui.global::<ImportState>().set_columns(ModelRc::new(VecModel::from(columns)));
    }

    /// `import.updateRows`: the answer is the preview again.
    pub(crate) fn update_rows(self: &Rc<Self>, changes: Vec<Value>, then: impl FnOnce(&Rc<Page>, bool) + Send + 'static) {
        let Some(session) = self.st.borrow().preview.as_ref().map(|p| p.session_id.clone()) else { return };
        if changes.is_empty() {
            return then(self, true);
        }
        self.op("import.updateRows", json!({ "sessionId": session, "changes": changes }), |p, res| {
            match res.map(|v| Preview::from_json(&v)) {
                Ok(Some(preview)) => {
                    p.adopt(Some(preview), false);
                    then(p, true);
                }
                Ok(None) => {
                    p.toast_error(&kb_service::AppError::failed());
                    then(p, false);
                }
                Err(e) => {
                    p.toast_error(&e);
                    then(p, false);
                }
            }
        });
    }

    /// Include or skip a row of the table (`None`: the other one).
    fn set_included(self: &Rc<Self>, row: usize, include: Option<bool>) {
        let Some(r) = self.row_at(row as i32).filter(|r| r.status != "problem") else { return };
        let include = include.unwrap_or(r.status != "ready");
        self.update_rows(vec![json!({ "index": r.index, "decided": if include { "include" } else { "skip" } })], |_, _| {});
    }

    /// The header box: include what is shown and not ready (duplicates and problems excepted), or skip what is ready.
    fn include_all(self: &Rc<Self>, on: bool) {
        let changes: Vec<Value> = {
            let st = self.st.borrow();
            let Some(p) = st.preview.as_ref() else { return };
            st.visible
                .iter()
                .map(|i| &p.rows[*i])
                .filter(|r| if on { matches!(r.status.as_str(), "skipped" | "possible_duplicate") } else { r.status == "ready" })
                .take(MAX_CHANGES)
                .map(|r| json!({ "index": r.index, "decided": if on { "include" } else { "skip" } }))
                .collect()
        };
        self.update_rows(changes, |_, _| {});
    }

    // ---- commit and discard ----

    fn commit(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let first = self.st.borrow().book_empty;
        let Some((session, currency, account)) =
            self.st.borrow().preview.as_ref().map(|p| (p.session_id.clone(), p.currency.clone(), p.account_name.clone()))
        else {
            return;
        };
        let state = ui.global::<ImportState>();
        state.set_committing(true);
        let save = state.get_save_profile();
        self.op("import.commit", json!({ "sessionId": session, "saveProfile": save }), move |p, res| {
            let Some(ui) = p.ui.upgrade() else { return };
            ui.global::<ImportState>().set_committing(false);
            match res {
                Ok(v) => {
                    let imported = v["imported"].as_i64().unwrap_or(0);
                    let first = ready_moment(first, imported);
                    if let Some(cat) = p.cat() {
                        p.toast_ok(cat.tn("import.done", Some(imported), &[]));
                    }
                    {
                        let mut st = p.st.borrow_mut();
                        st.done = Some(Done {
                            batch_id: v["batchId"].as_i64().unwrap_or(0),
                            imported,
                            remaining: imported,
                            currency,
                            result: v,
                            first,
                            account,
                        });
                        st.preview = None;
                        st.filter = None;
                    }
                    if first {
                        if let Some(ctl) = p.ctl() {
                            ctl.first_tip(false);
                        }
                    }
                    p.render_review();
                    p.render_start();
                    p.refresh();
                }
                Err(e) => p.toast_error(&e),
            }
        });
    }

    pub(crate) fn toast_ok(&self, message: String) {
        if let Some(ctl) = self.ctl() {
            ctl.toast("success", message);
        }
    }

    /// Cancel or Discard: the open import is closed.
    fn discard(self: &Rc<Self>) {
        let Some(session) = self.st.borrow().preview.as_ref().map(|p| p.session_id.clone()) else { return };
        self.op("import.discard", json!({ "sessionId": session }), |p, _| {
            {
                let mut st = p.st.borrow_mut();
                st.preview = None;
                st.filter = None;
            }
            p.render_review();
            p.render_start();
        });
    }

    // ---- undo ----

    fn ask_undo(&self, batch: i64, count: i64) {
        let (Some(ui), Some(cat)) = (self.ui.upgrade(), self.cat()) else { return };
        self.st.borrow_mut().undo = Some((batch, count));
        let state = ui.global::<ImportState>();
        state.set_undo_message(s(cat.tn("import.undoConfirm", Some(count), &[])));
        state.set_undo_open(true);
    }

    fn close_undo(&self) {
        self.st.borrow_mut().undo = None;
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<ImportState>().set_undo_open(false);
        }
    }

    fn undo_confirmed(self: &Rc<Self>) {
        let Some((batch, _)) = self.st.borrow().undo else { return };
        self.close_undo();
        self.op("import.undo", json!({ "batchId": batch }), move |p, res| match res {
            Ok(v) => {
                if let Some(cat) = p.cat() {
                    p.toast_ok(cat.tn("import.undone", v["deleted"].as_i64(), &[]));
                }
                if p.st.borrow().done.as_ref().is_some_and(|d| d.batch_id == batch) {
                    p.st.borrow_mut().done = None;
                }
                p.render_start();
                p.refresh();
            }
            Err(e) => p.toast_error(&e),
        });
    }
}

fn parse_batches(v: &Value) -> Vec<Batch> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| {
            Some(Batch {
                id: b["id"].as_i64()?,
                file_name: b["fileName"].as_str()?.into(),
                account_name: b["accountName"].as_str().unwrap_or_default().into(),
                remaining: b["remaining"].as_i64().unwrap_or(0),
                committed_at: b["committedAt"].as_str().unwrap_or_default().into(),
            })
        })
        .collect()
}

/// The result banner: (the sentence, the lines under it, the warning). The balance is shown as text (see the module doc).
fn done_texts(cat: &Catalog, fmt: &crate::format::Formats, d: &Done) -> (String, Vec<String>, String) {
    let r = &d.result;
    let mut lines = Vec::new();
    if let (Some(date), Some(finora)) = (r["lastDate"].as_str(), r["balanceOnLastDate"].as_i64()) {
        let day = fmt.date(date);
        let bank = &r["bankBalance"];
        if let Some(cents) = bank["balanceCents"].as_i64() {
            lines.push(cat.tv("balance.readFromCsv", &[("date", &day), ("amount", &fmt.money(cents, &d.currency))]));
            if let (Some(expected), Some(diff)) = (bank["expectedCents"].as_i64(), bank["differenceCents"].as_i64()) {
                lines.push(if diff == 0 {
                    cat.t("balance.matches")
                } else {
                    format!(
                        "{} {}",
                        cat.tv(
                            "balance.differs",
                            &[("expected", &fmt.money(expected, &d.currency)), ("difference", &fmt.money(diff.abs(), &d.currency))]
                        ),
                        cat.t(if diff > 0 { "balance.moreAtBank" } else { "balance.lessAtBank" })
                    )
                });
            }
        } else {
            lines.push(cat.tv("balance.finoraOn", &[("date", &day), ("amount", &fmt.money(finora, &d.currency))]));
        }
        let (paired, suggested) = (r["transfersPaired"].as_i64().unwrap_or(0), r["transfersSuggested"].as_i64().unwrap_or(0));
        let mut transfers = Vec::new();
        if paired > 0 {
            transfers.push(cat.tn("import.transfersPaired", Some(paired), &[]));
        }
        if suggested > 0 {
            transfers.push(cat.tn("import.transfersSuggested", Some(suggested), &[]));
        }
        if !transfers.is_empty() {
            lines.push(transfers.join(" "));
        }
    }
    (cat.tn("import.done", Some(d.imported), &[]), lines, r["balanceNote"].as_str().unwrap_or_default().to_owned())
}
