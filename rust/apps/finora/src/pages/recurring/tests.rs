//! The page against the real core on a temporary database: the list with its totals, not counting an item (with Undo, the timer
//! and counting it again), changing the category of the payments of an item with a rule for later ones, and "Show payments", driven
//! through the callbacks of `RecurringState` the way the controls call them. There is no event loop in a test: the answers of the
//! background calls come back through the queue of `hook`, which the test empties (`pump`). Also here, ignored by default: the
//! screenshots.
use super::*;
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::testkit::hook;
use crate::{DateCheck, Rules};
use kb_service::{block_on, AppService, CoreService};
use kb_ui::shot;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::Model;
use std::sync::Arc;

struct Harness {
    ui: App,
    window: Rc<MinimalSoftwareWindow>,
    ctl: Rc<Ctl>,
    service: Arc<dyn AppService>,
}

impl Harness {
    fn new(theme: &str, lang: &str) -> Self {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let window = crate::testkit::window();
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: theme.into(), language: lang.into(), ..Prefs::default() };
        let cfg = Config {
            data_dir: std::env::temp_dir().join("finora-p5-test"),
            today: (2026, 11, 15),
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

    fn open(&self) {
        crate::pages::show(&self.ctl, &self.ui, "recurring");
        self.ui.global::<ShellState>().set_page("recurring".into());
        self.ui.set_screen("shell".into());
        hook::pump();
    }

    fn state(&self) -> RecurringState<'_> {
        self.ui.global::<RecurringState>()
    }

    fn call(&self, op: &'static str, input: Value) -> Value {
        block_on(self.service.invoke(op, input)).unwrap_or_else(|e| panic!("{op}: {}", e.message))
    }

    /// The lines of section `i` as (kind, name).
    fn section(&self, i: usize) -> Vec<(String, String)> {
        let section = self.state().get_sections().row_data(i).expect("section");
        section.lines.iter().map(|l| (l.kind.to_string(), l.name.to_string())).collect()
    }

    fn sections(&self) -> usize {
        self.state().get_sections().row_count()
    }

    fn key_of(&self, name: &str) -> String {
        let list = self.call("recurring.list", json!({}));
        let item = list["items"].as_array().unwrap().iter().chain(list["hidden"].as_array().unwrap()).find(|i| i["name"] == name);
        item.unwrap_or_else(|| panic!("{name} in {list}"))["key"].as_str().unwrap().to_owned()
    }

    fn category(&self, kind: &str) -> i64 {
        let list = self.call("categories.list", json!({}));
        list.as_array().unwrap().iter().find(|c| c["kind"] == kind && c["archived"] == false).expect("a category")["id"].as_i64().unwrap()
    }

    /// One payment a month on the `day`, from `from` (a month number of 2026) to November.
    fn monthly(&self, who: &str, day: u32, cents: &[i64], from: u32, category: Option<i64>) {
        for (i, c) in cents.iter().enumerate() {
            let month = from + i as u32;
            self.call(
                "transactions.create",
                json!({ "accountId": 1, "bookingDate": format!("2026-{month:02}-{day:02}"), "amountCents": c, "description": format!("{who} {month}"), "counterpartyName": who, "categoryId": category }),
            );
        }
    }

    fn seed(&self) {
        // A subscription that went up at the end, one that is still due this month, and a salary.
        self.monthly("StreamBox", 10, &[-1599, -1599, -1599, -1599, -1599, -1799], 6, None);
        self.monthly("CloudVault", 20, &[-299, -299, -299, -299, -299], 5, None);
        self.monthly("Employer", 25, &[250_000, 250_000, 250_000, 250_000, 250_000, 250_000], 5, None);
    }
}

#[test]
fn the_page_lists_hides_recategorises_and_shows_payments() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.seed();
        h.open();
        let state = h.state();
        assert!(state.get_loaded());
        assert_eq!(h.sections(), 2, "costs and income");
        let costs: Vec<String> = h.section(0).into_iter().map(|l| l.1).collect();
        assert_eq!(costs, ["StreamBox", "CloudVault"], "largest first");
        assert_eq!(h.section(1), [("item".to_owned(), "Employer".to_owned())]);
        assert!(state.get_per_month().contains("20,98"), "{}", state.get_per_month());
        assert!(state.get_income_per_month().contains("2.500,00"), "{}", state.get_income_per_month());
        let stream = state.get_sections().row_data(0).unwrap().lines.row_data(0).unwrap();
        assert!(stream.change.starts_with("Changed from"), "{}", stream.change);
        assert!(stream.change_warn, "a cost that went up");
        assert_eq!(stream.status, "Paid");
        assert_eq!(stream.tone, "accent");
        assert!(stream.meta.contains("Monthly") && stream.meta.contains("Uncategorised"), "{}", stream.meta);
        assert!(stream.actions.contains("StreamBox"));
        assert!(!state.get_empty());
        assert_eq!(state.get_hidden_title(), "", "nothing hidden yet");
        assert_eq!(state.get_actions_out().row_data(0).unwrap().text, "Not a fixed cost");
        assert_eq!(state.get_actions_in().row_data(0).unwrap().text, "Not fixed income");

        // Not a fixed cost: the line gives way to the undo line for a moment, the core has it hidden.
        let key = h.key_of("CloudVault");
        state.invoke_row_action(key.clone().into(), 0);
        hook::pump();
        assert_eq!(h.section(0)[1].0, "undo");
        let undo = state.get_sections().row_data(0).unwrap().lines.row_data(1).unwrap();
        assert!(undo.text.contains("no longer counted as a fixed cost"), "{}", undo.text);
        assert_eq!(state.get_hidden_title(), "", "the line with Undo is where it is");
        assert_eq!(h.call("recurring.list", json!({}))["hidden"].as_array().unwrap().len(), 1);
        // Undo.
        state.invoke_undo(key.clone().into());
        hook::pump();
        assert_eq!(h.section(0)[1], ("item".to_owned(), "CloudVault".to_owned()));
        assert_eq!(h.call("recurring.list", json!({}))["hidden"].as_array().unwrap().len(), 0);
        // Hidden again, and the time of the undo line is up: it moves to the list of the payments that are not counted.
        state.invoke_row_action(key.clone().into(), 0);
        hook::pump();
        with_page(|p| p.expire(Instant::now() + UNDO_FOR + Duration::from_secs(1)));
        assert_eq!(h.section(0).len(), 1);
        assert_eq!(state.get_hidden_title(), "Hidden (1)");
        assert_eq!(state.get_hidden().row_data(0).unwrap().text, "Count again");
        assert!(state.get_per_month().contains("17,99"), "the totals leave it out: {}", state.get_per_month());
        state.invoke_count_again(key.into());
        hook::pump();
        assert_eq!(h.section(0).len(), 2);
        assert_eq!(state.get_hidden_title(), "");

        // Change category: all payments of the item and a rule for later ones, with the reach shown first.
        let subscriptions = h.category("expense");
        let key = h.key_of("StreamBox");
        state.invoke_row_action(key.clone().into(), 2);
        hook::pump();
        assert!(state.get_category_open());
        assert!(state.get_category_intro().contains("all 6 payments to StreamBox"), "{}", state.get_category_intro());
        assert_eq!(state.get_category_index(), 0, "uncategorised now");
        assert!(!state.get_category_changed());
        assert!(state.get_categories().row_count() > 2);
        state.invoke_category_picked(1, true);
        hook::pump();
        assert!(state.get_category_changed());
        assert!(state.get_reach().contains("The rule matches 6 payments in all."), "{}", state.get_reach());
        state.invoke_category_picked(1, false);
        assert_eq!(state.get_reach(), "");
        state.invoke_category_picked(1, true);
        state.invoke_category_save(1, true);
        assert!(state.get_category_busy());
        hook::pump();
        assert!(!state.get_category_open());
        let moved = h.call("transactions.list", json!({ "search": "StreamBox", "limit": 50 }));
        assert_eq!(moved["items"].as_array().unwrap().len(), 6);
        assert!(moved["items"].as_array().unwrap().iter().all(|t| t["categoryId"] == subscriptions));
        let rules = h.call("rules.list", json!({}));
        assert_eq!(rules.as_array().unwrap().len(), 1);
        assert_eq!(rules[0]["pattern"], "StreamBox");
        let stream = state.get_sections().row_data(0).unwrap().lines.row_data(0).unwrap();
        assert!(!stream.meta.contains("Uncategorised"), "the list is read again: {}", stream.meta);

        // Without a rule, and cancelling changes nothing.
        let key = h.key_of("Employer");
        state.invoke_row_action(key.into(), 2);
        hook::pump();
        state.invoke_category_close();
        assert!(!state.get_category_open());
        assert_eq!(h.call("rules.list", json!({})).as_array().unwrap().len(), 1);

        // Show payments: Transactions with the name in the search.
        let key = h.key_of("Employer");
        state.invoke_row_action(key.into(), 1);
        assert_eq!(h.ui.global::<ShellState>().get_page(), "transactions");
        assert_eq!(h.ui.global::<TransactionsState>().get_search(), "Employer");
    });
}

#[test]
fn the_assistant_is_told_how_many_items_there_are_and_the_totals() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.seed();
        h.open();
        let list = h.call("recurring.list", json!({}));
        let context = page_context().unwrap();
        assert_eq!(context["rowsTotal"], 3);
        assert_eq!(context["rows"].as_array().unwrap().len(), 3);
        assert_eq!(context["filters"]["monthlyFixedCostsCents"], list["monthlyOutCents"]);
        assert_eq!(context["filters"]["monthlyIncomeCents"], list["monthlyInCents"]);
        assert_eq!(context["filters"]["stillDueThisMonthCents"], list["dueThisMonthCents"]);
        assert!(kb_assistant::page_context::parse(&context).is_some(), "the context is valid for the assistant");
    });
}

#[test]
fn with_more_than_fifty_items_the_assistant_gets_fifty_rows_and_the_whole_count() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.seed();
        h.open();
        with_page(|p| {
            let mut st = p.st.borrow_mut();
            let item = st.summary.items[0].clone();
            let more: Vec<Item> = (0..57).map(|i| Item { key: format!("k{i}"), name: format!("Cost {i}"), ..item.clone() }).collect();
            st.summary.items = more;
        });
        let context = page_context().unwrap();
        assert_eq!(context["rows"].as_array().unwrap().len(), 50);
        assert_eq!(context["rowsTotal"], 57);
        let block = kb_assistant::page_context::page_context_block(&context).unwrap();
        assert!(block.contains("\"rowsShown\":50,\"rowsTotal\":57"), "{block}");
    });
}

#[test]
fn an_empty_book_says_so() {
    crate::testkit::run(|| {
        let h = Harness::new("light", "en");
        h.open();
        assert!(h.state().get_empty());
        assert_eq!(h.sections(), 0);
        assert_eq!(h.state().get_hidden_title(), "");
    });
}

/// The page with some life in it for the screenshots (`P5_SHOTS=dir P5_THEME=light|dark P5_LANG=en|de`).
#[test]
#[ignore = "writes screenshots: needs P5_SHOTS"]
fn screenshots() {
    crate::testkit::run(|| {
        let (Ok(dir), theme, lang) = (
            std::env::var("P5_SHOTS"),
            std::env::var("P5_THEME").unwrap_or("light".into()),
            std::env::var("P5_LANG").unwrap_or("en".into()),
        ) else {
            return;
        };
        let h = Harness::new(&theme, &lang);
        if lang == "de" {
            *h.ctl.fmt.borrow_mut() = Formats { decimal: ",".into(), group: ".".into(), date: "DD.MM.YYYY".into(), ..Formats::default() };
        }
        let expense = |i: usize| {
            let list = h.call("categories.list", json!({}));
            list.as_array().unwrap().iter().filter(|c| c["kind"] == "expense").nth(i).and_then(|c| c["id"].as_i64())
        };
        let income = Some(h.category("income"));
        h.monthly("Residentie Lindenhof", 1, &[-95_000; 6], 6, expense(0));
        h.monthly("Voltra Energie", 5, &[-11_800, -11_800, -11_800, -11_800, -11_800, -13_200], 6, expense(1));
        h.monthly("Netlink Internet", 8, &[-5_490; 6], 6, expense(2));
        h.monthly("StreamBox", 10, &[-1_399, -1_399, -1_399, -1_399, -1_399, -1_599], 6, expense(3));
        h.monthly("Melodia Music", 16, &[-1_099; 5], 5, expense(3));
        h.monthly("CloudVault", 20, &[-299; 5], 5, None);
        h.monthly("Northwind Logistics NV", 12, &[269_000; 6], 6, income);
        h.monthly("Old Gym Club", 3, &[-2_990; 3], 6, expense(4));
        h.open();
        shot::open(&h.window, &h.ui, 1440, 900, 1.0);
        let state = h.state();
        let out = |name: &str| std::path::PathBuf::from(&dir).join(format!("{name}-{theme}-{lang}.png"));
        let snap = |name: &str| {
            hook::pump();
            slint::platform::update_timers_and_animations();
            shot::write_png(&h.window, &out(name));
        };
        snap("recurring");
        let key = h.key_of("Old Gym Club");
        state.invoke_row_action(key.clone().into(), 0);
        hook::pump();
        snap("recurring-undo");
        with_page(|p| p.expire(Instant::now() + UNDO_FOR + Duration::from_secs(1)));
        state.set_hidden_open(true);
        snap("recurring-hidden");
        let key = h.key_of("StreamBox");
        state.invoke_row_action(key.into(), 2);
        hook::pump();
        state.invoke_category_picked(3, true);
        hook::pump();
        snap("recurring-category");
    });
}
