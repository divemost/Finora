//! What the tests of Year and Net worth share: a window and an app on a temporary core, and the queue the answers of the
//! background calls come back through (there is no event loop in a test; the test empties the queue with `pump`).
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::view::Res;
use crate::{App, DateCheck, Rules};
use kb_service::{block_on, AppService};
use kb_ui::shot;
use serde_json::{json, Value};
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::ComponentHandle;
use std::rc::Rc;
use std::sync::Arc;

pub(crate) mod hook {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::sync::mpsc::{channel, Receiver, Sender};

    type Job = Box<dyn FnOnce() + Send>;

    // One queue per test thread: the tests of the two pages run side by side.
    thread_local! {
        static QUEUE: RefCell<Option<(Sender<Job>, Receiver<Job>)>> = const { RefCell::new(None) };
        static OUTSTANDING: Cell<usize> = const { Cell::new(0) };
    }

    pub fn install() {
        QUEUE.with(|q| *q.borrow_mut() = Some(channel()));
    }

    pub fn active() -> bool {
        QUEUE.with(|q| q.borrow().is_some())
    }

    pub fn run(service: Arc<dyn AppService>, op: &'static str, input: Value, then: Box<dyn FnOnce(Res) + Send>) {
        OUTSTANDING.with(|o| o.set(o.get() + 1));
        let tx = QUEUE.with(|q| q.borrow().as_ref().map(|q| q.0.clone())).expect("installed");
        std::thread::spawn(move || {
            let res = block_on(service.invoke(op, input));
            let _ = tx.send(Box::new(move || then(res)));
        });
    }

    /// Runs the answers that arrive, until no call is outstanding (an answer may start the next call).
    pub fn pump() {
        while OUTSTANDING.with(Cell::get) > 0 {
            let job = QUEUE.with(|q| q.borrow().as_ref().and_then(|q| q.1.recv_timeout(std::time::Duration::from_millis(20)).ok()));
            if let Some(job) = job {
                job();
                OUTSTANDING.with(|o| o.set(o.get() - 1));
            }
        }
    }
}

pub(crate) struct Harness {
    pub ui: App,
    pub window: Rc<MinimalSoftwareWindow>,
    pub ctl: Rc<Ctl>,
    pub service: Arc<dyn AppService>,
}

impl Harness {
    pub fn new(service: Arc<dyn AppService>, theme: &str, lang: &str) -> Self {
        let window = shot::install();
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: theme.into(), language: lang.into(), ..Prefs::default() };
        let cfg = Config {
            data_dir: std::env::temp_dir().join("kasboek-p6-test"),
            today: (2026, 11, 14),
            #[cfg(feature = "dev-start")]
            fake_device: false,
            caption_inset: 148.0,
            device_in_service: false,
        };
        let ctl = Ctl::attach(&ui, service.clone(), cfg, &prefs);
        ctl.set_theme(&ui, theme == "dark");
        hook::install();
        Self { ui, window, ctl, service }
    }

    /// Opens a page (`year` or `networth`) and waits for what it reads.
    pub fn open(&self, page: &str) {
        crate::pages::show(&self.ctl, &self.ui, page);
        self.ui.global::<crate::ShellState>().set_page(page.into());
        self.ui.set_screen("shell".into());
        hook::pump();
    }

    pub fn call(&self, op: &'static str, input: Value) -> Value {
        block_on(self.service.invoke(op, input)).unwrap_or_else(|e| panic!("{op}: {}", e.message))
    }
}

/// A household with some life in it, for the screenshots: two years of income and spending, an investment with recorded values,
/// a credit card, a savings account with bank balances (one that does not match).
pub(crate) fn life(h: &Harness) {
    let list = h.call("categories.list", json!({}));
    let of = |kind: &str, n: usize| {
        list.as_array().unwrap().iter().filter(|c| c["kind"] == kind && c["archived"] == false).nth(n).map(|c| c["id"].as_i64().unwrap())
    };
    let spend = [of("expense", 0), of("expense", 1), of("expense", 2), None];
    for (m, month) in (1..=11u32).enumerate() {
        let tx = |day: u32, cents: i64, category: Option<i64>, who: &str| {
            h.call(
                "transactions.create",
                json!({ "accountId": 1, "bookingDate": format!("2026-{month:02}-{day:02}"), "amountCents": cents, "description": who, "counterpartyName": who, "categoryId": category }),
            );
        };
        tx(25, 285_000 + (m as i64) * 1_500, of("income", 0), "Employer");
        tx(2, -85_000, spend[0], "Landlord");
        tx(9, -(21_000 + (m as i64 * 7919) % 9_000), spend[1], "Delhaize");
        tx(16, -(5_490 + (m as i64 * 311) % 4_000), spend[2], "Proximus");
        tx(20, -(1_800 + (m as i64 * 577) % 6_000), spend[3], "Cafe Central");
    }
    for (date, cents, category) in
        [("2025-10-25", 270_000, of("income", 0)), ("2025-11-12", -92_000, spend[0]), ("2025-12-20", -48_000, spend[1])]
    {
        h.call(
            "transactions.create",
            json!({ "accountId": 1, "bookingDate": date, "amountCents": cents, "description": "x", "categoryId": category }),
        );
    }
    for (name, kind, currency, opening) in [
        ("Brokerage", "investment", "EUR", 1_200_000),
        ("Visa card", "credit_card", "EUR", -33_689),
        ("Dollar account", "current", "USD", 250_000),
    ] {
        h.call(
            "accounts.create",
            json!({ "name": name, "kind": kind, "bank": "Example Bank", "currency": currency, "openingBalanceCents": opening }),
        );
    }
    for (date, cents) in [("2026-03-31", 1_260_000), ("2026-06-30", 1_345_000), ("2026-10-31", 1_402_500)] {
        h.call("valuations.set", json!({ "accountId": 3, "date": date, "valueCents": cents, "note": if date == "2026-06-30" { json!("Statement") } else { json!(null) } }));
    }
    for (date, cents) in [("2026-06-30", 1_300_000), ("2026-10-31", 1_300_000)] {
        h.call("balances.set", json!({ "accountId": 2, "date": date, "balanceCents": cents }));
    }
    h.call("balances.set", json!({ "accountId": 2, "date": "2026-11-10", "balanceCents": 1_295_030 }));
}
