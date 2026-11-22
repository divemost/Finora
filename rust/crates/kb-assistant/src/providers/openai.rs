//! The OpenAI-compatible Chat Completions format (Mistral, Groq, DeepSeek, Ollama, LM Studio, OpenRouter, Together, Fireworks,
//! Gemini and others), as far as batch A1 needs it: the request with its retries (`request`), the list of models (`listModels`,
//! `chatModels`) and the plain-language errors (`explainProviderError`, `providerFailure`). The chat call itself (`chat`,
//! `toOpenAi`) is in `openai_chat` (batch A2) and builds on [`request_with`].
//!
//! The key goes in one header, `Authorization: Bearer`, and only to the address of the provider it belongs to: an address that
//! is not https and not on this computer or network gets no key at all (the settings refuse such an address, this is the last
//! stop). The error texts never hold the key, also when the server repeats it.
use super::{check_base_url, ActiveProvider};
use crate::http::{Failure, HttpClient, Request, Response};
use kb_core::jsstr::{js_number, slice_units};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

/// How long one call may take before it counts as hanging, for a chat call and for the list of models.
pub const CHAT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
pub const MODELS_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest list of models accepted.
const MODELS_MAX_BODY: usize = 16 * 1024 * 1024;
const RETRY_STATUS: [u16; 5] = [429, 500, 502, 503, 504];
const RETRIES: usize = 2;

/// An error from the provider, with its HTTP status (0: no answer).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderError {
    pub status: u16,
    pub message: String,
}

/// What can go wrong with a call to a provider.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderFailure {
    Status(ProviderError),
    /// The answer could not be read (not JSON, or not the shape of one).
    Unreadable,
    /// A streamed tool call whose arguments were not valid JSON.
    ToolArguments,
    /// The job was cancelled.
    Cancelled,
}

impl ProviderFailure {
    fn status(status: u16, message: impl Into<String>) -> Self {
        Self::Status(ProviderError { status, message: message.into() })
    }
}

fn headers(p: &ActiveProvider, with_key: bool) -> Vec<(String, String)> {
    let mut h = vec![("content-type".to_owned(), "application/json".to_owned())];
    if let (true, Some(key)) = (with_key, p.key.as_ref().filter(|k| !k.is_empty())) {
        h.push(("authorization".to_owned(), format!("Bearer {}", key.expose())));
    }
    // OpenRouter asks apps to identify themselves; only the app's name is sent.
    if p.preset().id == "openrouter" {
        h.push(("x-title".to_owned(), "Kasboek".to_owned()));
    }
    h
}

/// `url`: the base address without trailing slashes, then the path.
fn url(p: &ActiveProvider, path: &str) -> String {
    format!("{}{path}", p.base_url().trim_end_matches('/'))
}

/// A server's own short message about a failed call (`failure`): the text of `error`, or of `error.message`, or `message`.
fn failure(p: &ActiveProvider, res: &Response) -> ProviderError {
    let detail = match serde_json::from_slice::<Value>(&res.body) {
        Ok(Value::Object(body)) => {
            let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
            match body.get("error") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Object(e)) if e.get("message").is_some_and(|m| !m.is_null()) => text(e.get("message")).unwrap_or_default(),
                _ => text(body.get("message")).unwrap_or_default(),
            }
        }
        _ => String::new(),
    };
    ProviderError { status: res.status, message: shown(p, slice_units(&detail, 300)) }
}

/// Text that came from outside, fit to show: never with the key in it.
fn shown(p: &ActiveProvider, text: &str) -> String {
    p.key.as_ref().map_or_else(|| text.to_owned(), |k| k.scrub(text))
}

/// How long to wait before a retry: Retry-After (in seconds) when given, else 1 s, then 3 s. `None` when the server asks for a
/// long wait: retrying sooner would only fail again. (A Retry-After in the form of a date is read as no hint.)
fn retry_delay(res: Option<&Response>, attempt: usize) -> Option<u64> {
    if let Some(header) = res.and_then(|r| r.header("retry-after")).filter(|h| !h.is_empty()) {
        let ms = js_number(header) * 1000.0;
        if ms.is_finite() && ms >= 0.0 {
            return if ms > 20_000.0 { None } else { Some(ms.round() as u64) };
        }
    }
    Some([1000, 3000].get(attempt).copied().unwrap_or(3000))
}

/// One request, retried twice on network errors and on 429/5xx answers. Retries only happen before any of the answer has
/// arrived. The time limit covers the whole call, the pauses between the tries included. Returns the successful answer.
pub fn request(
    client: &dyn HttpClient,
    p: &ActiveProvider,
    path: &str,
    method: &'static str,
    body: Option<Vec<u8>>,
    cancelled: &dyn Fn() -> bool,
    timeout: Duration,
) -> Result<Response, ProviderFailure> {
    request_with(client, p, path, method, body, cancelled, timeout, &mut |req| client.send(req), &|| false)
}

/// [`request`] with the sending left to `send` (the chat call reads a stream there and hands back the status and, for a failed
/// answer, its text). `committed` says that part of the answer has arrived: a break after that is not asked again.
#[allow(clippy::too_many_arguments)]
pub(super) fn request_with(
    client: &dyn HttpClient,
    p: &ActiveProvider,
    path: &str,
    method: &'static str,
    body: Option<Vec<u8>>,
    cancelled: &dyn Fn() -> bool,
    timeout: Duration,
    send: &mut dyn FnMut(Request) -> Result<Response, Failure>,
    committed: &dyn Fn() -> bool,
) -> Result<Response, ProviderFailure> {
    let address = url(p, path);
    // The key only travels to an address that is https or on this computer or network.
    let with_key = check_base_url(p.base_url()).is_none();
    let started = Instant::now();
    let timed_out = || ProviderFailure::status(0, format!("no answer within {} seconds", (timeout.as_millis() as f64 / 1000.0).round()));
    for attempt in 0.. {
        let left = timeout.checked_sub(started.elapsed()).filter(|d| !d.is_zero()).ok_or_else(timed_out)?;
        let sent = send(Request {
            method,
            url: address.clone(),
            headers: headers(p, with_key),
            body: body.clone(),
            max_body: MODELS_MAX_BODY,
            timeout: left,
        });
        let res = match sent {
            Ok(res) => Some(res),
            Err(Failure::Cancelled) => return Err(ProviderFailure::Cancelled),
            Err(Failure::Timeout) => return Err(timed_out()),
            Err(_) if committed() => return Err(ProviderFailure::Unreadable),
            Err(other) if attempt >= RETRIES => {
                let why = match other {
                    Failure::Network(m) => m,
                    _ => "the reply is too large".to_owned(),
                };
                return Err(ProviderFailure::status(0, shown(p, &why)));
            }
            Err(_) => None,
        };
        if let Some(res) = res.as_ref().filter(|r| r.ok()) {
            return Ok(res.clone());
        }
        let wait = retry_delay(res.as_ref(), attempt);
        if let Some(res) = &res {
            if !RETRY_STATUS.contains(&res.status) || attempt >= RETRIES || wait.is_none() {
                return Err(ProviderFailure::Status(failure(p, res)));
            }
        }
        let wait = wait.unwrap_or(3000);
        if started.elapsed() + Duration::from_millis(wait) >= timeout {
            return Err(timed_out());
        }
        if !client.pause(wait, cancelled) {
            return Err(ProviderFailure::Cancelled);
        }
    }
    unreachable!("the loop ends by returning")
}

/// Models (by address and name) that refused the reasoning fields: sent without them from then on (the chat call fills it).
static NO_REASONING: LazyLock<Mutex<HashSet<String>>> = LazyLock::new(Mutex::default);

fn reasoning_key(base_url: &str, model: &str) -> String {
    format!("{base_url}|{model}")
}

/// `reasoningIgnored`.
pub fn reasoning_ignored(p: &ActiveProvider, model: &str) -> bool {
    NO_REASONING.lock().unwrap_or_else(|e| e.into_inner()).contains(&reasoning_key(p.base_url(), model))
}

/// Remembers that this model refused the reasoning fields.
pub fn remember_reasoning_ignored(p: &ActiveProvider, model: &str) {
    NO_REASONING.lock().unwrap_or_else(|e| e.into_inner()).insert(reasoning_key(p.base_url(), model));
}

/// JavaScript truthiness of a JSON value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0 && !x.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `chatModels`: the models that can chat with tools, by name. Mistral also lists embedding, OCR and moderation models, and
/// lists one model under each of its names; those are one model, shown by the name that follows new versions (`-latest`).
/// `None` when the list is not in the shape of one (the original fails there too).
pub fn chat_models(body: &Value) -> Option<Vec<String>> {
    let list = match body {
        Value::Null => return None,
        Value::Object(o) => match (o.get("data"), o.get("models")) {
            (Some(d), _) if !d.is_null() => d,
            (_, Some(m)) if !m.is_null() => m,
            _ => return Some(Vec::new()),
        },
        _ => return Some(Vec::new()),
    };
    let entries = list.as_array()?;
    // Models with the same set of names, in the order they first appear.
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    for entry in entries {
        let e = match entry {
            Value::Null => return None,
            Value::Object(e) => e,
            // A text or a number has no `id`: nothing to list.
            _ => continue,
        };
        let name = |key: &str| match e.get(key) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.as_str())),
            Some(_) => None,
        };
        let raw = match name("id")? {
            Some(id) => id,
            None => name("name")?.unwrap_or(""),
        };
        let id = raw.strip_prefix("models/").unwrap_or(raw);
        if id.is_empty() || truthy(e.get("deprecation")) {
            continue;
        }
        if let Some(caps) = e.get("capabilities").filter(|c| truthy(Some(c))) {
            let flag = |k: &str| truthy(caps.get(k));
            if !(flag("completion_chat") && flag("function_calling")) {
                continue;
            }
        }
        let mut names = vec![id.to_owned()];
        match e.get("aliases") {
            None | Some(Value::Null) => {}
            Some(Value::Array(a)) => names.extend(a.iter().map(|v| v.as_str().map(str::to_owned)).collect::<Option<Vec<_>>>()?),
            Some(_) => return None,
        }
        names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
        let key = names.join("|");
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, ids)) => ids.push(id.to_owned()),
            None => groups.push((key, vec![id.to_owned()])),
        }
    }
    let mut ids: Vec<String> = Vec::new();
    for (_, names) in groups {
        let pick = names.iter().find(|n| n.ends_with("-latest")).unwrap_or(&names[0]).clone();
        if !ids.contains(&pick) {
            ids.push(pick);
        }
    }
    ids.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    Some(ids)
}

/// `listModels`: asks the provider (at its own address, with the key it is given) which models it has.
pub fn list_models(client: &dyn HttpClient, p: &ActiveProvider, cancelled: &dyn Fn() -> bool) -> Result<Vec<String>, ProviderFailure> {
    let res = request(client, p, "/models", "GET", None, cancelled, MODELS_TIMEOUT)?;
    let body: Value = serde_json::from_slice(&res.body).map_err(|_| ProviderFailure::Unreadable)?;
    chat_models(&body).ok_or(ProviderFailure::Unreadable)
}

/// The kind of a failed call, as the screens word it in the person's language (`ProviderFailureKind`).
fn kind_of(status: u16) -> &'static str {
    match status {
        0 => "network",
        401 | 403 => "auth",
        404 => "model_not_found",
        429 => "rate_limit",
        400 | 422 => "bad_request",
        s if s >= 500 => "server",
        _ => "unknown",
    }
}

/// `providerFailure`: what went wrong, as a kind with the status and the provider's own short message.
pub fn provider_failure(err: &ProviderFailure) -> Value {
    match err {
        ProviderFailure::Status(e) => serde_json::json!({ "kind": kind_of(e.status), "status": e.status, "message": e.message }),
        _ => serde_json::json!({ "kind": "unknown", "status": 0, "message": "" }),
    }
}

/// `explainProviderError`: plain-language errors for the person.
pub fn explain_provider_error(err: &ProviderFailure, name: &str) -> String {
    match err {
        ProviderFailure::Status(e) => {
            let detail = if e.message.is_empty() { String::new() } else { format!(" ({})", e.message) };
            match e.status {
                0 => {
                    let running =
                        if name == "Ollama" || name == "LM Studio" { format!(", and that {name} is running") } else { String::new() };
                    format!("Can’t reach {name}{detail}. Check the address and your connection{running}.")
                }
                401 => format!("The {name} API key was not accepted. Check it in Settings → Assistant."),
                403 => format!("{name} refused this request{detail}. The key may not have access to this model."),
                404 => format!("{name} doesn’t know this model or address{detail}. Check them in Settings → Assistant."),
                429 => format!("{name} is rate-limiting this key right now. Try again in a minute."),
                400 | 422 => format!("{name} rejected the request{detail}. This model may not support tools; try another model."),
                s => format!("{name} returned an error ({s}){detail}. Try again."),
            }
        }
        ProviderFailure::ToolArguments => format!("{name} sent a reply Kasboek couldn’t read. Try again, or try another model."),
        ProviderFailure::Unreadable | ProviderFailure::Cancelled => format!("Something went wrong talking to {name}."),
    }
}
