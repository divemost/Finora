//! `assistant.status/setKey/models/clearKey/addProvider/renameProvider/removeProvider/configure` through the service, against
//! recorded provider answers. The keys below are invented. The point of most tests is the privacy promise: a key lives only in the
//! `secrets` table, goes only to its provider's own address, and is in no result, event, audit row or error.
use kb_core::Actor;
use kb_crypto::slot::Argon2Cost;
use kb_db::Store;
use kb_service::{block_on, AppError, AppEvent, AppService, CoreOptions, CoreService, FakeHttp, Recorded};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

const PASSWORD: &str = "Tulip-Harbour-Lantern-48";
const CLAUDE_KEY: &str = "sk-ant-api03-Zq3FnT0wXk8LmV5RcYb2";
const OTHER_KEY: &str = "mk-4f8a1c9e77d2b0a35e6c";
const MODELS_URL: &str = "https://api.anthropic.com/v1/models?limit=1";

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
    call(&service, "auth.setup", json!({ "mode": "password", "password": PASSWORD })).unwrap();
    Rig { service, http, events, _dir: dir }
}

fn call(service: &CoreService, op: &str, input: Value) -> Result<Value, AppError> {
    block_on(service.invoke(op, input))
}

impl Rig {
    fn call(&self, op: &str, input: Value) -> Result<Value, AppError> {
        call(&self.service, op, input)
    }

    /// Every cell of every table, as text, with the name of its table.
    fn cells(&self) -> Vec<(String, String)> {
        self.service
            .with_core(|w| {
                let mut out = Vec::new();
                for t in w.core().db()?.dump_tables()? {
                    for row in t.rows {
                        for cell in row {
                            if let kb_db::Cell::Text(s) = cell {
                                out.push((t.name.clone(), s));
                            }
                        }
                    }
                }
                Ok::<_, AppError>(out)
            })
            .unwrap()
            .unwrap()
    }

    fn secrets(&self) -> Vec<String> {
        let mut keys: Vec<String> = self.cells().into_iter().filter(|(table, _)| table == "secrets").map(|(_, text)| text).collect();
        keys.sort();
        keys
    }

    fn audit(&self) -> Vec<(String, String)> {
        self.service
            .with_core(|w| {
                let tables = w.core().db()?.dump_tables()?;
                let t = tables.iter().find(|t| t.name == "audit_log").unwrap();
                let (a, d) =
                    (t.columns.iter().position(|c| c == "action").unwrap(), t.columns.iter().position(|c| c == "details").unwrap());
                let text = |c: &kb_db::Cell| if let kb_db::Cell::Text(s) = c { s.clone() } else { String::new() };
                Ok::<_, AppError>(t.rows.iter().map(|r| (text(&r[a]), text(&r[d]))).collect())
            })
            .unwrap()
            .unwrap()
    }

    fn events_text(&self) -> String {
        serde_json::to_string(&self.events.lock().unwrap().clone()).unwrap()
    }

    fn assistant_updates(&self) -> Vec<Value> {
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

/// Nothing outside the `secrets` table holds the key, and the key is not in what the person, the screens or the log were told.
fn never_leaked(rig: &Rig, key: &str, told: &[String]) {
    for (table, text) in rig.cells() {
        assert!(table == "secrets" || !text.contains(key), "the key is in {table}: {text}");
    }
    assert!(!rig.events_text().contains(key), "the key is in an event");
    for t in told {
        assert!(!t.contains(key), "the key was told: {t}");
    }
}

#[test]
fn a_claude_key_is_checked_stored_and_never_shown() {
    let rig = rig(vec![Recorded::new(MODELS_URL, 200, r#"{"data":[],"has_more":false}"#)]);
    let before = rig.call("assistant.status", json!({})).unwrap();
    assert_eq!((before["configured"].clone(), before["keyHint"].clone()), (json!(false), Value::Null));
    assert_eq!(before["provider"], "anthropic");
    assert_eq!((before["providerName"].clone(), before["company"].clone()), (json!("Claude"), json!("Anthropic")));
    let status = rig.call("assistant.setKey", json!({ "apiKey": format!("  {CLAUDE_KEY} ") })).unwrap();
    assert_eq!(status["configured"], true);
    assert_eq!(status["keyHint"], "…cYb2");
    assert_eq!(rig.call("assistant.status", json!({})).unwrap(), status);
    // The key went to Anthropic's own address, in the one header, and to nowhere else.
    let sent = rig.http.requests();
    assert_eq!(sent.len(), 1);
    assert_eq!((sent[0].method.as_str(), sent[0].url.as_str()), ("GET", MODELS_URL));
    assert!(sent[0].headers.contains(&("authorization".to_owned(), format!("Bearer {CLAUDE_KEY}"))));
    assert!(sent[0].body.is_none());
    // It is in the secrets table under its name and nowhere else; the audit row says only that a key was set.
    assert_eq!(rig.secrets(), ["anthropicApiKey", CLAUDE_KEY]);
    assert!(rig.audit().contains(&("assistant.setKey".to_owned(), "{}".to_owned())));
    never_leaked(&rig, CLAUDE_KEY, &[status.to_string()]);
    // The panel heard about it.
    let updates = rig.assistant_updates();
    assert_eq!(updates.last().unwrap()["configured"], true);
    // Clearing forgets the key and tells the panel.
    let cleared = rig.call("assistant.clearKey", json!({})).unwrap();
    assert_eq!((cleared["configured"].clone(), cleared["keyHint"].clone()), (json!(false), Value::Null));
    assert!(rig.secrets().is_empty());
    assert_eq!(rig.assistant_updates().last().unwrap()["configured"], false);
    assert!(rig.audit().contains(&("assistant.clearKey".to_owned(), "{}".to_owned())));
}

#[test]
fn a_key_the_provider_refuses_is_not_stored_and_the_answer_does_not_hold_it() {
    let rig = rig(vec![Recorded::new(MODELS_URL, 401, r#"{"type":"error","error":{"message":"invalid"}}"#)]);
    let err = rig.call("assistant.setKey", json!({ "apiKey": CLAUDE_KEY })).unwrap_err();
    assert_eq!(err.code, "assistant.bad_key");
    assert_eq!(err.message, "The Anthropic API key was not accepted. Check it in Settings → Assistant.");
    assert!(rig.secrets().is_empty());
    assert!(!rig.audit().iter().any(|(a, _)| a == "assistant.setKey"));
    // A provider that repeats the key in its complaint does not get it into the error.
    let rig = self::rig(vec![Recorded::new(MODELS_URL, 400, &format!(r#"{{"error":{{"message":"bad key {CLAUDE_KEY}"}}}}"#))]);
    let err = rig.call("assistant.setKey", json!({ "apiKey": CLAUDE_KEY })).unwrap_err();
    assert_eq!(err.code, "assistant.bad_key");
    assert!(err.message.starts_with("The request was rejected: 400 "));
    never_leaked(&rig, CLAUDE_KEY, &[err.message, format!("{:?}", err.details)]);
    assert!(rig.secrets().is_empty());
}

#[test]
fn a_key_that_cannot_be_one_is_refused_before_anything_is_sent() {
    let rig = rig(vec![]);
    for (input, why) in [
        (json!({ "apiKey": "" }), "empty"),
        (json!({ "apiKey": "   " }), "blank"),
        (json!({ "apiKey": "sk-ant-short" }), "short Claude key"),
        (json!({ "apiKey": "not-an-anthropic-key-at-all-1234" }), "Claude key of the wrong shape"),
        (json!({ "apiKey": "short", "provider": "mistral" }), "short key"),
        (json!({ "apiKey": "has a space inside", "provider": "mistral" }), "key with spaces"),
        (json!({ "apiKey": CLAUDE_KEY, "provider": "nonsense" }), "unknown provider"),
        (json!({ "apiKey": CLAUDE_KEY, "extra": 1 }), "unknown field"),
        (json!({}), "no key"),
        (json!({ "apiKey": "x".repeat(501), "provider": "mistral" }), "too long"),
    ] {
        assert_eq!(rig.call("assistant.setKey", input).unwrap_err().code, "op.invalid_input", "{why}");
    }
    assert_eq!(
        rig.call("assistant.setKey", json!({ "apiKey": OTHER_KEY, "provider": "custom-nothere" })).unwrap_err().code,
        "assistant.unknown_provider"
    );
    assert!(rig.http.requests().is_empty());
    assert!(rig.secrets().is_empty());
}

#[test]
fn a_custom_provider_is_added_checked_listed_renamed_and_removed_with_its_key() {
    let rig = rig(vec![
        Recorded::new("https://models.example.com/v1/models", 200, r#"{"data":[{"id":"zeta"},{"id":"alpha"}]}"#),
        Recorded::new("https://models.example.com/v1/models", 200, r#"{"data":[{"id":"zeta"},{"id":"alpha"}]}"#),
    ]);
    let settings = rig
        .call(
            "assistant.addProvider",
            json!({ "name": " Study ", "baseUrl": "https://models.example.com/v1", "chatModel": "alpha", "csvModel": "" }),
        )
        .unwrap();
    let id = settings["aiProvider"].as_str().unwrap().to_owned();
    assert!(id.starts_with("custom-") && id.len() == "custom-".len() + 12, "{id}");
    assert_eq!(settings["aiBaseUrl"], "https://models.example.com/v1");
    assert_eq!(settings["aiProviders"][&id]["name"], "Study");
    assert_eq!(settings["aiProviders"]["anthropic"]["chatModel"], "");
    // It sits on the internet, so it needs a key; then it is configured, and shows who gets the data.
    let status = rig.call("assistant.status", json!({})).unwrap();
    assert_eq!(
        (status["provider"].clone(), status["providerName"].clone(), status["configured"].clone()),
        (json!(id), json!("Assistant"), json!(false))
    );
    assert_eq!(status["company"], "the server you entered");
    let status = rig.call("assistant.setKey", json!({ "apiKey": OTHER_KEY, "provider": id })).unwrap();
    assert_eq!(status["configured"], true);
    assert_eq!(rig.secrets(), [format!("aiKey.{id}"), OTHER_KEY.to_owned()]);
    // The models are listed from its own address, with its own key.
    assert_eq!(rig.call("assistant.models", json!({})).unwrap(), json!(["alpha", "zeta"]));
    for sent in rig.http.requests() {
        assert_eq!(sent.url, "https://models.example.com/v1/models");
        assert!(sent.headers.contains(&("authorization".to_owned(), format!("Bearer {OTHER_KEY}"))));
    }
    // Renamed, then removed: Claude takes over again and the key is gone.
    let renamed = rig.call("assistant.renameProvider", json!({ "id": id, "name": "Home study" })).unwrap();
    assert_eq!(renamed["aiProviders"][&id]["name"], "Home study");
    assert_eq!(rig.call("assistant.status", json!({})).unwrap()["provider"], id.as_str());
    let removed = rig.call("assistant.removeProvider", json!({ "id": id })).unwrap();
    assert_eq!(removed["aiProvider"], "anthropic");
    assert!(removed["aiProviders"].get(&id).is_none());
    assert!(rig.secrets().is_empty());
    let audit = rig.audit();
    assert!(audit
        .iter()
        .any(|(a, d)| a == "assistant.addProvider" && d.starts_with(r#"{"name":"Study","baseUrl":"https://models.example.com/v1""#)));
    never_leaked(&rig, OTHER_KEY, &[]);
    // A provider that is not in the list, and one that is not custom, can be neither renamed nor removed.
    for id in [id.as_str(), "mistral", "custom"] {
        assert_eq!(
            rig.call("assistant.renameProvider", json!({ "id": id, "name": "x" })).unwrap_err().code,
            "assistant.unknown_provider",
            "{id}"
        );
        assert_eq!(rig.call("assistant.removeProvider", json!({ "id": id })).unwrap_err().code, "assistant.unknown_provider", "{id}");
    }
}

#[test]
fn providers_must_be_valid_and_their_addresses_safe_for_a_key() {
    let rig = rig(vec![]);
    let add = |patch: Value| {
        let mut input = json!({ "name": "A", "baseUrl": "https://a.example.com/v1", "chatModel": "m", "csvModel": "" });
        for (k, v) in patch.as_object().unwrap() {
            input[k] = v.clone();
        }
        rig.call("assistant.addProvider", input)
    };
    assert_eq!(add(json!({ "name": "  " })).unwrap_err().code, "op.invalid_input");
    assert_eq!(add(json!({ "name": "n".repeat(61) })).unwrap_err().code, "op.invalid_input");
    for url in [
        "",
        "not a url",
        "ftp://a.example.com",
        "http://a.example.com/v1",
        "https://user:pw@a.example.com/v1",
        &format!("https://a.example.com/{}", "p".repeat(300)),
    ] {
        assert_eq!(add(json!({ "baseUrl": url })).unwrap_err().code, "op.invalid_input", "{url}");
    }
    assert_eq!(add(json!({ "chatModel": "m".repeat(201) })).unwrap_err().code, "op.invalid_input");
    assert_eq!(rig.call("assistant.addProvider", json!({ "name": "A" })).unwrap_err().code, "op.invalid_input");
    // Plain http is fine on this computer and the local network.
    for url in [
        "http://localhost:11434/v1",
        "http://192.168.1.20:8080/v1",
        "http://127.0.0.1/v1",
        "http://[::1]:5000/v1",
        "https://a.example.com/v1",
    ] {
        add(json!({ "baseUrl": url })).unwrap_or_else(|e| panic!("{url}: {e:?}"));
    }
    assert_eq!(rig.call("assistant.renameProvider", json!({ "id": "custom-x", "name": "" })).unwrap_err().code, "op.invalid_input");
    assert_eq!(rig.call("assistant.renameProvider", json!({ "id": "bogus", "name": "x" })).unwrap_err().code, "op.invalid_input");
}

#[test]
fn the_models_of_claude_are_the_four_it_is_offered_with_and_need_no_request() {
    let rig = rig(vec![]);
    assert_eq!(
        rig.call("assistant.models", json!({})).unwrap(),
        json!(["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"])
    );
    assert!(rig.http.requests().is_empty());
}

#[test]
fn a_provider_that_cannot_be_asked_is_reported_in_words() {
    let rig = rig(vec![Recorded::new("http://localhost:11434/v1/models", 404, r#"{"error":"nothing here"}"#)]);
    rig.call("assistant.configure", json!({ "aiProvider": "ollama" })).unwrap();
    let err = rig.call("assistant.models", json!({})).unwrap_err();
    assert_eq!(err.code, "assistant.models");
    assert_eq!(err.message, "Ollama doesn’t know this model or address (nothing here). Check them in Settings → Assistant.");
    // Nothing is recorded any more: the call fails as a lost connection, three times (retried twice).
    let err = rig.call("assistant.models", json!({})).unwrap_err();
    assert_eq!(err.code, "assistant.models");
    assert!(err.message.starts_with("Can’t reach Ollama ("), "{}", err.message);
}

#[test]
fn configure_switches_providers_keeps_what_was_typed_and_lowers_an_effort_a_model_cannot_have() {
    let rig = rig(vec![]);
    let s = rig.call("assistant.configure", json!({ "aiProvider": "mistral" })).unwrap();
    assert_eq!((s["aiProvider"].clone(), s["aiChatModel"].clone()), (json!("mistral"), json!("mistral-large-latest")));
    let s = rig.call("assistant.configure", json!({ "aiChatModel": "mistral-small-latest", "aiReasoning": "low" })).unwrap();
    assert_eq!((s["aiChatModel"].clone(), s["aiReasoning"].clone()), (json!("mistral-small-latest"), json!("low")));
    let s = rig.call("assistant.configure", json!({ "aiProvider": "anthropic" })).unwrap();
    assert_eq!(s["aiProviders"]["mistral"]["chatModel"], "mistral-small-latest");
    let s = rig.call("assistant.configure", json!({ "aiProvider": "mistral" })).unwrap();
    assert_eq!(s["aiChatModel"], "mistral-small-latest");
    // Opus cannot stop thinking: "off" becomes "low"; Sonnet can.
    let s = rig.call("assistant.configure", json!({ "chatModel": "claude-opus-5-5", "chatEffort": "off" })).unwrap();
    assert_eq!((s["chatModel"].clone(), s["chatEffort"].clone()), (json!("claude-opus-5-5"), json!("low")));
    let s = rig.call("assistant.configure", json!({ "chatModel": "claude-sonnet-5-5", "chatEffort": "off" })).unwrap();
    assert_eq!(s["chatEffort"], "off");
    let s = rig.call("assistant.configure", json!({ "csvModel": "claude-fable-5-2" })).unwrap();
    assert_eq!(s["csvEffort"], "medium");
    let s = rig.call("assistant.configure", json!({ "csvEffort": "max", "mcpEnabled": true, "pageContextEnabled": false })).unwrap();
    assert_eq!(
        (s["csvEffort"].clone(), s["mcpEnabled"].clone(), s["pageContextEnabled"].clone()),
        (json!("max"), json!(true), json!(false))
    );
    let s = rig
        .call(
            "assistant.configure",
            json!({ "permissions": { "mode": "custom", "rules": { "rules": "allow", "balances": "ask" }, "mcpAlwaysAsk": false } }),
        )
        .unwrap();
    assert_eq!(s["permissions"], json!({ "mode": "custom", "rules": { "rules": "allow", "balances": "ask" }, "mcpAlwaysAsk": false }));
    assert_eq!(rig.call("assistant.configure", json!({ "aiBaseUrl": null })).unwrap()["aiBaseUrl"], Value::Null);
    assert!(rig.audit().iter().any(|(a, d)| a == "assistant.configure" && d == r#"{"aiProvider":"mistral"}"#));
}

#[test]
fn configure_refuses_what_the_contract_refuses() {
    let rig = rig(vec![]);
    for (input, why) in [
        (json!({ "chatModel": "gpt-5" }), "model"),
        (json!({ "chatEffort": "extreme" }), "effort"),
        (json!({ "aiReasoning": "xhigh" }), "reasoning"),
        (json!({ "aiProvider": "nope" }), "provider id"),
        (json!({ "aiBaseUrl": "http://example.com/v1" }), "address"),
        (json!({ "aiBaseUrl": "" }), "empty address"),
        (json!({ "aiChatModel": null }), "null model"),
        (json!({ "mcpEnabled": "yes" }), "not a boolean"),
        (json!({ "permissions": { "mode": "trust" } }), "permissions missing fields"),
        (
            json!({ "permissions": { "mode": "trust", "rules": { "everything": "allow" }, "mcpAlwaysAsk": true } }),
            "unknown permission kind",
        ),
        (json!({ "permissions": { "mode": "trust", "rules": { "rules": "always" }, "mcpAlwaysAsk": true } }), "unknown rule"),
        (json!({ "assistantEnabled": false }), "a setting that is not its own"),
        (json!({ "hideAccountNumbers": false }), "another setting"),
    ] {
        assert_eq!(rig.call("assistant.configure", input).unwrap_err().code, "op.invalid_input", "{why}");
    }
    assert_eq!(rig.call("assistant.configure", json!({ "aiProvider": "custom-nothere" })).unwrap_err().code, "assistant.unknown_provider");
    // Nothing was written.
    assert!(rig.audit().iter().all(|(a, _)| a != "assistant.configure"));
}

const ASSISTANT_A1: [&str; 8] = [
    "assistant.status",
    "assistant.setKey",
    "assistant.models",
    "assistant.clearKey",
    "assistant.addProvider",
    "assistant.renameProvider",
    "assistant.removeProvider",
    "assistant.configure",
];

#[test]
fn with_the_assistant_switched_off_every_assistant_operation_is_refused() {
    let rig = rig(vec![]);
    rig.call("settings.update", json!({ "assistantEnabled": false })).unwrap();
    let inputs = [
        json!({}),
        json!({ "apiKey": CLAUDE_KEY }),
        json!({}),
        json!({}),
        json!({ "name": "A", "baseUrl": "https://a.example.com/v1", "chatModel": "m", "csvModel": "" }),
        json!({ "id": "custom-x", "name": "n" }),
        json!({ "id": "custom-x" }),
        json!({ "chatModel": "claude-opus-5-5" }),
    ];
    for (op, input) in ASSISTANT_A1.into_iter().zip(inputs) {
        let err = rig.call(op, input).unwrap_err();
        assert_eq!(err.code, "assistant.disabled", "{op}");
    }
    assert!(rig.http.requests().is_empty());
    assert!(rig.secrets().is_empty());
    // The switch of the Claude apps stays reachable, and nothing else with it.
    assert_eq!(rig.call("assistant.configure", json!({ "mcpEnabled": true })).unwrap()["mcpEnabled"], true);
    assert_eq!(
        rig.call("assistant.configure", json!({ "mcpEnabled": false, "chatEffort": "low" })).unwrap_err().code,
        "assistant.disabled"
    );
    // Switched on again, the operations work.
    rig.call("settings.update", json!({ "assistantEnabled": true })).unwrap();
    assert_eq!(rig.call("assistant.status", json!({})).unwrap()["configured"], false);
}

#[test]
fn the_assistant_itself_can_change_none_of_it() {
    let rig = rig(vec![]);
    for op in ASSISTANT_A1 {
        let err = block_on(rig.service.invoke_as(Actor::Assistant, op, json!({}))).unwrap_err();
        assert_eq!(err.code, "op.denied", "{op}");
        let err = block_on(rig.service.invoke_as(Actor::System, op, json!({}))).unwrap_err();
        assert_eq!(err.code, "op.denied", "{op}");
    }
    // Nor can it write them through the settings operation.
    for input in [
        json!({ "assistantEnabled": false }),
        json!({ "aiProvider": "mistral" }),
        json!({ "permissions": { "mode": "trust", "rules": {}, "mcpAlwaysAsk": false } }),
        json!({ "warningNotices": false }),
        json!({ "seenWarnings": ["budget:2026-11:3:over"] }),
    ] {
        assert!(block_on(rig.service.invoke_as(Actor::Assistant, "settings.update", input)).is_err());
    }
    assert!(rig.http.requests().is_empty());
}

#[test]
fn the_operations_need_a_login_and_a_dev_rule_is_not_in_play() {
    let rig = rig(vec![]);
    rig.call("auth.lock", json!({})).unwrap();
    for op in ASSISTANT_A1 {
        assert_eq!(rig.call(op, json!({})).unwrap_err().code, "auth.locked", "{op}");
    }
    assert!(std::env::var("FINORA_SKIP_KEY_CHECK").is_err(), "this test run must check keys");
}
