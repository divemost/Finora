//! The chat call of the OpenAI-compatible providers (`chat`, `toOpenAi`, `withFallbacks`, `reasoningParams` of
//! src/main/assistant/openai.ts and src/shared/reasoning.ts). The conversation is kept in Anthropic's message shape; this file
//! translates it to the Chat Completions shape per call and reads the streamed answer back into one message
//! (`{content, stop_reason}`, the blocks of Anthropic's shape).
//!
//! The request body is byte-equal to the TypeScript one: `model`, `messages`, `tools`, `stream`, `max_tokens`, then the
//! reasoning fields. A model that refuses the reasoning fields or the output limit gets the request again without them (and is
//! remembered for the reasoning fields).
use super::openai::{remember_reasoning_ignored, request_with, ProviderError, ProviderFailure, CHAT_TIMEOUT};
use super::ActiveProvider;
use crate::http::{Failure, HttpClient, Response};
use crate::sse::{parse_line, Line};
use crate::tools::ToolDef;
use kb_core::jsstr::js_trim;
use kb_core::numbers::normalize;
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};

/// The most of a failed answer's text kept for its message.
const ERROR_BODY_CAP: usize = 64 * 1024;
/// The output limit a refused request is tried again with.
const LOWER_MAX_TOKENS: u64 = 8192;

/// `reasoningParams`: the request fields for a reasoning level, per provider. "default" sends nothing. Models that do not take
/// them are handled by the chat call, which asks again without these fields.
pub fn reasoning_params(provider: &str, level: &str) -> Map<String, Value> {
    let mut out = Map::new();
    if level == "default" {
        return out;
    }
    let off = level == "off";
    match provider {
        // DeepSeek: a separate switch to turn thinking off; two levels when on.
        "deepseek" => {
            if off {
                out.insert("thinking".into(), json!({ "type": "disabled" }));
            } else {
                out.insert("thinking".into(), json!({ "type": "enabled" }));
                out.insert("reasoning_effort".into(), json!(if level == "low" { "low" } else { "high" }));
            }
        }
        // OpenRouter: its own reasoning object, passed on to the model's provider.
        "openrouter" => {
            out.insert("reasoning".into(), json!({ "effort": if off { "none" } else { level } }));
        }
        // Mistral, Groq, Gemini, Ollama, LM Studio and other OpenAI-compatible servers.
        _ => {
            out.insert("reasoning_effort".into(), json!(if off { "none" } else { level }));
        }
    }
    out
}

/// `textOf`: the text blocks of a message joined.
fn text_of(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|b| {
                if b.get("type").and_then(Value::as_str) == Some("text") {
                    b.get("text").and_then(Value::as_str).unwrap_or("")
                } else {
                    ""
                }
            })
            .collect(),
        _ => String::new(),
    }
}

/// JavaScript truthiness of a message's `content` (`if (!m.content) continue`).
fn has_content(content: Option<&Value>) -> bool {
    match content {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(_) => true,
    }
}

fn last_role(out: &[Value]) -> Option<&str> {
    out.last().and_then(|m| m.get("role")).and_then(Value::as_str)
}

/// `toOpenAi`: Anthropic-shaped history to OpenAI messages. `tool_names` puts the tool's name on its result (Mistral wants it).
pub fn to_open_ai(system: &str, messages: &[Value], tool_names: bool) -> Vec<Value> {
    let mut out = vec![json!({ "role": "system", "content": system })];
    let mut names: Vec<(String, String)> = Vec::new();
    for m in messages {
        if !has_content(m.get("content")) {
            continue;
        }
        let role = m.get("role").and_then(Value::as_str).unwrap_or("");
        let content = &m["content"];
        if let Value::String(text) = content {
            // Some providers (Mistral) refuse a user message straight after tool results.
            if role == "user" && last_role(&out) == Some("tool") {
                out.push(json!({ "role": "assistant", "content": "…" }));
            }
            out.push(json!({ "role": role, "content": text }));
            continue;
        }
        let blocks: &[Value] = content.as_array().map_or(&[], Vec::as_slice);
        if role == "assistant" {
            let mut calls = Vec::new();
            for b in blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_use")) {
                let input = b.get("input").filter(|i| !i.is_null()).cloned().unwrap_or_else(|| json!({}));
                let id = b.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
                let name = b.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
                calls.push(json!({ "id": id, "type": "function", "function": { "name": name, "arguments": input.to_string() } }));
                names.push((id, name));
            }
            // Empty text rather than null next to tool calls: some providers (Mistral) refuse null.
            let text = text_of(content);
            let text = if !text.is_empty() {
                json!(text)
            } else if calls.is_empty() {
                Value::Null
            } else {
                json!("")
            };
            let mut msg = Map::new();
            msg.insert("role".into(), json!("assistant"));
            msg.insert("content".into(), text);
            if !calls.is_empty() {
                msg.insert("tool_calls".into(), Value::Array(calls));
            }
            out.push(Value::Object(msg));
            continue;
        }
        let mut text: Vec<&str> = Vec::new();
        for b in blocks {
            match b.get("type").and_then(Value::as_str) {
                Some("tool_result") => {
                    let body = match b.get("content") {
                        Some(Value::String(s)) => s.clone(),
                        Some(Value::Array(parts)) => parts
                            .iter()
                            .map(|c| {
                                if c.get("type").and_then(Value::as_str) == Some("text") {
                                    c.get("text").and_then(Value::as_str).unwrap_or("")
                                } else {
                                    ""
                                }
                            })
                            .collect(),
                        _ => String::new(),
                    };
                    let id = b.get("tool_use_id").and_then(Value::as_str).unwrap_or("");
                    let is_error = b.get("is_error").is_some_and(|e| matches!(e, Value::Bool(true)));
                    let mut msg = Map::new();
                    msg.insert("role".into(), json!("tool"));
                    msg.insert("tool_call_id".into(), json!(id));
                    msg.insert("content".into(), json!(if is_error { format!("Error: {body}") } else { body }));
                    if let (true, Some((_, name))) = (tool_names, names.iter().rev().find(|(i, _)| i == id).filter(|(_, n)| !n.is_empty()))
                    {
                        msg.insert("name".into(), json!(name));
                    }
                    out.push(Value::Object(msg));
                }
                Some("text") => text.push(b.get("text").and_then(Value::as_str).unwrap_or("")),
                _ => {}
            }
        }
        if !text.is_empty() {
            // Some providers (Mistral) refuse a user message straight after tool results.
            if last_role(&out) == Some("tool") {
                out.push(json!({ "role": "assistant", "content": "…" }));
            }
            out.push(json!({ "role": "user", "content": text.join("\n") }));
        }
    }
    out
}

/// `contentText`: the answer text of a message or chunk. Usually a string, but some providers (Mistral's reasoning models, among
/// others) send a list of parts: text parts, and "thinking" parts that are the model's working, not the answer. Only the text is
/// kept.
pub fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part {
                Value::String(s) => s.as_str(),
                Value::Object(p) => {
                    let kind = p.get("type");
                    let is_text = kind.is_none() || matches!(kind.and_then(Value::as_str), Some("text" | "output_text"));
                    match (is_text, p.get("text")) {
                        (true, Some(Value::String(t))) => t.as_str(),
                        _ => "",
                    }
                }
                _ => "",
            })
            .collect(),
        _ => String::new(),
    }
}

/// `contentThinking`: the thinking parts of a message or chunk (Mistral: `{ type: 'thinking', thinking: [{ type: 'text', text }] }`).
pub fn content_thinking(content: &Value) -> String {
    let Value::Array(parts) = content else { return String::new() };
    parts
        .iter()
        .map(|part| {
            if part.get("type").and_then(Value::as_str) != Some("thinking") {
                return String::new();
            }
            match part.get("thinking") {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|t| match t {
                        Value::String(s) => s.as_str(),
                        other => other.get("text").and_then(Value::as_str).unwrap_or(""),
                    })
                    .collect(),
                _ => String::new(),
            }
        })
        .collect()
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

/// One streamed tool call.
#[derive(Default, Clone)]
struct Call {
    id: String,
    name: String,
    args: String,
}

/// What a streamed answer has said so far.
#[derive(Default)]
pub(super) struct Streamed {
    pub(super) text: String,
    pub(super) finish: Option<String>,
    calls: Vec<Option<Call>>,
    pub(super) done: bool,
    pub(super) failure: Option<ProviderFailure>,
}

impl Streamed {
    pub(super) fn chunk(&mut self, p: &ActiveProvider, chunk: &Value, on_text: &mut dyn FnMut(&str), on_thinking: &mut dyn FnMut(&str)) {
        if let Some(error) = chunk.get("error").filter(|e| truthy(Some(e))) {
            let message = error.get("message").and_then(Value::as_str).unwrap_or("stream error");
            let message = p.key.as_ref().map_or_else(|| message.to_owned(), |k| k.scrub(message));
            self.failure = Some(ProviderFailure::Status(ProviderError { status: 500, message }));
            return;
        }
        let Some(choice) = chunk.get("choices").and_then(|c| c.get(0)).filter(|c| truthy(Some(c))) else { return };
        let delta = choice.get("delta").unwrap_or(&Value::Null);
        // Reasoning, where the provider shares it: thinking parts (Mistral) or a separate field (reasoning_content: DeepSeek;
        // reasoning: OpenRouter, Groq and others).
        let field = |name: &str| delta.get(name).and_then(Value::as_str).unwrap_or("").to_owned();
        let content = delta.get("content").unwrap_or(&Value::Null);
        let thought = format!("{}{}{}", content_thinking(content), field("reasoning_content"), field("reasoning"));
        if !thought.is_empty() {
            on_thinking(&thought);
        }
        let piece = content_text(content);
        if !piece.is_empty() {
            self.text.push_str(&piece);
            on_text(&piece);
        }
        for tc in delta.get("tool_calls").and_then(Value::as_array).into_iter().flatten() {
            let at = tc.get("index").and_then(Value::as_u64).map_or(self.calls.len(), |i| i as usize);
            if self.calls.len() <= at {
                self.calls.resize(at + 1, None);
            }
            let call = self.calls[at].get_or_insert_with(Call::default);
            if let Some(id) = tc.get("id").and_then(Value::as_str).filter(|i| !i.is_empty()) {
                call.id = id.to_owned();
            }
            let function = tc.get("function");
            if let Some(name) = function.and_then(|f| f.get("name")).and_then(Value::as_str) {
                call.name.push_str(name);
            }
            if let Some(args) = function.and_then(|f| f.get("arguments")).and_then(Value::as_str) {
                call.args.push_str(args);
            }
        }
        if let Some(finish) = choice.get("finish_reason").and_then(Value::as_str).filter(|f| !f.is_empty()) {
            self.finish = Some(finish.to_owned());
        }
    }
}

/// A call id when the provider sent none: 9 letters and digits, a form every provider accepts (`callId`).
fn call_id(index: usize, now_ms: i64) -> String {
    fn base36(mut n: u64) -> String {
        if n == 0 {
            return "0".to_owned();
        }
        let mut digits = Vec::new();
        while n > 0 {
            digits.push(char::from_digit((n % 36) as u32, 36).unwrap_or('0'));
            n /= 36;
        }
        digits.iter().rev().collect()
    }
    let stamp = base36(now_ms.max(0) as u64);
    let tail: String = stamp.chars().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect();
    let seq = format!("{:0>2}", base36(index as u64));
    format!("k{tail}{seq}").chars().take(9).collect()
}

/// One post of the chat body, with the retries of `request`; the stream is read as it comes.
pub(super) fn post(
    client: &dyn HttpClient,
    p: &ActiveProvider,
    body: &Value,
    cancelled: &dyn Fn() -> bool,
    on_text: &mut dyn FnMut(&str),
    on_thinking: &mut dyn FnMut(&str),
) -> Result<Streamed, ProviderFailure> {
    let bytes = serde_json::to_vec(body).map_err(|_| ProviderFailure::Unreadable)?;
    let state = RefCell::new(Streamed::default());
    let stop = Cell::new(false);
    let started = Cell::new(false);
    let stop_now = || stop.get() || cancelled();
    let result = request_with(
        client,
        p,
        "/chat/completions",
        "POST",
        Some(bytes),
        cancelled,
        CHAT_TIMEOUT,
        &mut |req| {
            // A new try: nothing of an earlier, failed one stays.
            *state.borrow_mut() = Streamed::default();
            let mut raw = String::new();
            let status = client.stream(req, &stop_now, &mut |line| {
                if raw.len() < ERROR_BODY_CAP {
                    if !raw.is_empty() {
                        raw.push('\n');
                    }
                    raw.push_str(line);
                }
                let mut s = state.borrow_mut();
                if s.done || s.failure.is_some() {
                    return;
                }
                match parse_line(line) {
                    Line::Skip => {}
                    Line::Done => {
                        started.set(true);
                        s.done = true;
                    }
                    Line::Data(chunk) => {
                        started.set(true);
                        s.chunk(p, &chunk, on_text, on_thinking);
                        if s.failure.is_some() {
                            stop.set(true);
                        }
                    }
                }
            });
            Ok::<Response, Failure>(Response { status: status?, headers: Vec::new(), body: raw.into_bytes() })
        },
        &|| started.get(),
    );
    let mut state = state.into_inner();
    if let Some(failure) = state.failure.take() {
        return Err(failure);
    }
    result.map(|_| state)
}

/// `withFallbacks`: posts with two more tries for a refused request: a too-high output limit is lowered to a common one, and
/// reasoning fields a model does not take are left out (and remembered for that model). `post` makes one request of the body
/// it is given (the chat call reads a stream there, the one-shot JSON call a whole answer).
pub(super) fn fallbacks<T>(
    p: &ActiveProvider,
    model: &str,
    base: &Map<String, Value>,
    reasoning: &Map<String, Value>,
    cancelled: &dyn Fn() -> bool,
    mut post: impl FnMut(&Value) -> Result<T, ProviderFailure>,
) -> Result<T, ProviderFailure> {
    let skip = super::openai::reasoning_ignored(p, model);
    let mut extra = if !reasoning.is_empty() && !skip { reasoning.clone() } else { Map::new() };
    let mut max_tokens = base.get("max_tokens").and_then(Value::as_u64).unwrap_or(0);
    let mut dropped = false;
    for attempt in 0.. {
        let mut body = base.clone();
        for (k, v) in &extra {
            body.insert(k.clone(), v.clone());
        }
        body.insert("max_tokens".into(), json!(max_tokens));
        match post(&Value::Object(body)) {
            Ok(done) => {
                // Remembered only when leaving the fields out is what made the request work.
                if dropped {
                    remember_reasoning_ignored(p, model);
                }
                return Ok(done);
            }
            Err(ProviderFailure::Status(e)) if matches!(e.status, 400 | 422) && attempt < 2 && !cancelled() => {
                let text = e.message.to_lowercase();
                if text.contains("token") && max_tokens > LOWER_MAX_TOKENS {
                    max_tokens = LOWER_MAX_TOKENS;
                // Only when the refusal is about the reasoning fields (or unknown fields), not the schema.
                } else if !extra.is_empty() && !refers_to_schema(&text) && refers_to_reasoning(&text) {
                    dropped = true;
                    extra = Map::new();
                } else {
                    return Err(ProviderFailure::Status(e));
                }
            }
            Err(other) => return Err(other),
        }
    }
    unreachable!("the loop ends by returning")
}

fn refers_to_schema(text: &str) -> bool {
    text.contains("schema") || text.contains("response_format")
}

/// `/reason|think|effort|extra|unrecogni|unknown|not (permitted|supported|allowed)|unsupported|invalid/i`.
fn refers_to_reasoning(text: &str) -> bool {
    [
        "reason",
        "think",
        "effort",
        "extra",
        "unrecogni",
        "unknown",
        "not permitted",
        "not supported",
        "not allowed",
        "unsupported",
        "invalid",
    ]
    .iter()
    .any(|w| text.contains(w))
}

/// What one chat call is asked.
pub struct ChatRequest<'a> {
    pub system: &'a str,
    pub messages: &'a [Value],
    pub tools: &'a [&'a ToolDef],
    pub max_tokens: u64,
    pub reasoning: Map<String, Value>,
}

/// `chat`: one streamed call with tools; the answer in Anthropic's message shape for the loop. `on_text` and `on_thinking` get the
/// pieces as they arrive. `now_ms` names a call the provider gave no id.
pub fn chat(
    client: &dyn HttpClient,
    p: &ActiveProvider,
    req: &ChatRequest<'_>,
    now_ms: i64,
    cancelled: &dyn Fn() -> bool,
    on_text: &mut dyn FnMut(&str),
    on_thinking: &mut dyn FnMut(&str),
) -> Result<Value, ProviderFailure> {
    let tools: Vec<Value> = req
        .tools
        .iter()
        .map(|t| {
            // The schema without its `$schema` marker, which some providers reject.
            let schema = match &t.input_schema {
                Value::Object(o) => {
                    Value::Object(o.iter().filter(|(k, _)| k.as_str() != "$schema").map(|(k, v)| (k.clone(), v.clone())).collect())
                }
                _ => json!({ "type": "object", "properties": {} }),
            };
            json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": schema } })
        })
        .collect();
    let mut base = Map::new();
    base.insert("model".into(), json!(p.resolved.chat_model));
    base.insert("messages".into(), Value::Array(to_open_ai(req.system, req.messages, p.preset().id == "mistral")));
    base.insert("tools".into(), Value::Array(tools));
    base.insert("stream".into(), Value::Bool(true));
    base.insert("max_tokens".into(), json!(req.max_tokens));
    let model = p.resolved.chat_model.as_str();
    let streamed = fallbacks(p, model, &base, &req.reasoning, cancelled, |body| post(client, p, body, cancelled, on_text, on_thinking))?;

    let mut content: Vec<Value> = Vec::new();
    if !streamed.text.is_empty() {
        content.push(json!({ "type": "text", "text": streamed.text, "citations": null }));
    }
    let finish = streamed.finish.as_deref();
    for (i, call) in streamed.calls.iter().enumerate() {
        let Some(c) = call else { continue };
        let args = js_trim(&c.args);
        let input = if args.is_empty() { Ok(json!({})) } else { serde_json::from_str::<Value>(args) };
        let mut input = match input {
            Ok(v) => v,
            Err(_) if finish == Some("length") => break,
            Err(_) => return Err(ProviderFailure::ToolArguments),
        };
        normalize(&mut input);
        let id = if c.id.is_empty() { call_id(i, now_ms) } else { c.id.clone() };
        content.push(json!({ "type": "tool_use", "id": id, "name": c.name, "input": input }));
    }
    let stop = match finish {
        Some("length") => "max_tokens",
        Some("content_filter") => "refusal",
        _ if !streamed.calls.is_empty() => "tool_use",
        _ => "end_turn",
    };
    Ok(json!({ "content": content, "stop_reason": stop }))
}
