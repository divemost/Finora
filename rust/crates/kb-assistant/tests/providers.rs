//! The provider store (what is kept per provider in the settings) and the two HTTP clients, against a scripted network.
mod common;
use common::{reply, Answer, Script};
use kb_assistant::providers::claude::{check_key, claude_failure, explain_error, ClaudeError};
use kb_assistant::providers::openai::{chat_models, explain_provider_error, list_models, provider_failure, request, ProviderFailure};
use kb_assistant::providers::*;
use kb_assistant::{Failure, Secret};
use serde_json::{json, Map, Value};
use std::time::Duration;

fn settings(v: Value) -> Map<String, Value> {
    let mut s = kb_core::settings::defaults();
    for (k, v) in v.as_object().unwrap() {
        s.insert(k.clone(), v.clone());
    }
    s
}

fn provider(id: &str, base: &str, key: Option<&str>) -> ActiveProvider {
    let s = settings(json!({ "aiProvider": id, "aiBaseUrl": base, "aiChatModel": "m" }));
    active_provider(&s, key.map(|k| Secret::new(k.to_owned())))
}

const NEVER: &dyn Fn() -> bool = &|| false;

#[test]
fn provider_ids() {
    for id in ["anthropic", "mistral", "gemini", "custom", "custom-ab12", "custom-0"] {
        assert!(is_provider_id(id), "{id}");
    }
    for id in ["", "claude", "Custom", "custom-", "custom-AB", "custom-ab_c", "customx", "custom-aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"]
    {
        assert!(!is_provider_id(id), "{id}");
    }
}

#[test]
fn the_provider_in_use_and_what_is_missing() {
    let claude = active_provider(&settings(json!({})), None);
    assert_eq!(provider_gap(&claude.resolved, None), Some(Gap::Key));
    assert!(!claude.is_configured());
    let with_key = active_provider(&settings(json!({})), Some(Secret::new("sk-ant-x".into())));
    assert!(with_key.is_configured());
    // A local server needs no key; a custom one on the internet does; an address and a model are needed.
    assert_eq!(provider_gap(&provider("ollama", "", None).resolved, None), None);
    assert_eq!(provider("ollama", "", None).resolved.base_url, "http://localhost:11434/v1");
    let local = active_provider(
        &settings(json!({ "aiProvider": "custom-a", "aiBaseUrl": "http://192.168.1.5:1234/v1", "aiChatModel": "m", "aiProviders": {} })),
        None,
    );
    assert!(local.is_configured());
    let online = active_provider(
        &settings(json!({ "aiProvider": "custom-a", "aiBaseUrl": "https://api.example.com/v1", "aiChatModel": "m" })),
        None,
    );
    assert_eq!(provider_gap(&online.resolved, None), Some(Gap::Key));
    let bad_url = active_provider(
        &settings(json!({ "aiProvider": "custom-a", "aiBaseUrl": "http://example.com/v1", "aiChatModel": "m" })),
        Some(Secret::new("k".into())),
    );
    assert_eq!(provider_gap(&bad_url.resolved, bad_url.key.as_ref()), Some(Gap::Url));
    assert_eq!(configured_gap_error(&bad_url).unwrap().0, "assistant.bad_url");
    let no_model = active_provider(&settings(json!({ "aiProvider": "mistral" })), Some(Secret::new("k".into())));
    assert_eq!(configured_gap_error(&no_model).unwrap().1, "Choose a Mistral model in Settings → Assistant first.");
    assert_eq!(configured_gap_error(&claude).unwrap().1, "Add your Anthropic API key in Settings → Assistant first.");
}

#[test]
fn the_address_shown_is_the_host_of_an_online_provider_and_the_whole_address_of_a_local_one() {
    assert_eq!(provider("mistral", "", None).shown_address(), "api.mistral.ai");
    assert_eq!(provider("ollama", "http://localhost:11434/v1", None).shown_address(), "http://localhost:11434/v1");
}

#[test]
fn switching_saves_the_old_values_and_restores_the_new_ones() {
    let s = settings(json!({ "aiProvider": "mistral", "aiChatModel": "mistral-large-latest", "aiCsvModel": "", "aiPdfModel": "p" }));
    let patch = switch_provider(&s, "ollama");
    assert_eq!(patch["aiProvider"], "ollama");
    assert_eq!(patch["aiBaseUrl"], Value::Null);
    assert_eq!(patch["aiChatModel"], "");
    assert_eq!(
        patch["aiProviders"]["mistral"],
        json!({ "baseUrl": null, "chatModel": "mistral-large-latest", "csvModel": "", "pdfModel": "p" })
    );
    // Coming back restores them; a provider never used starts from its suggested model.
    let mut back = s.clone();
    back.extend(patch.clone());
    assert_eq!(switch_provider(&back, "mistral")["aiChatModel"], "mistral-large-latest");
    assert_eq!(switch_provider(&s, "groq")["aiChatModel"], "openai/gpt-oss-120b");
    assert_eq!(
        patch.keys().map(String::as_str).collect::<Vec<_>>(),
        ["aiProvider", "aiBaseUrl", "aiChatModel", "aiCsvModel", "aiPdfModel", "aiProviders"]
    );
}

#[test]
fn custom_providers_are_added_renamed_and_removed() {
    let mut s = settings(json!({}));
    let init = NewProvider { name: "Home", base_url: "http://localhost:8080/v1", chat_model: "llama", csv_model: "" };
    s.extend(add_custom_provider(&s, "custom-abc", &init));
    assert_eq!(s["aiProvider"], "custom-abc");
    assert_eq!(s["aiBaseUrl"], "http://localhost:8080/v1");
    assert_eq!(s["aiChatModel"], "llama");
    assert_eq!(s["aiProviders"]["anthropic"]["chatModel"], "");
    assert_eq!(custom_providers(&s), vec![CustomProvider { id: "custom-abc".into(), name: "Home".into() }]);
    assert!(is_known_provider(&s, "custom-abc") && is_known_provider(&s, "mistral") && !is_known_provider(&s, "custom-zzz"));
    assert_eq!(resolve_provider(&s, None).preset.name, "Home");
    s.extend(rename_custom_provider(&s, "custom-abc", "Study"));
    assert_eq!(custom_providers(&s)[0].name, "Study");
    // The one in use that predates the list counts too, under the default name.
    let old = settings(json!({ "aiProvider": "custom" }));
    assert_eq!(custom_providers(&old), vec![CustomProvider { id: "custom".into(), name: "Other (OpenAI-compatible)".into() }]);
    // Removing the one in use hands over to Claude and forgets the entry.
    let patch = remove_custom_provider(&s, "custom-abc");
    assert_eq!(patch["aiProvider"], "anthropic");
    assert!(patch["aiProviders"].get("custom-abc").is_none());
    // Removing another one leaves the settings in use alone.
    let mut two = s.clone();
    two.extend(add_custom_provider(
        &two,
        "custom-def",
        &NewProvider { name: "B", base_url: "https://x.example/v1", chat_model: "m", csv_model: "" },
    ));
    let patch = remove_custom_provider(&two, "custom-abc");
    assert!(patch.get("aiProvider").is_none());
    assert_eq!(patch["aiProviders"].as_object().unwrap().keys().collect::<Vec<_>>(), ["anthropic", "custom-def"]);
    assert_eq!(new_custom_id("AB-12_34 cdEF5678"), "custom-ab1234cdef56");
}

#[test]
fn models_that_can_chat_with_tools_are_listed_once_by_their_latest_name() {
    let body = json!({ "data": [
        { "id": "mistral-large-2411", "aliases": ["mistral-large-latest"], "capabilities": { "completion_chat": true, "function_calling": true } },
        { "id": "mistral-large-latest", "aliases": ["mistral-large-2411"], "capabilities": { "completion_chat": true, "function_calling": true } },
        { "id": "mistral-embed", "capabilities": { "completion_chat": false, "function_calling": false } },
        { "id": "old", "deprecation": "2025-01-01" },
        { "id": "models/gemini-2.5-flash" },
        { "name": "named" },
        { "id": "" },
        "text"
    ] });
    assert_eq!(chat_models(&body).unwrap(), ["gemini-2.5-flash", "mistral-large-latest", "named"]);
    assert_eq!(chat_models(&json!({ "models": [{ "id": "b" }, { "id": "a" }, { "id": "a" }] })).unwrap(), ["a", "b"]);
    assert_eq!(chat_models(&json!({})).unwrap(), Vec::<String>::new());
    assert_eq!(chat_models(&json!([])).unwrap(), Vec::<String>::new());
    assert!(chat_models(&Value::Null).is_none());
    assert!(chat_models(&json!({ "data": "x" })).is_none());
    assert!(chat_models(&json!({ "data": [null] })).is_none());
}

#[test]
fn the_list_of_models_is_asked_at_the_providers_own_address_with_its_key() {
    let net = Script::new(vec![reply(200, r#"{"data":[{"id":"b"},{"id":"a"}]}"#)]);
    let p = provider("openrouter", "", Some("sk-or-secret-key"));
    assert_eq!(list_models(&net, &p, NEVER).unwrap(), ["a", "b"]);
    let sent = &net.requests()[0];
    assert_eq!((sent.method, sent.url.as_str()), ("GET", "https://openrouter.ai/api/v1/models"));
    assert!(sent.headers.contains(&("authorization".into(), "Bearer sk-or-secret-key".into())));
    assert!(sent.headers.contains(&("x-title".into(), "Kasboek".into())));
    // A key is never printed, not even by the debug output of the request.
    assert!(!format!("{sent:?}").contains("secret-key"));
    assert!(!format!("{p:?}").contains("secret-key"));
}

#[test]
fn a_key_is_not_sent_to_an_address_it_must_not_travel_to() {
    // Only an https address or one on this computer or network gets the key (the settings refuse any other; this is the last stop).
    let net = Script::new(vec![reply(200, r#"{"data":[]}"#), reply(200, r#"{"data":[]}"#)]);
    let evil = provider("custom-a", "http://evil.example.com/v1", Some("sk-key-12345"));
    list_models(&net, &evil, NEVER).unwrap();
    let local = provider("custom-a", "http://127.0.0.1:1234/v1/", Some("sk-key-12345"));
    list_models(&net, &local, NEVER).unwrap();
    let seen = net.requests();
    assert!(!seen[0].headers.iter().any(|(n, _)| n == "authorization"));
    assert_eq!(seen[1].url, "http://127.0.0.1:1234/v1/models");
    assert!(seen[1].headers.iter().any(|(n, _)| n == "authorization"));
}

fn failing(status: u16, body: &str, name: &str) -> String {
    let net = Script::new(vec![reply(status, body)]);
    let err = list_models(&net, &provider("mistral", "", Some("k")), NEVER).unwrap_err();
    explain_provider_error(&err, name)
}

#[test]
fn provider_errors_are_explained_in_plain_language() {
    assert_eq!(failing(401, "{}", "Mistral"), "The Mistral API key was not accepted. Check it in Settings → Assistant.");
    assert_eq!(
        failing(403, r#"{"error":{"message":"no access"}}"#, "Mistral"),
        "Mistral refused this request (no access). The key may not have access to this model."
    );
    assert_eq!(
        failing(404, r#"{"error":"gone"}"#, "Mistral"),
        "Mistral doesn’t know this model or address (gone). Check them in Settings → Assistant."
    );
    assert_eq!(
        failing(400, r#"{"message":"bad"}"#, "Mistral"),
        "Mistral rejected the request (bad). This model may not support tools; try another model."
    );
    assert_eq!(failing(422, "not json", "Mistral"), "Mistral rejected the request. This model may not support tools; try another model.");
    assert_eq!(failing(418, "", "Mistral"), "Mistral returned an error (418). Try again.");
    // A message is cut at 300 characters.
    let long = format!(r#"{{"error":{{"message":"{}"}}}}"#, "x".repeat(400));
    assert!(failing(403, &long, "G").contains(&format!("({})", "x".repeat(300))));
    assert_eq!(
        explain_provider_error(
            &ProviderFailure::Status(kb_assistant::providers::openai::ProviderError { status: 0, message: "refused".into() }),
            "Ollama"
        ),
        "Can’t reach Ollama (refused). Check the address and your connection, and that Ollama is running."
    );
    assert_eq!(explain_provider_error(&ProviderFailure::Unreadable, "X"), "Something went wrong talking to X.");
    assert_eq!(
        provider_failure(&ProviderFailure::Status(kb_assistant::providers::openai::ProviderError { status: 429, message: "m".into() })),
        json!({ "kind": "rate_limit", "status": 429, "message": "m" })
    );
}

#[test]
fn a_server_that_repeats_the_key_does_not_get_it_into_the_error() {
    let net = Script::new(vec![reply(401, r#"{"error":{"message":"Incorrect API key provided: sk-live-0123456789"}}"#)]);
    let err = list_models(&net, &provider("custom-a", "https://api.example.com/v1", Some("sk-live-0123456789")), NEVER).unwrap_err();
    let text = explain_provider_error(&err, "X");
    assert!(!text.contains("0123456789") && !format!("{err:?}").contains("0123456789"), "{text}");
    let net = Script::new(vec![reply(403, r#"{"error":{"message":"key sk-live-0123456789 may not"}}"#)]);
    let err = list_models(&net, &provider("custom-a", "https://api.example.com/v1", Some("sk-live-0123456789")), NEVER).unwrap_err();
    assert_eq!(explain_provider_error(&err, "X"), "X refused this request (key … may not). The key may not have access to this model.");
}

#[test]
fn rate_limits_and_server_errors_are_retried_twice_then_reported() {
    let net = Script::new(vec![reply(503, ""), reply(429, ""), reply(200, r#"{"data":[{"id":"a"}]}"#)]);
    assert_eq!(list_models(&net, &provider("mistral", "", Some("k")), NEVER).unwrap(), ["a"]);
    assert_eq!(*net.pauses.lock().unwrap(), [1000, 3000]);
    let net = Script::new(vec![reply(500, ""), reply(500, ""), reply(500, "")]);
    let err = list_models(&net, &provider("mistral", "", Some("k")), NEVER).unwrap_err();
    assert_eq!(explain_provider_error(&err, "M"), "M returned an error (500). Try again.");
    assert_eq!(net.requests().len(), 3);
    // A client error is not retried; a long Retry-After is not waited for.
    let net = Script::new(vec![reply(401, "")]);
    list_models(&net, &provider("mistral", "", Some("k")), NEVER).unwrap_err();
    assert_eq!(net.requests().len(), 1);
    let net = Script::new(vec![Answer::Reply(429, vec![("Retry-After", "60")], String::new())]);
    list_models(&net, &provider("mistral", "", Some("k")), NEVER).unwrap_err();
    assert_eq!(net.requests().len(), 1);
    let net = Script::new(vec![Answer::Reply(429, vec![("retry-after", "2")], String::new()), reply(200, r#"{"data":[]}"#)]);
    list_models(&net, &provider("mistral", "", Some("k")), NEVER).unwrap();
    assert_eq!(*net.pauses.lock().unwrap(), [2000]);
}

#[test]
fn no_answer_is_retried_then_told_with_the_reason() {
    let net = Script::new(vec![
        Answer::Fail(Failure::Network("a".into())),
        Answer::Fail(Failure::Network("b".into())),
        Answer::Fail(Failure::Network("connection refused".into())),
    ]);
    let err = list_models(&net, &provider("ollama", "", None), NEVER).unwrap_err();
    assert_eq!(
        explain_provider_error(&err, "Ollama"),
        "Can’t reach Ollama (connection refused). Check the address and your connection, and that Ollama is running."
    );
    let net = Script::new(vec![Answer::Fail(Failure::Timeout)]);
    let err = list_models(&net, &provider("ollama", "", None), NEVER).unwrap_err();
    assert_eq!(
        explain_provider_error(&err, "Ollama"),
        "Can’t reach Ollama (no answer within 30 seconds). Check the address and your connection, and that Ollama is running."
    );
    assert_eq!(provider_failure(&err)["kind"], "network");
    let net = Script::new(vec![Answer::Fail(Failure::Cancelled)]);
    assert_eq!(list_models(&net, &provider("ollama", "", None), NEVER).unwrap_err(), ProviderFailure::Cancelled);
    // A time limit that the pauses would run past ends the call at once.
    let net = Script::new(vec![reply(503, "")]);
    let err = request(&net, &provider("ollama", "", None), "/models", "GET", None, NEVER, Duration::from_millis(500)).unwrap_err();
    assert_eq!(
        err,
        ProviderFailure::Status(kb_assistant::providers::openai::ProviderError { status: 0, message: "no answer within 1 seconds".into() })
    );
}

#[test]
fn an_answer_that_is_not_a_list_is_unreadable() {
    let net = Script::new(vec![reply(200, "<html>")]);
    assert_eq!(list_models(&net, &provider("mistral", "", Some("k")), NEVER).unwrap_err(), ProviderFailure::Unreadable);
}

fn claude_key() -> Secret {
    Secret::new("sk-ant-api03-0123456789abcdefghij".to_owned())
}

#[test]
fn claude_checks_a_key_with_one_model_request() {
    let net = Script::new(vec![reply(200, r#"{"data":[],"has_more":false}"#)]);
    check_key(&net, &claude_key(), NEVER).unwrap();
    let sent = &net.requests()[0];
    assert_eq!((sent.method, sent.url.as_str()), ("GET", "https://api.anthropic.com/v1/models?limit=1"));
    assert!(sent.headers.contains(&("authorization".into(), "Bearer sk-ant-api03-0123456789abcdefghij".into())));
    assert!(sent.headers.contains(&("anthropic-version".into(), "2026-10-21".into())));
    assert_eq!(sent.timeout, Duration::from_secs(20));
    assert!(sent.body.is_none());
}

fn claude_fails(answers: Vec<Answer>) -> (ClaudeError, usize) {
    let net = Script::new(answers);
    let err = check_key(&net, &claude_key(), NEVER).unwrap_err();
    (err, net.requests().len())
}

#[test]
fn claude_errors_are_explained_and_the_retries_follow_the_sdk() {
    let text = |e: &ClaudeError| explain_error(e);
    assert_eq!(text(&claude_fails(vec![reply(401, "{}")]).0), "The Anthropic API key was not accepted. Check it in Settings → Assistant.");
    assert_eq!(
        text(&claude_fails(vec![reply(403, "{}")]).0),
        "This API key may not use that model. Pick another model in Settings → Assistant."
    );
    // A rate limit or a server error is tried once more, then reported.
    let (e, n) = claude_fails(vec![reply(429, ""), reply(429, "")]);
    assert_eq!((text(&e).as_str(), n), ("Anthropic is rate-limiting this key right now. Try again in a minute.", 2));
    let (e, n) = claude_fails(vec![reply(529, ""), reply(503, "")]);
    assert_eq!((text(&e).as_str(), n), ("Anthropic returned an error (503). Try again.", 2));
    let (e, n) = claude_fails(vec![reply(404, "")]);
    assert_eq!((text(&e).as_str(), n), ("Anthropic returned an error (404). Try again.", 1));
    // No answer is tried once more too.
    let (e, n) = claude_fails(vec![Answer::Fail(Failure::Network("x".into())), Answer::Fail(Failure::Timeout)]);
    assert_eq!((text(&e).as_str(), n), ("Can’t reach Anthropic. Check your internet connection.", 2));
    // A retry that works ends well.
    let net = Script::new(vec![reply(500, ""), reply(200, "{}")]);
    check_key(&net, &claude_key(), NEVER).unwrap();
}

#[test]
fn a_rejected_request_says_what_the_body_says_the_way_the_sdk_words_it() {
    let (e, _) = claude_fails(vec![reply(400, r#"{"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#)]);
    assert_eq!(
        explain_error(&e),
        r#"The request was rejected: 400 {"type":"error","error":{"type":"invalid_request_error","message":"bad"}}"#
    );
    let (e, _) = claude_fails(vec![reply(400, r#"{"message":"plain"}"#)]);
    assert_eq!(explain_error(&e), "The request was rejected: 400 plain");
    let (e, _) = claude_fails(vec![reply(400, "oops")]);
    assert_eq!(explain_error(&e), "The request was rejected: 400 oops");
    let (e, _) = claude_fails(vec![reply(400, "")]);
    assert_eq!(explain_error(&e), "The request was rejected: 400 status code (no body)");
    assert_eq!(claude_failure(&e), json!({ "kind": "bad_request", "status": 400, "message": "400 status code (no body)" }));
    assert_eq!(claude_failure(&ClaudeError::Connection)["kind"], "network");
}

#[test]
fn claude_never_puts_the_key_in_an_error() {
    let (e, _) = claude_fails(vec![reply(400, r#"{"error":{"message":"invalid x-api-key sk-ant-api03-0123456789abcdefghij"}}"#)]);
    let shown = format!("{} {e:?} {}", explain_error(&e), claude_failure(&e));
    assert!(!shown.contains("0123456789abcdefghij"), "{shown}");
}
