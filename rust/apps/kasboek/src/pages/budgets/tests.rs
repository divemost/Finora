//! The page against the real core on a temporary database: the budget of a category, the month, copying the last month, the
//! categories (add, rename, archive) and the rules (preview, create, edit, order, delete), driven through the callbacks of
//! `BudgetsState` the way the controls call them. There is no event loop in a test: the answers of the background calls come back
//! through the queue of `hook`, which the test empties (`pump`). Also here, ignored by default: the screenshots.
use super::*;
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::DateCheck;
use kb_service::{block_on, AppService, CoreService};
use kb_ui::shot;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use std::sync::Arc;

pub(super) mod hook {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::Mutex;

    type Job = Box<dyn FnOnce() + Send>;
    static OUTSTANDING: AtomicUsize = AtomicUsize::new(0);
    static CHANNEL: Mutex<Option<Sender<Job>>> = Mutex::new(None);

    thread_local! {
        static RX: RefCell<Option<Receiver<Job>>> = const { RefCell::new(None) };
    }

    pub fn install() {
        let (tx, rx) = channel();
        *CHANNEL.lock().unwrap() = Some(tx);
        RX.with(|r| *r.borrow_mut() = Some(rx));
    }

    pub fn active() -> bool {
        CHANNEL.lock().unwrap().is_some()
    }

    pub fn run(service: Arc<dyn AppService>, op: &'static str, input: Value, then: Box<dyn FnOnce(Res) + Send>) {
        OUTSTANDING.fetch_add(1, Ordering::SeqCst);
        let tx = CHANNEL.lock().unwrap().clone().expect("installed");
        std::thread::spawn(move || {
            let res = block_on(service.invoke(op, input));
            let _ = tx.send(Box::new(move || then(res)));
        });
    }

    /// Runs the answers that have arrived, until no call is outstanding (an answer may start the next call).
    pub fn pump() {
        loop {
            let job = RX.with(|r| r.borrow().as_ref().and_then(|rx| rx.recv_timeout(std::time::Duration::from_millis(20)).ok()));
            match job {
                Some(job) => {
                    job();
                    OUTSTANDING.fetch_sub(1, Ordering::SeqCst);
                }
                None if OUTSTANDING.load(Ordering::SeqCst) == 0 => break,
                None => {}
            }
        }
    }
}

struct Harness {
    ui: App,
    window: Rc<MinimalSoftwareWindow>,
    ctl: Rc<Ctl>,
    service: Arc<dyn AppService>,
}

impl Harness {
    fn new(theme: &str, lang: &str) -> Self {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let window = shot::install();
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: theme.into(), language: lang.into(), ..Prefs::default() };
        let cfg = Config {
            data_dir: std::env::temp_dir().join("kasboek-p3-test"),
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
        crate::pages::show(&self.ctl, &self.ui, "budgets");
        self.ui.global::<ShellState>().set_page("budgets".into());
        self.ui.set_screen("shell".into());
        hook::pump();
    }

    fn state(&self) -> BudgetsState<'_> {
        self.ui.global::<BudgetsState>()
    }

    fn call(&self, op: &'static str, input: Value) -> Value {
        block_on(self.service.invoke(op, input)).unwrap_or_else(|e| panic!("{op}: {}", e.message))
    }

    fn row(&self, i: usize) -> BudgetItem {
        self.state().get_rows().row_data(i).expect("row")
    }

    fn categories(&self) -> Vec<Value> {
        self.call("categories.list", json!({})).as_array().unwrap().clone()
    }

    fn rules(&self) -> Vec<Value> {
        self.call("rules.list", json!({})).as_array().unwrap().clone()
    }

    /// The debounced preview of the form fires after 250 ms.
    fn wait_for_preview(&self) {
        std::thread::sleep(std::time::Duration::from_millis(300));
        slint::platform::update_timers_and_animations();
        hook::pump();
    }

    fn transaction(&self, date: &str, cents: i64, desc: &str, who: Option<&str>, category: Option<i64>) {
        let mut input = json!({ "accountId": 1, "bookingDate": date, "amountCents": cents, "description": desc, "categoryId": category });
        if let Some(who) = who {
            input["counterpartyName"] = json!(who);
        }
        self.call("transactions.create", input);
    }

    fn first_expense(&self) -> (i64, String) {
        let c = self.categories().into_iter().find(|c| c["kind"] == "expense" && c["archived"] == false).expect("an expense category");
        (c["id"].as_i64().unwrap(), c["name"].as_str().unwrap().to_owned())
    }
}

#[test]
fn the_page_sets_budgets_manages_categories_and_rules() {
    let h = Harness::new("light", "en");
    let (food, food_name) = h.first_expense();
    h.transaction("2026-11-14", -4250, "SUPERMARKET", Some("Delhaize"), Some(food));
    h.transaction("2026-11-13", -1899, "BREAD", Some("Bakery"), None);
    h.transaction("2026-11-05", -899, "COFFEE", Some("Cafe"), None);
    h.open();
    let state = h.state();
    let expenses = h.call("budgets.list", json!({ "month": "2026-11" })).as_array().unwrap().len();
    assert_eq!(state.get_rows().row_count(), expenses);
    assert!(state.get_loaded() && state.get_show_empty_hint(), "no budget yet: the hint to copy last month");
    assert_eq!(state.get_month_label(), "November 2026");
    assert_eq!(h.row(0).name, food_name.as_str());
    assert!(h.row(0).spent.contains("42,50"), "{}", h.row(0).spent);
    assert_eq!(state.get_total_budget(), "—");
    assert!(h.row(0).left.is_empty() && !h.row(0).over);

    // A budget typed in the person's format; the row keeps its place and gets its left amount.
    state.invoke_set_budget(0, "100,00".into());
    hook::pump();
    assert_eq!(h.row(0).budget, "100,00");
    assert!(h.row(0).left.contains("57,50 left"), "{}", h.row(0).left);
    assert!(state.get_total_budget().contains("100,00") && !state.get_show_empty_hint());
    assert!(state.get_over_text().is_empty());
    let listed = h.call("budgets.list", json!({ "month": "2026-11" }));
    assert_eq!(listed[0]["budgetCents"], 10_000);

    // Over the budget: the row says so and the page names the category.
    state.invoke_set_budget(0, "20,00".into());
    hook::pump();
    assert!(h.row(0).over && h.row(0).left.contains("22,50 over"), "{}", h.row(0).left);
    assert!(state.get_over_text().contains(&food_name), "{}", state.get_over_text());

    // Text that is no amount changes nothing; an empty text takes the budget away.
    state.invoke_set_budget(0, "twenty".into());
    hook::pump();
    assert_eq!(h.call("budgets.list", json!({ "month": "2026-11" }))[0]["budgetCents"], 2_000);
    state.invoke_set_budget(0, "-5".into());
    hook::pump();
    assert_eq!(h.call("budgets.list", json!({ "month": "2026-11" }))[0]["budgetCents"], 2_000, "a negative budget is refused");
    state.invoke_set_budget(0, "".into());
    hook::pump();
    assert!(h.call("budgets.list", json!({ "month": "2026-11" }))[0]["budgetCents"].is_null());
    assert!(h.row(0).budget.is_empty() && state.get_show_empty_hint());
    state.invoke_set_budget(0, "150".into());
    hook::pump();

    // Another month: nothing spent, nothing budgeted; the last month's budgets can be copied.
    state.invoke_month_changed(2026, 12);
    hook::pump();
    assert_eq!(state.get_month_label(), "December 2026");
    assert!(state.get_show_empty_hint() && h.row(0).budget.is_empty() && h.row(0).spent.contains("0,00"));
    state.invoke_copy_previous();
    hook::pump();
    assert_eq!(h.row(0).budget, "150,00");
    assert!(!state.get_show_empty_hint());
    state.invoke_month_changed(2026, 11);
    hook::pump();

    // Categories: add, a name that exists, rename, archive and restore.
    state.invoke_categories_clicked();
    hook::pump();
    assert_eq!(state.get_dialog(), "categories");
    let before = h.categories().len();
    assert_eq!(state.get_categories().row_count(), before);
    state.set_new_name("Pets".into());
    state.invoke_category_add("Pets".into(), 0);
    hook::pump();
    assert_eq!(state.get_categories().row_count(), before + 1);
    assert!(state.get_new_name().is_empty(), "a name that was added is gone from the field");
    state.set_new_name("pets".into());
    state.invoke_category_add("pets".into(), 0);
    hook::pump();
    assert_eq!(state.get_new_name(), "pets", "refused: the name stays to be changed");
    assert_eq!(h.categories().len(), before + 1);
    let at = |name: &str| {
        (0..state.get_categories().row_count()).find(|i| state.get_categories().row_data(*i).unwrap().name == name).expect(name)
    };
    let pets = at("Pets");
    state.invoke_category_rename(pets as i32);
    assert_eq!((state.get_dialog().as_str(), state.get_rename_start().as_str()), ("rename", "Pets"));
    state.invoke_rename_cancel();
    assert_eq!(state.get_dialog(), "categories");
    state.invoke_category_rename(pets as i32);
    state.invoke_rename_submit("Pet care".into());
    hook::pump();
    assert_eq!(state.get_dialog(), "categories");
    assert!(h.categories().iter().any(|c| c["name"] == "Pet care"));
    assert_eq!(state.get_categories().row_data(pets).unwrap().name, "Pet care");
    state.invoke_category_toggle(pets as i32);
    hook::pump();
    assert!(state.get_categories().row_data(pets).unwrap().archived);
    assert_eq!(state.get_categories().row_data(pets).unwrap().archive_text, "Restore");
    assert!(h.categories().iter().any(|c| c["name"] == "Pet care" && c["archived"] == true));
    state.invoke_dialog_close();
    hook::pump();
    assert_eq!(state.get_dialog(), "");
    assert_eq!(state.get_rows().row_count(), expenses, "an archived category is not in the month");
    state.invoke_categories_clicked();
    hook::pump();
    state.invoke_category_toggle(pets as i32);
    hook::pump();
    state.invoke_dialog_close();
    hook::pump();
    assert_eq!(state.get_rows().row_count(), expenses + 1, "restored: it is back");

    // Rules: the preview follows what is typed, creating applies the rule to what is uncategorised.
    state.invoke_rules_clicked();
    hook::pump();
    assert_eq!((state.get_dialog().as_str(), state.get_rules().row_count()), ("rules", 0));
    state.invoke_rule_new();
    hook::pump();
    assert_eq!(state.get_dialog(), "rule-form");
    assert!(!state.get_rule_editing() && state.get_rule_categories().row_count() > 0);
    state.invoke_rule_changed("Bakery".into(), 0, 0, 0);
    h.wait_for_preview();
    assert!(state.get_rule_preview().contains("Matches 1 transaction, 1 of them without a category"), "{}", state.get_rule_preview());
    state.invoke_rule_changed("B".into(), 0, 0, 0);
    h.wait_for_preview();
    assert!(state.get_rule_preview().is_empty(), "one character is too short to ask");
    state.invoke_rule_save("B".into(), 0, 0, 0, true);
    hook::pump();
    assert_eq!(state.get_dialog(), "rule-form", "too short: nothing is sent");
    state.invoke_rule_save("Bakery".into(), 0, 0, 0, false);
    hook::pump();
    assert_eq!(state.get_dialog(), "rules");
    assert_eq!(state.get_rules().row_count(), 1);
    let rule = state.get_rules().row_data(0).unwrap();
    assert_eq!(
        (rule.when.as_str(), rule.pattern_shown.as_str(), rule.category.as_str()),
        ("Counterparty contains", "Bakery", food_name.as_str())
    );
    let bread = h.call("transactions.list", json!({ "search": "BREAD" }));
    assert!(bread["items"][0]["categoryId"].is_null(), "created without applying");

    // Edit: another text, and this time apply it.
    state.invoke_rule_edit(0);
    hook::pump();
    assert!(state.get_rule_editing() && state.get_rule_pattern_start() == "Bakery");
    state.invoke_rule_save("Bakery".into(), 0, 0, 0, true);
    hook::pump();
    assert_eq!(state.get_dialog(), "rules");
    assert_eq!(h.rules().len(), 1, "the rule was changed, not added");
    let bread = h.call("transactions.list", json!({ "search": "BREAD" }));
    assert_eq!(bread["items"][0]["categoryId"], food, "applied to the uncategorised transaction");

    // Order, an account number (masked until the eye is held), delete with a question first.
    state.invoke_rule_new();
    hook::pump();
    state.invoke_rule_save("BE68 5390 0754 7034".into(), 3, 0, 0, true);
    hook::pump();
    assert_eq!(state.get_rules().row_count(), 2);
    let iban = state.get_rules().row_data(1).unwrap();
    assert_eq!((iban.pattern_hidden.as_str(), iban.pattern_shown.as_str()), ("•••• •••• •••• 7034", "BE68 5390 0754 7034"));
    assert!(iban.can_up && !iban.can_down);
    assert!(!state.get_rules().row_data(0).unwrap().can_up);
    state.invoke_rule_move(1, -1);
    hook::pump();
    assert_eq!(h.rules()[0]["field"], "iban", "the account number rule is first now");
    assert_eq!(state.get_rules().row_data(0).unwrap().when, "Account number (IBAN) is");
    state.invoke_rule_delete(0);
    assert_eq!(state.get_dialog(), "rule-delete");
    assert!(state.get_rule_delete_message().contains("Delete the rule"), "{}", state.get_rule_delete_message());
    assert!(!state.get_rule_delete_message().contains("BE68"), "the question does not show the number");
    state.invoke_rules_back();
    assert_eq!((state.get_dialog().as_str(), h.rules().len()), ("rules", 2), "cancelled: still there");
    state.invoke_rule_delete(0);
    state.invoke_rule_delete_confirmed();
    hook::pump();
    assert_eq!((state.get_dialog().as_str(), h.rules().len(), state.get_rules().row_count()), ("rules", 1, 1));
    assert_eq!(h.rules()[0]["pattern"], "Bakery");
}

/// The page with some life in it for the screenshots (`P3_SHOTS=dir P3_THEME=light|dark P3_LANG=en|de`).
#[test]
#[ignore = "writes screenshots: needs P3_SHOTS"]
fn screenshots() {
    let (Ok(dir), theme, lang) =
        (std::env::var("P3_SHOTS"), std::env::var("P3_THEME").unwrap_or("light".into()), std::env::var("P3_LANG").unwrap_or("en".into()))
    else {
        return;
    };
    let h = Harness::new(&theme, &lang);
    let expense: Vec<i64> = h.categories().iter().filter(|c| c["kind"] == "expense").filter_map(|c| c["id"].as_i64()).collect();
    let spend = [
        (39_200, "Delhaize"),
        (95_000, "Landlord"),
        (17_400, "Cafe Central"),
        (12_250, "NMBS"),
        (9_340, "Cinema"),
        (5_190, "Pharmacy"),
        (1_599, "Streaming"),
    ];
    for (i, (cents, who)) in spend.into_iter().enumerate() {
        h.transaction("2026-11-10", -cents, &format!("{who} NOVEMBER"), Some(who), Some(expense[i]));
    }
    h.transaction("2026-11-12", -2_300, "BAKERY BREAD", Some("Bakery Janssens"), None);
    h.transaction("2026-11-12", -1_450, "BAKERY CAKE", Some("Bakery Janssens"), None);
    for (i, cents) in [(0, 45_000), (2, 12_000), (3, 15_000), (4, 11_000), (5, 7_000), (6, 3_500)] {
        h.call("budgets.set", json!({ "categoryId": expense[i], "month": "2026-11", "amountCents": cents }));
    }
    for (field, pattern, i) in
        [("counterparty", "Delhaize", 0), ("counterparty", "NMBS", 3), ("description", "STREAMING", 6), ("iban", "BE68 5390 0754 7034", 1)]
    {
        h.call("rules.create", json!({ "field": field, "pattern": pattern, "categoryId": expense[i], "applyToExisting": false }));
    }
    h.open();
    shot::open(&h.window, &h.ui, 1440, 900, 1.0);
    let state = h.state();
    let out = |name: &str| std::path::PathBuf::from(&dir).join(format!("{name}-{theme}-{lang}.png"));
    let snap = |name: &str| {
        hook::pump();
        slint::platform::update_timers_and_animations();
        shot::write_png(&h.window, &out(name));
    };
    snap("budgets");
    state.invoke_categories_clicked();
    snap("categories");
    state.invoke_dialog_close();
    state.invoke_rules_clicked();
    snap("rules");
    state.invoke_rule_new();
    hook::pump();
    state.invoke_rule_changed("Bakery".into(), 0, 0, 0);
    h.wait_for_preview();
    snap("rule-form");
    state.invoke_rules_back();
    state.invoke_dialog_close();
    state.invoke_month_changed(2026, 12);
    snap("empty-month");
}
