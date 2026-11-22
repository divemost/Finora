//! The page against the real core on a temporary database: the cards with their progress, a goal by hand and one that follows an
//! account (create, edit, delete after the question), driven through the callbacks of `GoalsState` the way the controls call them.
//! There is no event loop in a test: the answers of the background calls come back through the queue of `hook`, which the test
//! empties (`pump`). Also here, ignored by default: the screenshots.
use super::*;
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::{DateCheck, ShellState};
use kb_service::{block_on, AppService, CoreService};
use kb_ui::shot;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::Model;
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

/// The window system of Slint is one per process: the tests of a page run one after the other.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Harness {
    _serial: std::sync::MutexGuard<'static, ()>,
    ui: App,
    window: Rc<MinimalSoftwareWindow>,
    ctl: Rc<Ctl>,
    service: Arc<dyn AppService>,
}

impl Harness {
    fn new(theme: &str, lang: &str) -> Self {
        let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let window = shot::install();
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: theme.into(), language: lang.into(), ..Prefs::default() };
        let cfg = Config {
            data_dir: std::env::temp_dir().join("kasboek-p5-test"),
            today: (2026, 11, 15),
            #[cfg(feature = "dev-start")]
            fake_device: false,
            caption_inset: 148.0,
            device_in_service: false,
        };
        let ctl = Ctl::attach(&ui, service.clone(), cfg, &prefs);
        ctl.set_theme(&ui, theme == "dark");
        hook::install();
        Self { _serial: serial, ui, window, ctl, service }
    }

    fn open(&self) {
        crate::pages::show(&self.ctl, &self.ui, "goals");
        self.ui.global::<ShellState>().set_page("goals".into());
        self.ui.set_screen("shell".into());
        hook::pump();
    }

    fn state(&self) -> GoalsState<'_> {
        self.ui.global::<GoalsState>()
    }

    fn call(&self, op: &'static str, input: Value) -> Value {
        block_on(self.service.invoke(op, input)).unwrap_or_else(|e| panic!("{op}: {}", e.message))
    }

    fn cards(&self) -> Vec<GoalCard> {
        self.state().get_cards().iter().collect()
    }

    fn goals(&self) -> Vec<Value> {
        self.call("goals.list", json!({})).as_array().unwrap().clone()
    }
}

#[test]
fn the_page_creates_edits_tracks_and_deletes_goals() {
    let h = Harness::new("light", "en");
    h.open();
    let state = h.state();
    assert!(state.get_loaded());
    assert!(h.cards().is_empty(), "the empty state shows");

    // New goal by hand: the amounts are typed in the person's format; the date is optional.
    state.invoke_add_clicked();
    hook::pump();
    assert!(state.get_edit_open() && state.get_edit_new());
    assert_eq!(state.get_edit_title(), "New goal");
    assert_eq!(state.get_edit_accounts().row_count(), 3, "by hand and two accounts");
    assert_eq!(state.get_edit_accounts().row_data(0).unwrap(), "I keep it up to date myself");
    assert_eq!(state.get_edit_accounts().row_data(1).unwrap(), "The balance of Everyday account");
    assert!(!state.invoke_target_ok("".into()) && !state.invoke_target_ok("0".into()) && state.invoke_target_ok("3.200,00".into()));
    assert!(state.invoke_saved_ok("".into()) && !state.invoke_saved_ok("-5".into()) && state.invoke_saved_ok("1.240,00".into()));
    state.invoke_edit_save("Summer trip".into(), "3.200,00".into(), "2027-06-01".into(), 0, "1.240,00".into());
    assert!(state.get_edit_busy());
    hook::pump();
    assert!(!state.get_edit_open());
    let goals = h.goals();
    assert_eq!(goals.len(), 1);
    assert_eq!((goals[0]["targetCents"].as_i64(), goals[0]["savedCents"].as_i64()), (Some(320_000), Some(124_000)));
    assert_eq!(goals[0]["targetDate"], "2027-06-01");
    let card = &h.cards()[0];
    assert_eq!(card.name, "Summer trip");
    assert_eq!(card.target, "€3.200,00");
    assert_eq!(card.saved_text, "€1.240,00 saved (39%)");
    assert!(card.detail.starts_with("Put aside €") && card.detail.contains("a month to reach it by 01/06/2027"), "{}", card.detail);
    assert_eq!((card.value, card.limit), (124_000.0, 320_000.0));
    assert_eq!(card.action_label, "Summer trip, Edit goal");

    // A goal that follows an account: its amount comes from the balance, no date.
    state.invoke_add_clicked();
    hook::pump();
    state.invoke_edit_save("Buffer".into(), "15.000,00".into(), "".into(), 2, "".into());
    hook::pump();
    assert_eq!(h.cards().len(), 2);
    let buffer = h.goals().into_iter().find(|g| g["name"] == "Buffer").unwrap();
    assert_eq!(buffer["accountName"], "Savings");
    assert!(buffer["savedCents"].is_null() && buffer["targetDate"].is_null());
    let card = &h.cards()[1];
    assert!(card.detail.ends_with("follows Savings"), "{}", card.detail);
    assert!(card.detail.starts_with("€") && card.detail.contains("to go."), "{}", card.detail);

    // Edit: the form starts with what the goal has; saving changes it.
    state.invoke_edit_clicked(0);
    hook::pump();
    assert!(state.get_edit_open() && !state.get_edit_new());
    assert_eq!(state.get_edit_title(), "Edit goal");
    assert_eq!(
        (state.get_edit_name(), state.get_edit_target(), state.get_edit_date(), state.get_edit_saved(), state.get_edit_account()),
        ("Summer trip".into(), "3.200,00".into(), "2027-06-01".into(), "1.240,00".into(), 0)
    );
    state.invoke_edit_save("Summer trip 2027".into(), "3.000,00".into(), "2027-07-01".into(), 0, "".into());
    hook::pump();
    let trip = h.goals().into_iter().find(|g| g["name"] == "Summer trip 2027").expect("renamed");
    assert_eq!(
        (trip["targetCents"].as_i64(), trip["savedCents"].as_i64(), trip["targetDate"].as_str()),
        (Some(300_000), Some(0), Some("2027-07-01"))
    );
    state.invoke_edit_clicked(1);
    hook::pump();
    assert_eq!(state.get_edit_account(), 2, "the account it follows");
    state.invoke_edit_close();
    assert!(!state.get_edit_open());

    // Delete: asked first; cancelling keeps the dialog and the goal.
    state.invoke_edit_clicked(0);
    hook::pump();
    state.invoke_edit_delete();
    assert!(state.get_delete_open());
    assert_eq!(state.get_delete_message(), "Delete the goal “Summer trip 2027”?");
    state.invoke_delete_cancelled();
    assert!(!state.get_delete_open() && state.get_edit_open());
    assert_eq!(h.goals().len(), 2);
    state.invoke_edit_delete();
    state.invoke_delete_confirmed();
    hook::pump();
    assert!(!state.get_edit_open() && !state.get_delete_open());
    assert_eq!(h.goals().len(), 1);
    assert_eq!(h.cards().len(), 1);
    assert_eq!(h.cards()[0].name, "Buffer");
}

#[test]
fn a_goal_that_is_reached_or_late_says_so() {
    let h = Harness::new("light", "en");
    h.call("goals.create", json!({ "name": "Laptop", "targetCents": 140_000, "savedCents": 140_000 }));
    h.call("goals.create", json!({ "name": "Old plan", "targetCents": 100_000, "targetDate": "2026-09-01", "savedCents": 40_000 }));
    h.open();
    let cards = h.cards();
    let card = |name: &str| {
        cards
            .iter()
            .find(|c| c.name == name)
            .unwrap_or_else(|| {
                panic!("{name} in {:?} {}", cards.iter().map(|c| c.name.to_string()).collect::<Vec<_>>(), h.call("goals.list", json!({})))
            })
            .clone()
    };
    assert_eq!(card("Laptop").detail, "Reached!");
    assert_eq!(card("Laptop").saved_text, "€1.400,00 saved (100%)");
    assert_eq!(card("Old plan").detail, "The date (01/09/2026) has passed; €600,00 to go.");
}

/// The page with some life in it for the screenshots (`P5_SHOTS=dir P5_THEME=light|dark P5_LANG=en|de`).
#[test]
#[ignore = "writes screenshots: needs P5_SHOTS"]
fn screenshots() {
    let (Ok(dir), theme, lang) =
        (std::env::var("P5_SHOTS"), std::env::var("P5_THEME").unwrap_or("light".into()), std::env::var("P5_LANG").unwrap_or("en".into()))
    else {
        return;
    };
    let h = Harness::new(&theme, &lang);
    if lang == "de" {
        *h.ctl.fmt.borrow_mut() = Formats { decimal: ",".into(), group: ".".into(), date: "DD.MM.YYYY".into(), ..Formats::default() };
    }
    h.call(
        "goals.create",
        json!({ "name": "Emergency fund (6 months)", "targetCents": 1_500_000, "targetDate": "2027-06-30", "accountId": 2 }),
    );
    h.call(
        "goals.create",
        json!({ "name": "Summer trip 2027", "targetCents": 320_000, "targetDate": "2027-06-01", "savedCents": 124_000 }),
    );
    h.call("goals.create", json!({ "name": "New laptop", "targetCents": 140_000, "savedCents": 140_000 }));
    h.call("goals.create", json!({ "name": "Bike upgrade", "targetCents": 90_000, "targetDate": "2027-03-31", "savedCents": 31_000 }));
    h.call("goals.create", json!({ "name": "Old plan", "targetCents": 100_000, "targetDate": "2026-09-01", "savedCents": 40_000 }));
    h.open();
    shot::open(&h.window, &h.ui, 1440, 900, 1.0);
    let state = h.state();
    let out = |name: &str| std::path::PathBuf::from(&dir).join(format!("{name}-{theme}-{lang}.png"));
    let snap = |name: &str| {
        hook::pump();
        slint::platform::update_timers_and_animations();
        shot::write_png(&h.window, &out(name));
    };
    snap("goals");
    state.invoke_edit_clicked(1);
    snap("goals-edit");
    state.invoke_edit_delete();
    snap("goals-delete");
    state.invoke_delete_cancelled();
    state.invoke_edit_close();
    state.invoke_add_clicked();
    snap("goals-new");
    state.invoke_edit_close();
    for goal in h.goals() {
        h.call("goals.delete", json!({ "id": goal["id"] }));
    }
    h.open();
    snap("goals-empty");
}
