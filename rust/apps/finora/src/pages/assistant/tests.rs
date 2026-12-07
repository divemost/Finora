//! The panel and Settings -> Assistant against the real core on a temporary folder, with the provider's answers recorded (a Claude
//! stream, the key check): configure the key, send a message, the streamed answer, a change that waits for approval (approve and
//! decline), stop, reset, the refusals, and the lock. There is no event loop in a test: the answers of the background calls come back
//! through the queue of `hook`, and the events of the service are handed to the controller by `settle`.
//! Also here, ignored by default: the screenshots.
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::testkit::hook;
use crate::{App, AssistantPanelState, AssistantSettingsState, DateCheck, Rules, ShellState};
use kb_service::{block_on, AppEvent, AppService, CoreService, FakeHttp, NoDesktop, Recorded};
use kb_ui::shot;
use serde_json::{json, Value};
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::{ComponentHandle, Model};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const KEY: &str = "sk-ant-api03-Zq3FnT0wXk8LmV5RcYb2";
const MESSAGES: &str = "https://api.anthropic.com/v1/messages";
const MODELS: &str = "https://api.anthropic.com/v1/models?limit=1";

fn event(kind: &str, rest: Value) -> String {
    let mut body = json!({ "type": kind });
    for (k, v) in rest.as_object().unwrap() {
        body[k] = v.clone();
    }
    format!("event: {kind}\ndata: {body}\n\n")
}

/// A recorded Claude stream: the blocks are `("text", text, "")` or `("tool", name, json arguments)`.
pub(crate) fn stream(blocks: &[(&str, &str, &str)], stop: &str, hang: bool) -> Recorded {
    let mut out = event("message_start", json!({ "message": { "role": "assistant", "content": [], "stop_reason": null } }));
    for (i, (kind, a, b)) in blocks.iter().enumerate() {
        if *kind == "text" {
            out += &event("content_block_start", json!({ "index": i, "content_block": { "type": "text", "text": "" } }));
            out += &event("content_block_delta", json!({ "index": i, "delta": { "type": "text_delta", "text": a } }));
        } else {
            out += &event(
                "content_block_start",
                json!({ "index": i, "content_block": { "type": "tool_use", "id": format!("toolu_{i}"), "name": a, "input": {} } }),
            );
            out += &event("content_block_delta", json!({ "index": i, "delta": { "type": "input_json_delta", "partial_json": b } }));
        }
        out += &event("content_block_stop", json!({ "index": i }));
    }
    out += &event("message_delta", json!({ "delta": { "stop_reason": stop } }));
    out += &event("message_stop", json!({}));
    Recorded::from_json(&json!({ "url": MESSAGES, "body": out, "hang": hang })).unwrap()
}

pub(crate) struct Harness {
    pub ui: App,
    pub window: Rc<MinimalSoftwareWindow>,
    pub ctl: Rc<Ctl>,
    pub service: Arc<dyn AppService>,
    pub http: Arc<FakeHttp>,
    events: Arc<Mutex<Vec<AppEvent>>>,
    _dir: tempfile::TempDir,
}

impl Harness {
    pub fn new(answers: Vec<Recorded>, theme: &str, lang: &str) -> Self {
        Self::with_update_keys(answers, theme, lang, None)
    }

    /// `new`, with these keys trusted for the signatures of update manifests instead of the built-in ones.
    pub fn with_update_keys(answers: Vec<Recorded>, theme: &str, lang: &str, update_keys: Option<Vec<kb_update::Key>>) -> Self {
        let dir = tempfile::tempdir().expect("folder");
        let http = Arc::new(FakeHttp::new(answers));
        let service: Arc<dyn AppService> = Arc::new(
            CoreService::scenario_with_update_keys(
                dir.path().join("data"),
                1_794_650_400_000,
                Arc::new(NoDesktop),
                http.clone(),
                update_keys,
            )
            .expect("service"),
        );
        let window = crate::testkit::window();
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: theme.into(), language: lang.into(), ..Prefs::default() };
        let cfg = Config {
            data_dir: dir.path().join("prefs"),
            today: (2026, 11, 15),
            #[cfg(feature = "dev-start")]
            fake_device: false,
            caption_inset: 148.0,
            device_in_service: false,
        };
        let ctl = Ctl::attach(&ui, service.clone(), cfg, &prefs);
        ctl.set_theme(&ui, theme == "dark");
        hook::install();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        service.subscribe(Arc::new(move |e| sink.lock().unwrap().push(e)));
        ui.global::<ShellState>().set_page("overview".into());
        ui.set_screen("shell".into());
        Self { ui, window, ctl, service, http, events, _dir: dir }
    }

    pub fn call(&self, op: &'static str, input: Value) -> Value {
        block_on(self.service.invoke(op, input)).unwrap_or_else(|e| panic!("{op}: {}", e.message))
    }

    /// Hands the events that arrived to the controller, as the event loop would.
    fn deliver(&self) {
        let events: Vec<AppEvent> = std::mem::take(&mut *self.events.lock().unwrap());
        for e in events {
            self.ctl.on_event(&self.ui, e);
        }
    }

    /// Runs the answers and the events until `done` holds (the wait is bounded and loose).
    pub fn settle(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            hook::pump();
            self.deliver();
            if done(self) {
                return;
            }
            assert!(Instant::now() < end, "gave up waiting for: {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub fn panel(&self) -> AssistantPanelState<'_> {
        self.ui.global::<AssistantPanelState>()
    }

    pub fn kinds(&self) -> Vec<String> {
        self.panel().get_rows().iter().map(|r| r.kind.to_string()).collect()
    }

    pub fn row(&self, i: usize) -> crate::ChatRow {
        self.panel().get_rows().row_data(i).unwrap()
    }

    /// The key is stored the way the person would add it (the check answers from the recording).
    pub fn with_key(&self) {
        self.call("assistant.setKey", json!({ "apiKey": KEY }));
    }

    pub fn open_panel(&self) {
        self.ui.global::<ShellState>().set_assistant_open(true);
        self.panel().invoke_opened();
        self.settle("the panel", |h| h.panel().get_mode() != "loading");
    }

    /// The toasts on screen, plain ones and the ones with a button (an error with a code has a Report button).
    pub fn toasts(&self) -> usize {
        self.ui.get_toasts().row_count() + self.ui.get_action_toasts().row_count()
    }

    /// The tone and the text of the newest toast.
    pub fn last_toast(&self) -> (String, String) {
        let (plain, with_button) = (self.ui.get_toasts(), self.ui.get_action_toasts());
        let plain = plain.iter().map(|t| (t.id, t.tone.to_string(), t.message.to_string()));
        let with_button = with_button.iter().map(|t| (t.id, t.tone.to_string(), t.message.to_string()));
        let (_, tone, message) = plain.chain(with_button).max_by_key(|(id, ..)| *id).expect("a toast");
        (tone, message)
    }
}

/// The id of an expense category of a new book (the scenario's book starts the same way).
fn expense_category() -> i64 {
    let service = CoreService::temporary(true).expect("service");
    let list = block_on(service.invoke("categories.list", json!({}))).expect("categories");
    list.as_array().unwrap().iter().find(|c| c["kind"] == "expense").unwrap()["id"].as_i64().unwrap()
}

fn keyed(mut answers: Vec<Recorded>) -> Vec<Recorded> {
    answers.insert(0, Recorded::new(MODELS, 200, r#"{"data":[],"has_more":false}"#));
    answers
}

#[test]
fn a_key_is_set_in_settings_and_wiped_from_the_field() {
    crate::testkit::run(|| {
        let h = Harness::new(keyed(vec![Recorded::new(MODELS, 401, r#"{"error":{"message":"bad"}}"#)]), "light", "en");
        // Not set up: the panel offers Settings.
        h.open_panel();
        assert_eq!(h.panel().get_mode(), "setup");
        h.panel().invoke_open_settings();
        assert_eq!(h.ui.global::<ShellState>().get_page(), "settings");
        assert_eq!(h.ui.global::<crate::SettingsState>().get_tab(), 3);
        h.settle("settings", |h| h.ui.global::<AssistantSettingsState>().get_provider_rows().row_count() > 0);
        let state = h.ui.global::<AssistantSettingsState>();
        let key_row = |h: &Harness| h.ui.global::<AssistantSettingsState>().get_provider_rows().iter().find(|r| r.kind == "key").unwrap();
        assert!(!key_row(&h).checked);

        state.invoke_key_clicked();
        assert!(state.get_key_open());
        state.set_key(KEY.into());
        state.invoke_key_submit();
        h.settle("the key", |h| !h.ui.global::<AssistantSettingsState>().get_key_busy());
        assert_eq!(state.get_key(), "", "the field is wiped");
        assert!(!state.get_key_open());
        assert!(key_row(&h).checked && key_row(&h).value.contains("cYb2"), "{}", key_row(&h).value);
        assert_eq!(h.panel().get_mode(), "chat");
        let toasts: Vec<String> =
            h.ui.get_toasts()
                .iter()
                .map(|t| t.message.to_string())
                .chain(h.ui.get_action_toasts().iter().map(|t| t.message.to_string()))
                .collect();
        assert!(toasts.iter().all(|t| !t.contains(KEY)), "{toasts:?}");

        // A key the provider refuses is said in the dialog, and the field is empty again.
        state.invoke_key_clicked();
        state.set_key("sk-ant-api03-Aaaaaaaaaaaaaaaaaaaa".into());
        state.invoke_key_submit();
        h.settle("the refusal", |h| !h.ui.global::<AssistantSettingsState>().get_key_busy());
        assert_eq!(state.get_key(), "");
        assert!(state.get_key_open() && !state.get_key_error().is_empty());
        assert!(!state.get_key_error().contains("Aaaaaaaaaaaaaaaa"));
        state.invoke_key_cancel();
        assert!(!state.get_key_open());
    });
}

fn draw(h: &Harness) {
    shot::open(&h.window, &h.ui, 1440, 900, 1.0);
    hook::pump();
    for _ in 0..3 {
        drop(shot::pixels(&h.window));
    }
}

#[test]
fn a_request_for_the_message_box_is_met_once_and_not_kept_for_later() {
    crate::testkit::run(|| {
        let h = Harness::new(keyed(vec![]), "light", "en");
        h.with_key();
        let shell = h.ui.global::<ShellState>();
        draw(&h);

        // The panel opens with a conversation to type in: the box takes the focus and the request is spent.
        h.panel().set_focus_request(true);
        h.open_panel();
        draw(&h);
        assert_eq!(h.panel().get_mode(), "chat");
        assert!(h.panel().get_message_focused());
        assert!(!h.panel().get_focus_request());

        // Closed and opened again: the focus is not grabbed a second time.
        shell.set_assistant_open(false);
        draw(&h);
        h.panel().set_message_focused(false);
        h.open_panel();
        draw(&h);
        assert!(!h.panel().get_message_focused());

        // A request made while the panel is closed does not outlive the panel's closing.
        shell.set_assistant_open(false);
        draw(&h);
        h.panel().set_focus_request(true);
        shell.set_assistant_open(true);
        draw(&h);
        shell.set_assistant_open(false);
        draw(&h);
        assert!(!h.panel().get_focus_request());
    });
}

#[test]
fn a_request_for_the_message_box_is_dropped_when_there_is_no_box() {
    crate::testkit::run(|| {
        let h = Harness::new(keyed(vec![]), "light", "en");
        draw(&h);
        h.panel().set_focus_request(true);
        h.open_panel();
        draw(&h);
        assert_eq!(h.panel().get_mode(), "setup");
        assert!(!h.panel().get_focus_request());
    });
}

#[test]
fn a_message_is_answered_with_a_streamed_answer_and_can_start_over() {
    crate::testkit::run(|| {
        let h = Harness::new(keyed(vec![stream(&[("text", "## Hello\n- one\n- **two**", "")], "end_turn", false)]), "light", "en");
        h.with_key();
        h.open_panel();
        assert_eq!(h.panel().get_mode(), "chat");
        assert_eq!(h.panel().get_examples().row_count(), 3);
        assert!(h.panel().get_picker_visible(), "the model is under the box");
        h.panel().set_text("Hi".into());
        h.panel().invoke_send("Hi".into());
        assert_eq!(h.panel().get_text(), "", "the box is empty at once");
        h.settle("the answer", |h| h.kinds() == ["user", "assistant"] && !h.panel().get_busy() && h.row(1).blocks.row_count() > 0);
        assert_eq!(h.row(0).text, "Hi");
        let blocks: Vec<(String, String)> = h.row(1).blocks.iter().map(|b| (b.kind.to_string(), b.text.to_string())).collect();
        assert_eq!(blocks, [("h".into(), "Hello".into()), ("li".into(), "one".into()), ("li".into(), "two".into())]);
        // Busy again while a second answer would run: the second message is refused at the service when it is not.
        h.panel().invoke_reset();
        h.settle("the reset", |h| h.kinds().is_empty());
        assert_eq!(h.panel().get_mode(), "chat");
    });
}

#[test]
fn a_change_waits_for_the_person_who_approves_or_declines() {
    crate::testkit::run(|| {
        let cat = expense_category();
        let change = format!(r#"{{"categoryId":{cat},"month":"2026-11","amountCents":25000}}"#);
        let answers = keyed(vec![
            stream(&[("tool", "budgets_set", &change)], "tool_use", false),
            stream(&[("text", "Set.", "")], "end_turn", false),
            stream(&[("tool", "budgets_set", &change)], "tool_use", false),
            stream(&[("text", "Left alone.", "")], "end_turn", false),
        ]);
        let h = Harness::new(answers, "light", "en");
        h.with_key();
        h.open_panel();
        let pending = |h: &Harness| h.kinds().iter().position(|k| k == "confirm").filter(|i| h.row(*i).state == "pending");
        let budget = |h: &Harness| h.call("budgets.list", json!({ "month": "2026-11" }));
        let cents = |h: &Harness| budget(h).as_array().unwrap().iter().find(|r| r["categoryId"] == cat).map(|r| r["budgetCents"].clone());

        h.panel().invoke_send("budget please".into());
        h.settle("the card", |h| pending(h).is_some());
        let card = h.row(pending(&h).unwrap());
        assert!(!card.summary.is_empty() && card.header.contains("wants to"), "{} / {}", card.header, card.summary);
        assert!(h.panel().get_waiting() && !h.panel().get_working().is_empty());
        assert_ne!(cents(&h), Some(json!(25000)), "nothing changed while it waits");
        h.panel().invoke_confirm(card.id.clone(), true);
        h.settle("approved", |h| h.kinds().last().is_some_and(|k| k == "assistant") && !h.panel().get_busy());
        assert_eq!(h.row(1).state, "approved");
        assert_eq!(cents(&h), Some(json!(25000)));
        // The card no longer waits: answering it again is refused and said.
        let before = h.toasts();
        h.panel().invoke_confirm(card.id, true);
        h.settle("the refusal", |h| h.toasts() > before);

        h.panel().invoke_reset();
        h.settle("reset", |h| h.kinds().is_empty());
        h.call("budgets.set", json!({ "categoryId": cat, "month": "2026-11", "amountCents": 1000 }));
        h.panel().invoke_send("again".into());
        h.settle("the second card", |h| pending(h).is_some());
        let card = h.row(pending(&h).unwrap());
        h.panel().invoke_confirm(card.id, false);
        h.settle("declined", |h| !h.panel().get_busy() && h.kinds().last().is_some_and(|k| k == "assistant"));
        assert_eq!(h.row(1).state, "declined");
        assert_eq!(h.row(1).state_label, "Declined");
        assert_eq!(cents(&h), Some(json!(1000)), "a declined change is not made");
    });
}

#[test]
fn stop_ends_a_running_answer_and_keeps_what_came() {
    crate::testkit::run(|| {
        let h = Harness::new(keyed(vec![stream(&[("text", "Once upon a ", "")], "end_turn", true)]), "dark", "en");
        h.with_key();
        h.open_panel();
        h.panel().invoke_send("story".into());
        // The service publishes streamed text in steps; the state itself says when some has come.
        h.settle("some text", |h| h.call("assistant.status", json!({}))["messages"][1]["text"].as_str().is_some_and(|t| !t.is_empty()));
        assert!(h.panel().get_busy());
        h.panel().invoke_stop();
        h.settle("stopped", |h| !h.panel().get_busy());
        assert!(h.row(1).blocks.row_data(0).unwrap().text.starts_with("Once upon"));
        assert_eq!(h.row(1).error, "Stopped.");
    });
}

#[test]
fn what_the_assistant_cannot_do_is_said_and_the_message_comes_back() {
    crate::testkit::run(|| {
        let h = Harness::new(vec![], "light", "en");
        h.open_panel();
        // Not set up: no key.
        h.panel().invoke_send("hello".into());
        let before = h.toasts();
        h.settle("the refusal", |h| h.toasts() > before);
        assert_eq!(h.panel().get_text(), "hello", "the message is not lost");
        let (tone, message) = h.last_toast();
        assert_eq!(tone, "error");
        assert!(message.contains("API key"), "{message}");
        // Switched off: the operation says why.
        h.call("settings.update", json!({ "assistantEnabled": false }));
        let err = block_on(h.service.invoke("assistant.send", json!({ "text": "x" }))).unwrap_err();
        assert_eq!(err.code, "assistant.disabled");
        let before = h.toasts();
        h.panel().invoke_send("hello".into());
        h.settle("the refusal", |h| h.toasts() > before);
        assert!(h.last_toast().1.contains("turned off"));
    });
}

#[test]
fn the_lock_clears_the_conversation_and_the_page_is_shared_when_allowed() {
    crate::testkit::run(|| {
        let h = Harness::new(keyed(vec![stream(&[("text", "Seen.", "")], "end_turn", false)]), "light", "en");
        h.with_key();
        h.call("assistant.configure", json!({ "pageContextEnabled": true }));
        h.open_panel();
        h.settle("the sharing line", |h| h.panel().get_share_visible());
        assert!(h.panel().get_share_text().contains("Overview"), "{}", h.panel().get_share_text());
        h.panel().invoke_send("what is this".into());
        h.settle("answered", |h| h.kinds().len() == 2 && !h.panel().get_busy());
        let body = String::from_utf8(h.http.requests().last().unwrap().body.clone().unwrap()).unwrap();
        assert!(body.contains("page_context") && body.contains("2026-11"), "{body}");
        // Paused: the next message goes without the page.
        h.panel().invoke_toggle_share();
        assert!(!h.panel().get_share_on());
        h.panel().set_text("x".into());
        crate::pages::on_lock(&h.ctl, &h.ui);
        assert!(h.kinds().is_empty());
        assert_eq!((h.panel().get_mode().as_str(), h.panel().get_text().as_str()), ("loading", ""));
    });
}

#[test]
#[ignore = "writes screenshots: needs P8_SHOTS"]
fn screenshots() {
    crate::testkit::run(|| {
        let (Ok(dir), theme, lang) = (
            std::env::var("P8_SHOTS"),
            std::env::var("P8_THEME").unwrap_or("light".into()),
            std::env::var("P8_LANG").unwrap_or("en".into()),
        ) else {
            return;
        };
        let cat = expense_category();
        let change = format!(r#"{{"categoryId":{cat},"month":"2026-11","amountCents":25000}}"#);
        let long = "## November so far\nYou spent **€1,284** and earned **€2,850**.\n\n- Groceries are the biggest category\n- Eating out is under budget\n\nWant me to set a budget for groceries?";
        let answers =
            keyed(vec![stream(&[("text", long, "")], "end_turn", false), stream(&[("tool", "budgets_set", &change)], "tool_use", false)]);
        let h = Harness::new(answers, &theme, &lang);
        h.with_key();
        h.open_panel();
        shot::open(&h.window, &h.ui, 1440, 900, 1.0);
        let out = |name: &str| std::path::PathBuf::from(&dir).join(format!("{name}-{theme}-{lang}.png"));
        let snap = |name: &str| {
            hook::pump();
            slint::platform::update_timers_and_animations();
            shot::write_png(&h.window, &out(name));
        };
        snap("panel-empty");
        h.panel().invoke_send("How is my month going?".into());
        h.settle("answer", |h| h.kinds().len() == 2 && !h.panel().get_busy());
        snap("panel-answer");
        h.panel().invoke_send("Set a budget for groceries".into());
        h.settle("card", |h| h.kinds().iter().any(|k| k == "confirm"));
        snap("panel-confirm");
        h.panel().invoke_reset();
        h.settle("reset", |h| h.kinds().is_empty());
        h.call("settings.update", json!({ "assistantEnabled": true }));
        h.ui.global::<ShellState>().set_page("settings".into());
        h.ui.global::<crate::SettingsState>().set_tab(3);
        crate::pages::show(&h.ctl, &h.ui, "settings");
        h.settle("settings", |h| h.ui.global::<AssistantSettingsState>().get_provider_rows().row_count() > 0);
        snap("settings-assistant");
        h.ui.global::<AssistantSettingsState>().invoke_key_clicked();
        snap("settings-key");
        h.ui.global::<AssistantSettingsState>().invoke_key_cancel();
        h.ui.global::<AssistantPanelState>().set_mode("setup".into());
        snap("settings-after");
    });
}
