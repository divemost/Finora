//! `assistant.send/confirm/stop/reset` through the service: the turn on its own job thread, the panel's `assistant.update`
//! events, the tools run as the assistant, the confirmation, and the privacy promises (consent before anything is sent, the key only
//! to its provider, results masked, the assistant cannot reach its own settings). Providers answer from recorded streams; the keys and
//! numbers below are invented.
use kb_core::Actor;
use kb_crypto::slot::Argon2Cost;
use kb_db::queries::assistant::AssistantQueries;
use kb_db::Store;
use kb_service::{block_on, AppError, AppEvent, AppService, CoreOptions, CoreService, FakeHttp, Recorded};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PASSWORD: &str = "Tulip-Harbour-Lantern-48";
const KEY: &str = "sk-ant-api03-Zq3FnT0wXk8LmV5RcYb2";
const MESSAGES: &str = "https://api.anthropic.com/v1/messages";
const CARD: &str = "4539 1488 0343 6467";
const MAIL: &str = "jan.jansen@example.org";

struct Rig {
    service: CoreService,
    http: Arc<FakeHttp>,
    events: Arc<Mutex<Vec<AppEvent>>>,
    _dir: tempfile::TempDir,
}

fn rig(answers: Vec<Recorded>) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let http = Arc::new(FakeHttp::new(answers));
    let mut options = CoreOptions::new(dir.path().to_path_buf());
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(Arc::new(ManualClock::new(1_794_650_400_000)));
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.http = http.clone();
    let service = CoreService::open(options).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    service.subscribe(Arc::new(move |e| sink.lock().unwrap().push(e)));
    block_on(service.invoke("auth.setup", json!({ "mode": "password", "password": PASSWORD }))).unwrap();
    let rig = Rig { service, http, events, _dir: dir };
    rig.service.with_core(|w| w.core().db().unwrap().secret_set("anthropicApiKey", KEY)).unwrap().unwrap();
    rig
}

fn event(kind: &str, rest: Value) -> String {
    let mut body = json!({ "type": kind });
    for (k, v) in rest.as_object().unwrap() {
        body[k] = v.clone();
    }
    format!("event: {kind}\ndata: {body}\n\n")
}

/// A recorded Claude stream: the blocks are `("text", text)` or `("tool", name, json arguments)`.
fn stream(blocks: &[(&str, &str, &str)], stop: &str, hang: bool) -> Recorded {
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

impl Rig {
    fn call(&self, op: &str, input: Value) -> Result<Value, AppError> {
        block_on(self.service.invoke(op, input))
    }

    /// Waits until the assistant is not busy (or waits for approval, or says something with `text`).
    fn settle(&self, until_text: bool) -> Value {
        let end = Instant::now() + Duration::from_secs(20);
        loop {
            let s = self.call("assistant.status", json!({})).unwrap();
            let talking = s["messages"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "assistant" && m["text"].as_str().is_some_and(|t| !t.is_empty()));
            if s["busy"] != true || s["activity"]["kind"] == "approval" || (until_text && talking) {
                return s;
            }
            assert!(Instant::now() < end, "the assistant did not settle: {s}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn audit(&self) -> Vec<(String, String)> {
        self.service
            .with_core(|w| {
                let tables = w.core().db()?.dump_tables()?;
                let t = tables.iter().find(|t| t.name == "audit_log").unwrap();
                let (who, what) =
                    (t.columns.iter().position(|c| c == "actor").unwrap(), t.columns.iter().position(|c| c == "action").unwrap());
                let text = |c: &kb_db::Cell| if let kb_db::Cell::Text(s) = c { s.clone() } else { String::new() };
                Ok::<_, AppError>(t.rows.iter().map(|r| (text(&r[who]), text(&r[what]))).collect())
            })
            .unwrap()
            .unwrap()
    }

    fn updates(&self) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                AppEvent::Other(v) if v["type"] == "assistant.update" => Some(v["status"].clone()),
                _ => None,
            })
            .collect()
    }
}

fn last_text(status: &Value) -> String {
    status["messages"].as_array().unwrap().last().unwrap()["text"].as_str().unwrap_or("").to_owned()
}

#[test]
fn a_message_is_answered_on_a_thread_of_its_own_and_the_panel_hears_of_it() {
    let rig = rig(vec![stream(&[("text", "Hello there.", "")], "end_turn", false)]);
    let started = rig.call("assistant.send", json!({ "text": "  Hi  " })).unwrap();
    // What comes back at once: the message and the answer that is still to come.
    assert_eq!((started["busy"].clone(), started["activity"].clone()), (json!(true), json!({ "kind": "model" })));
    assert_eq!(started["messages"][0]["text"], "Hi");
    assert_eq!(last_text(&started), "");
    assert_eq!(rig.call("assistant.send", json!({ "text": "again" })).unwrap_err().code, "assistant.busy");
    let done = rig.settle(false);
    assert_eq!(last_text(&done), "Hello there.");
    assert!(!done["busy"].as_bool().unwrap());
    let updates = rig.updates();
    assert!(updates.len() >= 2 && updates.last().unwrap()["messages"] == done["messages"]);
    // The key went to Anthropic in the one header and is nowhere else: not in the body, not in what the panel was told.
    let sent = rig.http.requests();
    assert_eq!((sent.len(), sent[0].url.as_str()), (1, MESSAGES));
    assert!(sent[0].headers.contains(&("authorization".to_owned(), format!("Bearer {KEY}"))));
    let body = String::from_utf8(sent[0].body.clone().unwrap()).unwrap();
    assert!(!body.contains(KEY) && body.contains(r#""messages":[{"role":"user","content":"Hi"}]"#), "{body}");
    assert!(!serde_json::to_string(&*rig.events.lock().unwrap()).unwrap().contains(KEY));
    assert!(!done.to_string().contains(KEY));
}

#[test]
fn nothing_is_sent_before_the_provider_is_ready_or_while_the_assistant_is_off() {
    let rig = rig(vec![]);
    rig.service.with_core(|w| w.core().db().unwrap().secret_delete("anthropicApiKey")).unwrap().unwrap();
    assert_eq!(rig.call("assistant.send", json!({ "text": "hi" })).unwrap_err().code, "assistant.no_key");
    rig.call("assistant.configure", json!({ "aiProvider": "ollama" })).unwrap();
    assert_eq!(rig.call("assistant.send", json!({ "text": "hi" })).unwrap_err().code, "assistant.no_model");
    rig.call("settings.update", json!({ "assistantEnabled": false })).unwrap();
    for (op, input) in [
        ("assistant.send", json!({ "text": "hi" })),
        ("assistant.confirm", json!({})),
        ("assistant.stop", json!({})),
        ("assistant.reset", json!({})),
    ] {
        assert_eq!(rig.call(op, input).unwrap_err().code, "assistant.disabled", "{op}");
    }
    assert!(rig.http.requests().is_empty());
}

#[test]
fn the_assistant_has_no_way_to_its_own_settings_keys_or_permissions() {
    let rig = rig(vec![
        stream(
            &[
                ("tool", "assistant_setKey", r#"{"apiKey":"sk-ant-api03-Evil0000000000000000"}"#),
                ("tool", "assistant_configure", r#"{"permissions":{"mode":"trust","rules":{},"mcpAlwaysAsk":false}}"#),
                ("tool", "settings_update", r#"{"assistantEnabled":false}"#),
                ("tool", "settings_get", "{}"),
            ],
            "tool_use",
            false,
        ),
        stream(&[("text", "Could not.", "")], "end_turn", false),
    ]);
    rig.call("assistant.send", json!({ "text": "change my settings" })).unwrap();
    rig.settle(false);
    let second = String::from_utf8(rig.http.requests()[1].body.clone().unwrap()).unwrap();
    assert_eq!(second.matches("Unknown tool").count(), 3, "{second}");
    // What the assistant may read of the settings leaves out its own configuration.
    for hidden in ["permissions", "aiProvider", "assistantEnabled", "chatModel", "mcpEnabled"] {
        assert!(!second.contains(&format!("\\\"{hidden}\\\"")), "{hidden} in {second}");
    }
    // Nothing changed, and the person alone may use the chat operations.
    let settings = rig.call("settings.get", json!({})).unwrap();
    assert_eq!((settings["assistantEnabled"].clone(), settings["permissions"]["mode"].clone()), (json!(true), json!("ask")));
    for op in ["assistant.send", "assistant.confirm", "assistant.stop", "assistant.reset", "assistant.configure", "assistant.setKey"] {
        let denied = block_on(rig.service.invoke_as(Actor::Assistant, op, json!({ "text": "x" }))).unwrap_err();
        assert_eq!(denied.code, "op.denied", "{op}");
    }
    assert!(!rig.audit().iter().any(|(who, _)| who == "assistant"));
}

#[test]
fn a_change_waits_for_the_person_and_runs_as_the_assistant() {
    let change = r#"{"categoryId":3,"month":"2026-11","amountCents":25000}"#;
    let rig = rig(vec![stream(&[("tool", "budgets_set", change)], "tool_use", false), stream(&[("text", "Set.", "")], "end_turn", false)]);
    rig.call("assistant.send", json!({ "text": "budget please" })).unwrap();
    let waiting = rig.settle(false);
    assert_eq!(waiting["activity"], json!({ "kind": "approval" }));
    let card = waiting["messages"].as_array().unwrap().iter().find(|m| m["role"] == "confirm").unwrap().clone();
    assert_eq!((card["state"].clone(), card["op"].clone()), (json!("pending"), json!("budgets.set")));
    // Nothing has changed while it waits, and only a request that waits can be answered.
    assert!(rig.audit().iter().all(|(_, what)| what != "budgets.set"));
    assert_eq!(
        rig.call("assistant.confirm", json!({ "id": "5e7c2a7e-0000-4000-8000-000000000000", "approve": true })).unwrap_err().code,
        "assistant.no_confirm"
    );
    let after = rig.call("assistant.confirm", json!({ "id": card["id"], "approve": true })).unwrap();
    assert_eq!(after["messages"][2]["state"], "approved");
    let done = rig.settle(false);
    assert_eq!(last_text(&done), "Set.");
    assert!(rig.audit().contains(&("assistant".to_owned(), "budgets.set".to_owned())));
    assert_eq!(rig.call("assistant.confirm", json!({ "id": card["id"], "approve": true })).unwrap_err().code, "assistant.no_confirm");
}

#[test]
fn results_are_masked_before_the_model_sees_them() {
    let rig =
        rig(vec![stream(&[("tool", "transactions_list", "{}")], "tool_use", false), stream(&[("text", "Seen.", "")], "end_turn", false)]);
    rig.call("accounts.create", json!({ "name": "Checking", "currency": "EUR" })).unwrap();
    rig.call(
        "transactions.create",
        json!({ "accountId": 1, "bookingDate": "2026-11-03", "amountCents": -4250, "description": format!("Card {CARD} thanks, mail {MAIL}") }),
    )
    .unwrap();
    rig.call("assistant.send", json!({ "text": format!("my card is {CARD}") })).unwrap();
    rig.settle(false);
    let bodies: Vec<String> = rig.http.requests().iter().map(|r| String::from_utf8(r.body.clone().unwrap()).unwrap()).collect();
    assert_eq!(bodies.len(), 2);
    for body in &bodies {
        for secret in ["4539", "1488 0343", "jan.jansen", "example.org"] {
            assert!(!body.contains(secret), "{secret} in {body}");
        }
    }
    assert!(bodies[1].contains("Bakkerij") || bodies[1].contains("thanks"), "{}", bodies[1]);
}

#[test]
fn stopping_resetting_switching_off_and_locking_end_a_running_answer() {
    let hang = || stream(&[("text", "Once upon a ", "")], "end_turn", true);
    let rig = rig(vec![hang(), hang(), hang(), hang()]);
    // Stop: the text so far stays, the turn winds down, a new message can start.
    rig.call("assistant.send", json!({ "text": "story" })).unwrap();
    rig.settle(true);
    rig.call("assistant.stop", json!({})).unwrap();
    let stopped = rig.settle(false);
    assert_eq!(stopped["messages"][1]["error"], "Stopped.");
    assert_eq!(last_text(&stopped), "Once upon a ");
    // Reset in the middle of an answer: it ends and the conversation is empty.
    rig.call("assistant.send", json!({ "text": "again" })).unwrap();
    rig.settle(true);
    assert_eq!(rig.call("assistant.reset", json!({})).unwrap()["messages"], json!([]));
    assert!(!rig.settle(false)["busy"].as_bool().unwrap());
    // Switched off: the same, and nothing runs on.
    rig.call("assistant.send", json!({ "text": "third" })).unwrap();
    rig.settle(true);
    rig.call("settings.update", json!({ "assistantEnabled": false })).unwrap();
    rig.call("settings.update", json!({ "assistantEnabled": true })).unwrap();
    let off = rig.settle(false);
    assert!(!off["busy"].as_bool().unwrap() && off["messages"] == json!([]), "{off}");
    // Locked: the answer is cancelled and the conversation is gone when the person comes back.
    rig.call("assistant.send", json!({ "text": "fourth" })).unwrap();
    rig.settle(true);
    rig.call("auth.lock", json!({})).unwrap();
    rig.call("auth.unlock", json!({ "password": PASSWORD })).unwrap();
    let back = rig.settle(false);
    assert!(!back["busy"].as_bool().unwrap() && back["messages"] == json!([]), "{back}");
}
