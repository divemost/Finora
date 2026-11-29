//! The page against the real core on a temporary database: filter, edit, split, bulk categorise, delete, rule from a row and
//! transfers, driven through the callbacks of `TransactionsState` the way the controls call them. There is no event loop in a
//! test: the answers of the background calls come back through the queue of `hook`, which the test empties (`pump`).
//! Also here, ignored by default (they need a release build): the 500,000-row scroll measurement and the screenshots.
use super::*;
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::testkit::hook;
use crate::DateCheck;
use kb_service::{block_on, AppService, CoreService};
use kb_ui::shot;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::Model;
use std::sync::Arc;

pub(super) struct Harness {
    pub ui: App,
    pub window: Rc<MinimalSoftwareWindow>,
    pub ctl: Rc<Ctl>,
    pub service: Arc<dyn AppService>,
}

impl Harness {
    pub fn new(service: Arc<dyn AppService>, theme: &str, lang: &str) -> Self {
        let window = crate::testkit::window();
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: theme.into(), language: lang.into(), ..Prefs::default() };
        let cfg = Config {
            data_dir: std::env::temp_dir().join("finora-p1-test"),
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

    pub fn open(&self) {
        crate::pages::show(&self.ctl, &self.ui, "transactions");
        self.ui.global::<crate::ShellState>().set_page("transactions".into());
        self.ui.set_screen("shell".into());
        hook::pump();
    }

    pub fn state(&self) -> TransactionsState<'_> {
        self.ui.global::<TransactionsState>()
    }

    pub fn call(&self, op: &'static str, input: Value) -> Value {
        block_on(self.service.invoke(op, input)).unwrap_or_else(|e| panic!("{op}: {}", e.message))
    }

    pub fn rows(&self) -> usize {
        self.state().get_rows().row_count()
    }

    /// The labels of the first `n` rows (what a screen reader reads).
    pub fn labels(&self, n: usize) -> Vec<String> {
        let rows = self.state().get_rows();
        (0..n.min(rows.row_count())).filter_map(|i| rows.row_data(i)).map(|r| r.label.to_string()).collect()
    }

    pub fn list(&self, extra: Value) -> Value {
        let mut input = json!({ "limit": 500 });
        input.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        self.call("transactions.list", input)
    }
}

/// Two accounts' worth of transactions made through the operations.
fn household(h: &Harness) {
    let day = |n: u32| format!("2026-11-{n:02}");
    for (acct, date, cents, desc, who, cat) in [
        (1, 14, -4250, "CARD 1234 SUPERMARKET", Some("Delhaize"), Some(1)),
        (1, 13, -1899, "BAKERY", Some("Bakery"), None),
        (1, 12, 250000, "SALARY", Some("Employer"), Some(15)),
        (1, 10, -50000, "TO SAVINGS", None, None),
        (2, 10, 50000, "FROM CURRENT", None, None),
        (1, 5, -899, "COFFEE", Some("Cafe"), None),
    ] {
        let mut input =
            json!({ "accountId": acct, "bookingDate": day(date), "amountCents": cents, "description": desc, "categoryId": cat });
        if let Some(who) = who {
            input["counterpartyName"] = json!(who);
        }
        h.call("transactions.create", input);
    }
}

#[test]
fn the_page_filters_edits_splits_categorises_deletes_and_makes_rules() {
    crate::testkit::run(|| {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, "light", "en");
        household(&h);
        h.open();
        let state = h.state();
        assert_eq!(h.rows(), 6);
        assert!(state.get_summary().contains("6 transactions"), "{}", state.get_summary());
        assert!(state.get_summary().contains("In"), "{}", state.get_summary());
        let first = h.labels(1).remove(0);
        assert!(
            first.contains("14/11/2026") && first.contains("Delhaize") && !first.contains("Uncategorised") && first.contains("minus"),
            "{first}"
        );

        // Filter: direction, account, search, month, clear.
        state.invoke_direction_picked(2);
        hook::pump();
        assert_eq!(h.rows(), 4);
        state.invoke_account_picked(2);
        hook::pump();
        assert_eq!(h.rows(), 0, "no money out of the savings account");
        assert!(state.get_filter_active() && state.get_can_save_search());
        state.invoke_clear_filters();
        hook::pump();
        assert_eq!(h.rows(), 6);
        state.set_search("coffee".into());
        state.invoke_search_edited("coffee".into());
        std::thread::sleep(std::time::Duration::from_millis(300));
        slint::platform::update_timers_and_animations();
        hook::pump();
        assert_eq!(h.rows(), 1);
        state.invoke_clear_filters();
        hook::pump();

        // Saved search: save by name, it shows as the current one, delete it.
        state.invoke_category_picked(1);
        hook::pump();
        assert_eq!(h.rows(), 4, "uncategorised");
        state.invoke_save_search();
        assert_eq!(state.get_prompt_kind(), "search");
        state.invoke_prompt_submit("No category".into());
        hook::pump();
        assert!(state.get_has_current_search() && !state.get_can_save_search());
        let saved = h.call("settings.get", json!({}));
        assert_eq!(saved["savedSearches"][0]["filter"], json!({ "categoryId": "none" }));
        state.invoke_clear_filters();
        hook::pump();
        state.invoke_saved_picked(0);
        hook::pump();
        assert_eq!(h.rows(), 4);
        state.invoke_delete_search();
        hook::pump();
        assert!(!state.get_has_current_search());
        state.invoke_clear_filters();
        hook::pump();

        // Edit: row 0 (the supermarket) gets a note, another amount and another date.
        state.invoke_activated(0);
        assert!(state.get_edit_open());
        assert_eq!(state.get_edit_amount(), "-42,50");
        assert!(state.get_edit_info().is_empty());
        state.invoke_edit_save(
            0,
            "2026-11-14".into(),
            "-45,00".into(),
            "Delhaize".into(),
            "CARD 1234 SUPERMARKET".into(),
            1,
            "weekly".into(),
        );
        hook::pump();
        assert!(!state.get_edit_open());
        let items = h.list(json!({ "search": "SUPERMARKET" }));
        assert_eq!(items["items"][0]["amountCents"], -4500);
        assert_eq!(items["items"][0]["notes"], "weekly");

        // Create one: the account list is the page's, the amount parsed in the person's format.
        state.invoke_add_clicked();
        assert!(state.get_edit_new());
        state.invoke_edit_save(0, "2026-11-15".into(), "-3,20".into(), "".into(), "NEWSPAPER".into(), 0, "".into());
        hook::pump();
        assert_eq!(h.rows(), 7);
        assert_eq!(h.list(json!({ "search": "NEWSPAPER" }))["total"], 1);

        // Split: the newspaper row (row 0, newest) over two categories; the parts have to add up.
        state.invoke_activated(0);
        state.invoke_split_start();
        assert!(state.get_split_open() && !state.get_split_valid());
        state.invoke_split_amount(0, "-2,00".into());
        state.invoke_split_amount(1, "-1,00".into());
        assert!(state.get_split_status().contains("still to divide"), "{}", state.get_split_status());
        state.invoke_split_amount(1, "-1,20".into());
        assert!(state.get_split_valid() && state.get_split_balanced());
        state.invoke_split_category(0, 2);
        state.invoke_split_category(1, 3);
        state.invoke_split_save();
        hook::pump();
        let newspaper = &h.list(json!({ "search": "NEWSPAPER" }))["items"][0];
        assert_eq!(newspaper["splitCount"], 2);
        assert!(h.labels(1)[0].contains("split in 2"));

        // Bulk categorise: rows 1 and 2 (shift-range), with a rule offered for a single row afterwards.
        state.invoke_select(1, false, false);
        state.invoke_select(2, true, false);
        assert_eq!(state.get_selected_count(), 2);
        assert!(state.get_selected_text().contains("2 selected"));
        state.invoke_bulk_category(1);
        hook::pump();
        let bakery = h.list(json!({ "search": "BAKERY" }))["items"][0]["categoryId"].clone();
        assert!(bakery.is_i64(), "categorised");
        assert_eq!(h.list(json!({ "search": "SUPERMARKET" }))["items"][0]["categoryId"], bakery, "the same first category of the list");
        assert_eq!(h.list(json!({ "search": "SALARY" }))["items"][0]["categoryId"], 15, "not selected: unchanged");
        assert_eq!(state.get_selected_count(), 0);
        assert!(state.get_suggest_text().is_empty(), "two rows: no rule offered");
        state.invoke_select(3, false, false);
        state.invoke_bulk_category(1);
        hook::pump();
        assert!(state.get_suggest_text().contains("Always put"), "{}", state.get_suggest_text());
        state.invoke_suggest_dismiss();

        // Rule from a row: preview, create (applies to the uncategorised ones with that name).
        state.invoke_select(0, false, false);
        state.invoke_row_action(0, 2);
        assert!(state.get_rule_open());
        hook::pump();
        assert!(state.get_rule_preview().contains("transactions match"), "{}", state.get_rule_preview());
        state.invoke_rule_create(state.get_rule_pattern(), 0);
        hook::pump();
        assert!(!state.get_rule_open());
        assert_eq!(h.call("rules.list", json!({})).as_array().unwrap().len(), 1);

        // Transfers: the two halves of 500,00 are found and paired; unpairing is in the edit dialog.
        state.invoke_transfers_clicked();
        hook::pump();
        assert_eq!(state.get_transfers().row_count(), 1);
        assert!(!state.get_transfers_pair_enabled() || state.get_transfers().row_data(0).unwrap().checked);
        state.invoke_transfer_toggled(0, true);
        state.invoke_transfers_pair();
        hook::pump();
        assert!(!state.get_transfers_open());
        let paired = h.list(json!({ "search": "FROM CURRENT" }));
        assert!(paired["items"][0]["transferAccount"].is_string());

        // Delete: asked first, then gone.
        let before = h.rows();
        state.invoke_select(0, false, false);
        state.invoke_bulk_delete();
        assert!(state.get_delete_open());
        assert!(state.get_delete_message().contains("Delete this transaction?"));
        state.invoke_delete_cancelled();
        assert_eq!(h.rows(), before);
        state.invoke_bulk_delete();
        state.invoke_delete_confirmed();
        hook::pump();
        assert_eq!(h.rows(), before - 1);
        assert_eq!(state.get_selected_count(), 0);
    });
}

fn percentile(samples: &mut [std::time::Duration], p: f64) -> std::time::Duration {
    samples.sort();
    samples[((samples.len() as f64 * p).ceil() as usize).clamp(1, samples.len()) - 1]
}

/// 500,000 transactions in the core, the real page and `PagedModel`: scrolling the table frame by frame, with the answers of
/// the background reads applied between frames as the event loop does. `cargo test --release -p finora -- --ignored scroll_500k --nocapture`.
#[test]
#[ignore = "seeds 500,000 transactions and measures frames: run in release"]
fn scroll_500k() {
    crate::testkit::run(|| {
        use kb_db::Store;
        use std::time::{Duration, Instant};
        const ROWS: u32 = 500_000;
        let service = Arc::new(CoreService::temporary(true).expect("service"));
        let script = format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {ROWS})
         INSERT INTO transactions (account_id, booking_date, amount_cents, currency, description, counterparty_name, category_id, fingerprint)
         SELECT 1 + i % 2, date('2026-11-15', '-' || (i / 700) || ' days'),
                CASE WHEN i % 5 = 2 THEN (i * 7919) % 250000 + 1 ELSE -((i * 7919) % 250000 + 1) END,
                'EUR', 'Payment no. ' || i, CASE i % 4 WHEN 0 THEN 'Supermarket' WHEN 1 THEN 'Landlord' WHEN 2 THEN 'Employer' ELSE 'Bakery' END,
                CASE WHEN i % 4 = 3 THEN NULL ELSE 1 + i % 10 END, 'seed-' || i
         FROM n"
    );
        service.with_core(move |w| w.core().db().expect("unlocked").execute_script(&script).expect("seed")).expect("worker");
        let h = Harness::new(service, "light", "en");
        let opened = Instant::now();
        h.open();
        println!("page opened with the first rows in {:.2?}; rows {}", opened.elapsed(), h.rows());
        assert_eq!(h.rows(), ROWS as usize);
        shot::open(&h.window, &h.ui, 1440, 900, 1.0);
        shot::pixels(&h.window);
        let state = h.state();
        let frame = |y: f32| {
            let start = Instant::now();
            hook::poll();
            state.set_scroll_y(y);
            shot::pixels(&h.window);
            start.elapsed()
        };
        let (mut slow, mut fast, mut jumps) = (Vec::new(), Vec::new(), Vec::new());
        let mut y = 0.0_f32;
        for _ in 0..300 {
            y -= 41.0;
            slow.push(frame(y));
        }
        for _ in 0..500 {
            y -= 3.0 * 41.0;
            fast.push(frame(y));
        }
        let mut seed = 12_345_u64;
        for _ in 0..100 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let row = (seed >> 33) as usize % (ROWS as usize - 20);
            jumps.push(frame(-(row as f32) * 41.0));
        }
        let before = Instant::now();
        hook::pump();
        println!("the reads still on their way when scrolling ended took {:.2?} more", before.elapsed());
        let mut worst = Duration::ZERO;
        for (name, s) in [("1 row per frame", &mut slow), ("3 rows per frame", &mut fast), ("jump to a random place", &mut jumps)] {
            let (p50, p95, max) = (percentile(s, 0.5), percentile(s, 0.95), *s.iter().max().unwrap());
            println!("{name:<24} frames {:>4}  p50 {p50:>9.2?}  p95 {p95:>9.2?}  max {max:>9.2?}", s.len());
            worst = worst.max(p95);
        }
        let budget = if cfg!(debug_assertions) { Duration::from_millis(250) } else { Duration::from_millis(16) };
        assert!(worst <= budget, "p95 {worst:?} over {budget:?}");
    });
}

/// A household with some life in it for the screenshots (`P1_SHOTS=dir P1_THEME=light|dark P1_LANG=en|de`).
#[test]
#[ignore = "writes screenshots: needs P1_SHOTS"]
fn screenshots() {
    crate::testkit::run(|| {
        let (Ok(dir), theme, lang) = (
            std::env::var("P1_SHOTS"),
            std::env::var("P1_THEME").unwrap_or("light".into()),
            std::env::var("P1_LANG").unwrap_or("en".into()),
        ) else {
            return;
        };
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, &theme, &lang);
        let merchants = [
            ("Delhaize", "CARD PAYMENT DELHAIZE 4411", -4250, 1),
            ("Landlord", "STANDING ORDER RENT", -85000, 2),
            ("Employer", "SALARY NOVEMBER", 285000, 15),
            ("Cafe Central", "COFFEE", -420, 7),
            ("Proximus", "INVOICE 2026-11", -5490, 4),
            ("Bakery", "BREAD", -1899, 1),
        ];
        for i in 0..48u32 {
            let (who, desc, cents, cat) = merchants[i as usize % merchants.len()];
            h.call(
            "transactions.create",
            json!({ "accountId": 1 + i % 2, "bookingDate": format!("2026-11-{:02}", 14 - i / 4), "amountCents": cents - (i as i64) * 13, "description": desc, "counterpartyName": who, "categoryId": if i % 5 == 3 { Value::Null } else { json!(cat) } }),
        );
        }
        h.call(
            "transactions.create",
            json!({ "accountId": 1, "bookingDate": "2026-11-09", "amountCents": -20000, "description": "TO SAVINGS" }),
        );
        h.call(
            "transactions.create",
            json!({ "accountId": 2, "bookingDate": "2026-11-09", "amountCents": 20000, "description": "FROM CURRENT" }),
        );
        h.call("searches.save", json!({ "name": "Rent", "filter": { "search": "rent" } }));
        let salary = h.list(json!({ "search": "SALARY", "limit": 1 }))["items"][0].clone();
        let total = salary["amountCents"].as_i64().unwrap();
        h.call("transactions.split", json!({ "id": salary["id"], "parts": [{ "categoryId": 15, "amountCents": total - 34800 }, { "categoryId": 16, "amountCents": 34800 }] }));
        h.open();
        shot::open(&h.window, &h.ui, 1440, 900, 1.0);
        let state = h.state();
        let out = |name: &str| std::path::PathBuf::from(&dir).join(format!("{name}-{theme}-{lang}.png"));
        let snap = |name: &str| {
            hook::pump();
            slint::platform::update_timers_and_animations();
            shot::write_png(&h.window, &out(name));
        };
        snap("list");
        state.invoke_select(1, false, false);
        state.invoke_select(3, true, false);
        snap("selected");
        state.invoke_select(0, false, false);
        state.invoke_clear_filters();
        state.set_search("rent".into());
        state.invoke_search_edited("rent".into());
        std::thread::sleep(std::time::Duration::from_millis(300));
        slint::platform::update_timers_and_animations();
        snap("filtered");
        state.invoke_clear_filters();
        hook::pump();
        state.invoke_activated(0);
        snap("edit");
        state.invoke_edit_close();
        state.invoke_transfers_clicked();
        snap("transfers");
        state.invoke_transfers_close();
        state.invoke_select(2, false, false);
        state.invoke_row_action(2, 2);
        snap("rule");
    });
}

fn archive(h: &Harness, id: i64) {
    h.call("accounts.update", json!({ "id": id, "archived": true }));
}

#[test]
fn archived_accounts_stay_in_the_list_and_keep_their_transactions_when_edited() {
    crate::testkit::run(|| {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, "light", "en");
        household(&h);
        archive(&h, 2);
        h.open();
        let state = h.state();
        assert_eq!(h.rows(), 6, "the archived account's transaction is listed");
        let names: Vec<String> = state.get_accounts().iter().map(|n| n.to_string()).collect();
        assert!(names.last().unwrap().ends_with("(Archived)") && !names[1].contains("Archived"), "{names:?}");

        // Editing a transaction of the archived account shows that account and does not move it.
        let tx = h.list(json!({ "accountId": 2 }))["items"][0].clone();
        let row = h.list(json!({}))["items"].as_array().unwrap().iter().position(|t| t["id"] == tx["id"]).unwrap();
        state.invoke_activated(row as i32);
        assert!(state.get_edit_open());
        let accounts: Vec<String> = state.get_edit_accounts().iter().map(|n| n.to_string()).collect();
        assert_eq!(accounts.len(), names.len() - 1, "the active accounts and its own");
        assert_eq!(accounts[state.get_edit_account() as usize], names.last().unwrap().trim_end_matches(" (Archived)"));
        state.invoke_edit_save(
            state.get_edit_account(),
            "2026-11-10".into(),
            "500,00".into(),
            "".into(),
            "FROM CURRENT".into(),
            0,
            "".into(),
        );
        hook::pump();
        let kept = h.list(json!({ "accountId": 2 }));
        assert_eq!(kept["items"].as_array().unwrap().len(), 1);
        assert_eq!(kept["items"][0]["id"], tx["id"]);
    });
}

#[test]
fn an_intent_filters_to_an_archived_account_or_opens_a_new_transaction_in_one() {
    crate::testkit::run(|| {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, "light", "en");
        household(&h);
        archive(&h, 2);
        let visa =
            h.call("accounts.create", json!({ "name": "Visa card", "kind": "credit_card", "currency": "EUR" }))["id"].as_i64().unwrap();
        h.open();
        let state = h.state();
        open_with(&h.ctl, Intent::Account(2));
        hook::pump();
        assert_eq!(h.rows(), 1);
        assert_eq!(state.get_account_index(), 3, "the archived account is the last of the list");

        open_with(&h.ctl, Intent::NewIn(visa));
        hook::pump();
        assert!(state.get_edit_open() && state.get_edit_new());
        let accounts: Vec<String> = state.get_edit_accounts().iter().map(|n| n.to_string()).collect();
        assert_eq!(accounts[state.get_edit_account() as usize], "Visa card");
    });
}

#[test]
fn a_new_transaction_is_never_opened_in_another_account_than_asked() {
    crate::testkit::run(|| {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, "light", "en");
        h.open();
        let state = h.state();
        // An account made after the page read its lookups is found by reading them once more.
        let late = h.call("accounts.create", json!({ "name": "Late", "kind": "current", "currency": "EUR" }))["id"].as_i64().unwrap();
        open_with(&h.ctl, Intent::NewIn(late));
        hook::pump();
        assert!(state.get_edit_open() && state.get_edit_new());
        let accounts: Vec<String> = state.get_edit_accounts().iter().map(|n| n.to_string()).collect();
        assert_eq!(accounts[state.get_edit_account() as usize], "Late");

        // One that does not exist opens nothing.
        state.invoke_edit_close();
        open_with(&h.ctl, Intent::NewIn(9_999));
        hook::pump();
        assert!(!state.get_edit_open());
    });
}

#[test]
fn add_with_no_active_account_opens_the_account_form_and_then_the_transaction_in_it() {
    crate::testkit::run(|| {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, "light", "en");
        for id in 1..=2 {
            archive(&h, id);
        }
        h.open();
        let state = h.state();
        assert!(state.get_can_add());
        state.invoke_add_clicked();
        hook::pump();
        let form = h.ui.global::<crate::AccountFormState>();
        assert!(form.get_dialog_open() && !state.get_edit_open());
        assert_eq!(form.get_intro(), "Transactions belong to an account. Add that account first.");
        form.set_name("Fresh".into());
        form.invoke_form_edited();
        form.invoke_save();
        hook::pump();
        assert!(!form.get_dialog_open() && state.get_edit_open() && state.get_edit_new());
        let accounts: Vec<String> = state.get_edit_accounts().iter().map(|n| n.to_string()).collect();
        assert_eq!(accounts, ["Fresh"]);
    });
}

#[test]
fn the_first_transaction_by_hand_offers_the_overview_and_the_next_does_not() {
    crate::testkit::run(|| {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, "light", "en");
        h.open();
        let state = h.state();
        state.invoke_add_clicked();
        hook::pump();
        state.invoke_edit_save(0, "2026-10-20".into(), "-3,20".into(), "".into(), "NEWSPAPER".into(), 0, "".into());
        hook::pump();
        let toasts = h.ui.get_action_toasts();
        assert_eq!(toasts.row_count(), 1);
        let toast = toasts.row_data(0).unwrap();
        assert_eq!((toast.message.as_str(), toast.action.as_str()), ("Your overview is ready", "Show"));
        assert_eq!(h.call("prefs.get", json!({}))["firstTipDone"], false);
        assert!(h.ui.global::<crate::Ov>().get_first_tip_visible());

        // Show goes to the month of the transaction.
        h.ui.invoke_toast_action(toast.id);
        assert_eq!(h.ui.global::<crate::ShellState>().get_page(), "overview");
        assert_eq!(h.ctl.shown_month(), (2026, 10));
        assert_eq!(h.ui.get_action_toasts().row_count(), 0);

        // The book has data now: the next transaction is no first one.
        h.open();
        state.invoke_add_clicked();
        hook::pump();
        state.invoke_edit_save(0, "2026-10-21".into(), "-1,00".into(), "".into(), "TEA".into(), 0, "".into());
        hook::pump();
        assert_eq!(h.ui.get_action_toasts().row_count(), 0);
    });
}
