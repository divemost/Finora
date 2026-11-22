//! Talking to the Anthropic API, as far as batch A1 needs it: checking a key (`checkKey` of src/main/assistant/claude.ts, which
//! the TypeScript does with the Anthropic SDK: one `GET /v1/models?limit=1`, 20 seconds, one retry) and the plain-language
//! errors (`explainError`, `claudeFailure`). The messages call (`client`, `modelParams`) is in `claude_chat`.
//!
//! The request, the retry rules and the error messages follow the SDK in `node_modules/@anthropic-ai/sdk` (version 1.8.0, the one
//! the app is built with). The key goes in the one header the SDK puts it in, and only to the address of Anthropic.
use super::check_base_url;
use crate::http::{Failure, HttpClient, Request, Response};
use crate::secret::Secret;
use serde_json::Value;
use std::time::Duration;

/// Where Claude lives unless a dev build points the app elsewhere.
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
/// The API version the SDK sends.
pub(super) const API_VERSION: &str = "2026-10-21";
/// `timeout` of the key check.
const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
/// The retries of the key check (`maxRetries`).
const CHECK_RETRIES: usize = 1;
/// The longest reply body read from the check.
const MAX_BODY: usize = 1024 * 1024;

/// `baseURL` of claude.ts: dev and test only, a local mock of the API (`KASBOEK_ANTHROPIC_BASE_URL`); ignored in release
/// builds, and ignored when it is not an address a key may be sent to (https, or http on this computer or network).
pub fn base_url() -> String {
    if cfg!(debug_assertions) {
        if let Ok(url) = std::env::var("KASBOEK_ANTHROPIC_BASE_URL") {
            if !url.is_empty() && check_base_url(&url).is_none() {
                return url;
            }
        }
    }
    DEFAULT_BASE_URL.to_owned()
}

/// What went wrong with a call to Anthropic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaudeError {
    /// An answer with an error status; `message` is the SDK's text for it (`400 {...}`), without the key.
    Status {
        status: u16,
        message: String,
    },
    /// No answer: no connection, or too slow (`APIConnectionError`).
    Connection,
    /// The stream ended with an error event of the API (an `APIError` without a status).
    Stream,
    /// Anything else that went wrong with a call (a stream that ended without a message, JSON that did not parse): not an API
    /// answer, so the chat loop may ask again.
    Other,
    Cancelled,
}

/// The SDK's message for a failed answer (`APIError.makeMessage`): the status and what the body says, in the body's own JSON.
pub(super) fn api_message(status: u16, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let parsed = serde_json::from_str::<Value>(&text).ok().filter(|v| match v {
        Value::Null | Value::Bool(false) => false,
        Value::Number(n) => n.as_f64().is_some_and(|x| x != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    });
    let msg = match &parsed {
        Some(error) => match error.get("message").filter(|m| !matches!(m, Value::Null | Value::Bool(false)) && m.as_str() != Some("")) {
            Some(Value::String(s)) => s.clone(),
            Some(other) => other.to_string(),
            None => error.to_string(),
        },
        None => text.into_owned(),
    };
    if msg.is_empty() {
        format!("{status} status code (no body)")
    } else {
        format!("{status} {msg}")
    }
}

/// `shouldRetry` of the SDK: the server's own word first, then request timeouts, lock timeouts, rate limits and server errors.
pub(super) fn should_retry(res: &Response) -> bool {
    match res.header("x-should-retry") {
        Some("true") => return true,
        Some("false") => return false,
        _ => {}
    }
    matches!(res.status, 408 | 409 | 429) || res.status >= 500
}

/// The SDK's pause before a retry: the server's `retry-after-ms` or `retry-after` (seconds) when they are a usable positive
/// time, else half a second less up to a quarter.
pub(super) fn retry_pause_ms(res: Option<&Response>) -> u64 {
    let parse_float = |s: &str| -> f64 {
        // `parseFloat`: the longest number at the start.
        let t = s.trim_start();
        (1..=t.len())
            .rev()
            .filter(|&n| t.is_char_boundary(n))
            .find_map(|n| t[..n].parse::<f64>().ok().filter(|v| v.is_finite()))
            .unwrap_or(f64::NAN)
    };
    let mut wait: Option<f64> = None;
    if let Some(ms) = res.and_then(|r| r.header("retry-after-ms")).filter(|h| !h.is_empty()).map(parse_float).filter(|v| !v.is_nan()) {
        wait = Some(ms);
    }
    if let (true, Some(h)) = (wait.is_none_or(|w| w == 0.0), res.and_then(|r| r.header("retry-after")).filter(|h| !h.is_empty())) {
        let secs = parse_float(h);
        if !secs.is_nan() {
            wait = Some(secs * 1000.0);
        }
    }
    match wait {
        Some(w) if w > 0.0 && w <= 2_147_483_647.0 => w.round() as u64,
        _ => {
            let jitter = 1.0
                - f64::from(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.subsec_nanos()) % 1000)
                    / 1000.0
                    * 0.25;
            (500.0 * jitter).round() as u64
        }
    }
}

/// `checkKey`: asks Anthropic for one model with the key. `Ok` when the key is accepted.
pub fn check_key(client: &dyn HttpClient, key: &Secret, cancelled: &dyn Fn() -> bool) -> Result<(), ClaudeError> {
    let base = base_url();
    let address = format!("{}/v1/models?limit=1", base.trim_end_matches('/'));
    for attempt in 0..=CHECK_RETRIES {
        let request = Request {
            method: "GET",
            url: address.clone(),
            headers: vec![
                ("accept".to_owned(), "application/json".to_owned()),
                ("anthropic-version".to_owned(), API_VERSION.to_owned()),
                ("authorization".to_owned(), format!("Bearer {}", key.expose())),
            ],
            body: None,
            max_body: MAX_BODY,
            timeout: CHECK_TIMEOUT,
        };
        let last = attempt == CHECK_RETRIES;
        let res = match client.send(request) {
            Ok(res) => res,
            Err(Failure::Cancelled) => return Err(ClaudeError::Cancelled),
            Err(_) if last => return Err(ClaudeError::Connection),
            Err(_) => {
                if !client.pause(retry_pause_ms(None), cancelled) {
                    return Err(ClaudeError::Cancelled);
                }
                continue;
            }
        };
        if res.ok() {
            return Ok(());
        }
        if !last && should_retry(&res) {
            if !client.pause(retry_pause_ms(Some(&res)), cancelled) {
                return Err(ClaudeError::Cancelled);
            }
            continue;
        }
        return Err(ClaudeError::Status { status: res.status, message: key.scrub(&api_message(res.status, &res.body)) });
    }
    unreachable!("the loop ends by returning")
}

/// `explainError`: plain-language errors for the person.
pub fn explain_error(err: &ClaudeError) -> String {
    match err {
        ClaudeError::Status { status: 401, .. } => "The Anthropic API key was not accepted. Check it in Settings → Assistant.".to_owned(),
        ClaudeError::Status { status: 403, .. } => {
            "This API key may not use that model. Pick another model in Settings → Assistant.".to_owned()
        }
        ClaudeError::Status { status: 429, .. } => "Anthropic is rate-limiting this key right now. Try again in a minute.".to_owned(),
        ClaudeError::Connection => "Can’t reach Anthropic. Check your internet connection.".to_owned(),
        ClaudeError::Status { status: 400, message } => format!("The request was rejected: {message}"),
        ClaudeError::Status { status, .. } => format!("Anthropic returned an error ({status}). Try again."),
        ClaudeError::Stream => "Anthropic returned an error (?). Try again.".to_owned(),
        ClaudeError::Other | ClaudeError::Cancelled => "Something went wrong talking to Claude.".to_owned(),
    }
}

/// `claudeFailure`: what went wrong, as a kind with the status and the short message.
pub fn claude_failure(err: &ClaudeError) -> Value {
    match err {
        ClaudeError::Connection => serde_json::json!({ "kind": "network", "status": 0, "message": "" }),
        ClaudeError::Status { status, message } => {
            let kind = match status {
                401 | 403 => "auth",
                404 => "model_not_found",
                429 => "rate_limit",
                400 | 422 => "bad_request",
                s if *s >= 500 => "server",
                _ => "unknown",
            };
            let message = if kind == "bad_request" { kb_core::jsstr::slice_units(message, 300) } else { "" };
            serde_json::json!({ "kind": kind, "status": status, "message": message })
        }
        ClaudeError::Stream | ClaudeError::Other | ClaudeError::Cancelled => {
            serde_json::json!({ "kind": "unknown", "status": 0, "message": "" })
        }
    }
}
