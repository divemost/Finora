//! The rows of the table: pages of 200 asked for from the service in the background, behind the `PagedModel` of kb-ui.
//!
//! `transactions.list` counts and sums the whole filter for every page and sorts it, which on a household of hundreds of
//! thousands of rows takes far longer than a frame. The model therefore never waits: a page that is not here yet shows rows
//! that say "…", the page is asked for, and when it arrives the model is told to read again. One read is on its way at a time
//! and only the page looked at last is asked for next, so that a fast scroll does not queue reads for rows it has passed.
use super::rows::{PageData, Style, Tx};
use crate::TableRowData;
use kb_ui::paged::PagedModel;
use kb_ui::paged::{PageSource, PAGE_SIZE};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::{Rc, Weak};

/// Pages kept after they were shown (the model itself keeps ten rows' pages; selections need the ids of more).
const KEEP_PAGES: usize = 40;

/// Asks for a page (its number, and the generation of the filter it is for); the answer goes to `Source::arrived`.
type Request = Box<dyn Fn(usize, u64)>;
/// The pages an action on a selection waits for, and what it does when they are here.
type Waiting = (Vec<usize>, Box<dyn FnOnce()>);

struct Inner {
    total: Cell<usize>,
    generation: Cell<u64>,
    /// The first page of the current generation has not come yet: its answer brings the new row count.
    head_pending: Cell<bool>,
    /// A read of the model is on its way, and the page looked at last that is not here.
    inflight: Cell<bool>,
    want: Cell<Option<usize>>,
    pages: RefCell<HashMap<usize, Rc<Vec<Tx>>>>,
    recent: RefCell<VecDeque<usize>>,
    pending: RefCell<HashSet<usize>>,
    style: RefCell<Rc<Style>>,
    request: RefCell<Option<Request>>,
    model: RefCell<Weak<PagedModel<TableRowData>>>,
    waiting: RefCell<Option<Waiting>>,
}

/// What the head of a reload brought: the totals of the whole filter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Totals {
    pub count: usize,
    pub in_cents: i64,
    pub out_cents: i64,
}

#[derive(Clone)]
pub struct Source(Rc<Inner>);

impl Source {
    pub fn new(style: Rc<Style>) -> Self {
        Self(Rc::new(Inner {
            total: Cell::new(0),
            generation: Cell::new(0),
            head_pending: Cell::new(false),
            inflight: Cell::new(false),
            want: Cell::new(None),
            pages: RefCell::default(),
            recent: RefCell::default(),
            pending: RefCell::default(),
            style: RefCell::new(style),
            request: RefCell::new(None),
            model: RefCell::new(Weak::new()),
            waiting: RefCell::new(None),
        }))
    }

    pub fn set_request(&self, request: impl Fn(usize, u64) + 'static) {
        *self.0.request.borrow_mut() = Some(Box::new(request));
    }

    pub fn set_model(&self, model: &Rc<PagedModel<TableRowData>>) {
        *self.0.model.borrow_mut() = Rc::downgrade(model);
    }

    pub fn set_style(&self, style: Rc<Style>) {
        *self.0.style.borrow_mut() = style;
    }

    pub fn style(&self) -> Rc<Style> {
        self.0.style.borrow().clone()
    }

    pub fn total(&self) -> usize {
        self.0.total.get()
    }

    /// Starts again for a new filter or after a change of the data: the rows on screen stay until the first page of the new
    /// answer is here. Returns the generation to ask with.
    pub fn restart(&self) -> u64 {
        let generation = self.0.generation.get() + 1;
        self.0.generation.set(generation);
        self.0.pending.borrow_mut().clear();
        self.0.head_pending.set(true);
        self.0.inflight.set(true);
        self.0.want.set(None);
        *self.0.waiting.borrow_mut() = None;
        self.ask(0, generation);
        generation
    }

    /// Asks for the page looked at last, when no read is on its way.
    fn pump(&self) {
        if self.0.inflight.get() {
            return;
        }
        if let Some(page) = self.0.want.take().filter(|p| !self.0.pages.borrow().contains_key(p)) {
            self.0.inflight.set(true);
            self.0.pending.borrow_mut().insert(page);
            self.ask(page, self.0.generation.get());
        }
    }

    fn ask(&self, page: usize, generation: u64) {
        if let Some(request) = self.0.request.borrow().as_ref() {
            request(page, generation);
        }
    }

    /// A page came back. Answers of an older generation are dropped. The head of a reload replaces everything and gives the
    /// totals back.
    pub fn arrived(&self, generation: u64, page: usize, data: PageData) -> Option<Totals> {
        if generation != self.0.generation.get() {
            return None;
        }
        let head = page == 0 && self.0.head_pending.replace(false);
        let totals = head.then_some(Totals { count: data.total, in_cents: data.in_cents, out_cents: data.out_cents });
        if head {
            self.0.pages.borrow_mut().clear();
            self.0.recent.borrow_mut().clear();
            self.0.pending.borrow_mut().clear();
            self.0.total.set(data.total);
        }
        self.0.pending.borrow_mut().remove(&page);
        {
            let mut recent = self.0.recent.borrow_mut();
            recent.retain(|p| *p != page);
            recent.push_back(page);
            let mut pages = self.0.pages.borrow_mut();
            pages.insert(page, Rc::new(data.items));
            while recent.len() > KEEP_PAGES {
                if let Some(old) = recent.pop_front() {
                    pages.remove(&old);
                }
            }
        }
        self.0.inflight.set(false);
        let model = self.0.model.borrow().upgrade();
        if let Some(model) = model {
            model.invalidate();
        }
        self.pump();
        let ready = self.0.waiting.borrow().as_ref().is_some_and(|(need, _)| need.iter().all(|p| self.0.pages.borrow().contains_key(p)));
        if ready {
            if let Some((_, then)) = self.0.waiting.borrow_mut().take() {
                then();
            }
        }
        totals
    }

    /// A page did not come: forget that it was asked for, so that it is asked again when it is looked at.
    pub fn failed(&self, generation: u64, page: usize) {
        if generation == self.0.generation.get() {
            self.0.pending.borrow_mut().remove(&page);
            self.0.head_pending.set(false);
            self.0.inflight.set(false);
            self.pump();
        }
    }

    pub fn tx_at(&self, row: usize) -> Option<Tx> {
        self.0.pages.borrow().get(&(row / PAGE_SIZE))?.get(row % PAGE_SIZE).cloned()
    }

    /// The transactions of these rows; `None` for rows whose page is not here (the page is asked for and `then` runs when all
    /// of them are). Used by the actions on a selection.
    pub fn txs(&self, rows: &[usize], then: impl FnOnce() + 'static) -> Option<Vec<Tx>> {
        let mut pages: Vec<usize> = rows.iter().map(|r| r / PAGE_SIZE).collect();
        pages.dedup();
        let missing: Vec<usize> = pages.iter().copied().filter(|p| !self.0.pages.borrow().contains_key(p)).collect();
        if missing.is_empty() {
            return rows.iter().map(|r| self.tx_at(*r)).collect();
        }
        *self.0.waiting.borrow_mut() = Some((pages, Box::new(then)));
        let generation = self.0.generation.get();
        for page in missing {
            if self.0.pending.borrow_mut().insert(page) {
                self.ask(page, generation);
            }
        }
        None
    }
}

impl PageSource<TableRowData> for Source {
    fn row_count(&self) -> usize {
        self.0.total.get()
    }

    fn fetch(&self, start: usize, count: usize) -> Vec<TableRowData> {
        let page = start / PAGE_SIZE;
        let style = self.style();
        let loaded = self.0.pages.borrow().get(&page).cloned();
        match loaded {
            Some(items) => items.iter().take(count).map(|tx| style.row(tx)).collect(),
            None => {
                self.0.want.set(Some(page));
                self.pump();
                (0..count).map(|_| style.placeholder()).collect()
            }
        }
    }
}
