//! Claude's side of the chat call (`modelParams` of src/main/assistant/claude.ts and `anthropic.beta.messages.stream` of the SDK
//! in `node_modules/@anthropic-ai/sdk`, version 1.8.0, which the TypeScript app calls): the request body, the request with the
//! SDK's retries, and the stream of events read into the finished message.
//!
//! The body is what the SDK sends: the parameters in the order they were given (the `betas` go in a header instead), then
//! `stream: true`. Its JSON text is byte-equal to the TypeScript one (key order, string escapes, whole numbers printed as
//! integers). The message that comes out is `{content, stop_reason}` with the blocks exactly as the stream built them: the SDK
//! keeps what the server sent in each block, fills in the text, thinking and signature, and (after the first `input_json_delta`)
//! moves `input` to the end of a tool call block; the chat loop sends those blocks back in later requests.
use super::claude::{api_message, base_url, retry_pause_ms, should_retry, ClaudeError, API_VERSION};
use crate::http::{Failure, HttpClient, Request, Response};
use crate::secret::Secret;
use crate::sse::EventParser;
use crate::tools::ToolDef;
use kb_core::numbers::normalize;
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};
use std::time::Duration;

/// `max_tokens` of the chat call.
pub const MAX_TOKENS: u64 = 32_000;
/// How long one attempt may take (`timeout` of the client).
const TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// `maxRetries` of the client.
const RETRIES: usize = 2;
const MAX_BODY: usize = 32 * 1024 * 1024;
/// The error text kept of a failed answer (its body is a few lines).
const ERROR_BODY_CAP: usize = 64 * 1024;
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

/// `claudeEffort`: the chosen level, or the nearest one the model has (Opus 5.5 and Fable 5.2 always think, so "off" is `low`).
pub fn claude_effort(model: &str, effort: &str) -> String {
    let can_stop = model == "claude-sonnet-5-5" || model == "claude-haiku-5-5";
    let known = ["off", "low", "medium", "high", "xhigh", "max"].contains(&effort);
    if known && (can_stop || effort != "off") {
        effort.to_owned()
    } else {
        "low".to_owned()
    }
}

/// `modelParams`: the request fields per model and thinking level, and the beta features to ask for (a header, not a field).
/// Opus 5.5, Sonnet 5.5 and Fable 5.2 get server-side fallbacks; Haiku has none. Thinking is adaptive with a readable summary;
/// "off" stops it where the model allows (Sonnet 5.5: between tool calls only; Haiku 5.5: disabled), at a low effort.
pub fn model_params(model: &str, level: &str) -> (Vec<(&'static str, Value)>, Vec<&'static str>) {
    let effort = claude_effort(model, level);
    let off = effort == "off";
    let thinking = if off {
        if model == "claude-sonnet-5-5" {
            json!({ "type": "between_tools" })
        } else {
            json!({ "type": "disabled" })
        }
    } else {
        json!({ "type": "adaptive", "display": "summarized" })
    };
    let mut fields = vec![
        ("model", json!(model)),
        ("output_config", json!({ "effort": if off { "low" } else { effort.as_str() } })),
        ("thinking", thinking),
    ];
    let mut betas = Vec::new();
    if model != "claude-haiku-5-5" {
        betas.push(FALLBACK_BETA);
        fields.push(("fallbacks", json!("default")));
    }
    (fields, betas)
}

/// The tools as Claude gets them.
pub fn tool_list(tools: &[&ToolDef]) -> Value {
    Value::Array(
        tools
            .iter()
            .map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.input_schema, "eager_input_streaming": true }))
            .collect(),
    )
}

/// The body of the chat call: `{...modelParams, max_tokens, system, cache_control, tools, messages}` and `stream: true`.
pub fn request_body(fields: &[(&'static str, Value)], system: &str, tools: &Value, messages: &[Value]) -> Value {
    let mut body = Map::new();
    for (k, v) in fields {
        body.insert((*k).to_owned(), v.clone());
    }
    body.insert("max_tokens".into(), json!(MAX_TOKENS));
    body.insert("system".into(), json!(system));
    body.insert("cache_control".into(), json!({ "type": "ephemeral" }));
    body.insert("tools".into(), tools.clone());
    body.insert("messages".into(), Value::Array(messages.to_vec()));
    body.insert("stream".into(), Value::Bool(true));
    Value::Object(body)
}

/// A block whose `input` is streamed as partial JSON (`tracksToolInput`).
fn tracks_input(block: &Value) -> bool {
    matches!(block.get("type").and_then(Value::as_str), Some("tool_use" | "server_tool_use"))
}

/// The SDK's `BetaMessageStream`, as far as the chat needs it: events in, the finished message out.
#[derive(Default)]
struct Accumulator {
    message: Option<Map<String, Value>>,
    /// The partial JSON of the tool call blocks, by block index.
    buffers: Vec<Option<String>>,
    /// Blocks whose JSON did not parse: the SDK reads what it can of an input that was cut off, which only matters while the reply
    /// is not cut off at the length limit (such a call is dropped); any other reply with one is an error.
    unreadable: bool,
    finished: bool,
}

impl Accumulator {
    fn blocks(&mut self) -> Option<&mut Vec<Value>> {
        self.message.as_mut()?.get_mut("content")?.as_array_mut()
    }

    fn block(&mut self, index: usize) -> Option<&mut Map<String, Value>> {
        self.blocks()?.get_mut(index)?.as_object_mut()
    }

    /// The input of a tool call block once its JSON is whole: `{}` for no text, else the parsed value, moved behind the other keys
    /// (the SDK defines `input` again after the others).
    fn settle_input(&mut self, index: usize) -> Result<(), ClaudeError> {
        let Some(text) = self.buffers.get(index).cloned().flatten() else { return Ok(()) };
        let mut input = if text.is_empty() {
            json!({})
        } else {
            match serde_json::from_str::<Value>(&text) {
                Ok(v) => v,
                Err(_) => {
                    self.unreadable = true;
                    json!({})
                }
            }
        };
        normalize(&mut input);
        if let Some(block) = self.block(index) {
            block.shift_remove("input");
            block.insert("input".into(), input);
        }
        Ok(())
    }

    fn event(&mut self, ev: &Value, on_text: &mut dyn FnMut(&str), on_thinking: &mut dyn FnMut(&str)) -> Result<(), ClaudeError> {
        let kind = ev.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "message_start" {
            if self.message.is_some() {
                return Err(ClaudeError::Other);
            }
            let message = ev.get("message").and_then(Value::as_object).ok_or(ClaudeError::Other)?;
            self.message = Some(message.clone());
            return Ok(());
        }
        if self.message.is_none() {
            return Ok(());
        }
        let index = ev.get("index").and_then(Value::as_u64).map(|i| i as usize);
        match kind {
            "message_stop" => self.finished = true,
            "message_delta" => {
                let stop = ev.pointer("/delta/stop_reason").cloned().unwrap_or(Value::Null);
                if let Some(m) = self.message.as_mut() {
                    m.insert("stop_reason".into(), stop);
                }
            }
            "content_block_start" => {
                let block = ev.get("content_block").cloned().unwrap_or(Value::Null);
                if let Some(blocks) = self.blocks() {
                    blocks.push(block);
                }
            }
            "content_block_delta" => {
                let delta = ev.get("delta").unwrap_or(&Value::Null);
                let Some(index) = index else { return Ok(()) };
                let last_is = |this: &mut Self, wanted: &str| {
                    this.blocks().and_then(|b| b.last()).and_then(|b| b.get("type")).and_then(Value::as_str) == Some(wanted)
                };
                match delta.get("type").and_then(Value::as_str) {
                    Some("text_delta") => {
                        let piece = delta.get("text").and_then(Value::as_str).unwrap_or("");
                        if let Some(block) = self.block(index).filter(|b| b.get("type").and_then(Value::as_str) == Some("text")) {
                            let text = format!("{}{piece}", block.get("text").and_then(Value::as_str).unwrap_or(""));
                            block.insert("text".into(), Value::String(text));
                        }
                        if last_is(self, "text") {
                            on_text(piece);
                        }
                    }
                    Some("thinking_delta") => {
                        let piece = delta.get("thinking").and_then(Value::as_str).unwrap_or("");
                        if let Some(block) = self.block(index).filter(|b| b.get("type").and_then(Value::as_str) == Some("thinking")) {
                            let text = format!("{}{piece}", block.get("thinking").and_then(Value::as_str).unwrap_or(""));
                            block.insert("thinking".into(), Value::String(text));
                        }
                        if last_is(self, "thinking") {
                            on_thinking(piece);
                        }
                    }
                    Some("signature_delta") => {
                        let signature = delta.get("signature").cloned().unwrap_or(Value::Null);
                        if let Some(block) = self.block(index).filter(|b| b.get("type").and_then(Value::as_str) == Some("thinking")) {
                            block.insert("signature".into(), signature);
                        }
                    }
                    Some("input_json_delta") => {
                        let piece = delta.get("partial_json").and_then(Value::as_str).unwrap_or("");
                        let tracked = self.blocks().and_then(|b| b.get(index)).is_some_and(tracks_input);
                        if tracked {
                            if self.buffers.len() <= index {
                                self.buffers.resize(index + 1, None);
                            }
                            self.buffers[index].get_or_insert_with(String::new).push_str(piece);
                        }
                    }
                    Some("citations_delta") => {
                        let citation = delta.get("citation").cloned().unwrap_or(Value::Null);
                        if let Some(block) = self.block(index).filter(|b| b.get("type").and_then(Value::as_str) == Some("text")) {
                            let mut list = block.get("citations").and_then(Value::as_array).cloned().unwrap_or_default();
                            list.push(citation);
                            block.insert("citations".into(), Value::Array(list));
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let Some(index) = index {
                    self.settle_input(index)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The finished message, or why there is none (`stream ended without producing a Message`).
    fn finish(mut self) -> Result<Value, ClaudeError> {
        if !self.finished {
            return Err(ClaudeError::Other);
        }
        // A block whose end never came still has its input.
        for index in 0..self.buffers.len() {
            self.settle_input(index)?;
        }
        let message = self.message.ok_or(ClaudeError::Other)?;
        if self.unreadable && message.get("stop_reason").and_then(Value::as_str) != Some("max_tokens") {
            return Err(ClaudeError::Other);
        }
        Ok(json!({
            "content": message.get("content").cloned().unwrap_or_else(|| json!([])),
            "stop_reason": message.get("stop_reason").cloned().unwrap_or(Value::Null),
        }))
    }
}

/// One chat call: posts the body, retries as the SDK does (twice, on no connection, 408, 409, 429 and server errors, before any
/// of the answer arrived), and reads the stream. `on_text` and `on_thinking` get the pieces as they arrive. The key goes in one
/// header, to the address of Anthropic only.
pub fn stream_message(
    client: &dyn HttpClient,
    key: &Secret,
    betas: &[&str],
    body: &Value,
    cancelled: &dyn Fn() -> bool,
    on_text: &mut dyn FnMut(&str),
    on_thinking: &mut dyn FnMut(&str),
) -> Result<Value, ClaudeError> {
    let address = format!("{}/v1/messages", base_url().trim_end_matches('/'));
    let bytes = serde_json::to_vec(body).map_err(|_| ClaudeError::Other)?;
    for attempt in 0..=RETRIES {
        let last = attempt == RETRIES;
        let mut headers = vec![
            ("accept".to_owned(), "application/json".to_owned()),
            ("anthropic-version".to_owned(), API_VERSION.to_owned()),
            ("authorization".to_owned(), format!("Bearer {}", key.expose())),
            ("content-type".to_owned(), "application/json".to_owned()),
        ];
        if !betas.is_empty() {
            headers.push(("anthropic-beta".to_owned(), betas.join(",")));
        }
        let request =
            Request { method: "POST", url: address.clone(), headers, body: Some(bytes.clone()), max_body: MAX_BODY, timeout: TIMEOUT };

        let parser = RefCell::new(EventParser::new());
        let acc = RefCell::new(Accumulator::default());
        let raw = RefCell::new(String::new());
        let failure: RefCell<Option<ClaudeError>> = RefCell::new(None);
        let stop = Cell::new(false);
        let started = Cell::new(false);
        let stop_now = || stop.get() || cancelled();
        let sent = client.stream(request, &stop_now, &mut |line| {
            let mut raw = raw.borrow_mut();
            if raw.len() < ERROR_BODY_CAP {
                if !raw.is_empty() {
                    raw.push('\n');
                }
                raw.push_str(line);
            }
            if failure.borrow().is_some() {
                return;
            }
            let Some(event) = parser.borrow_mut().line(line) else { return };
            let outcome = match event.event.as_deref() {
                None | Some("ping") => Ok(()),
                Some("error") => Err(ClaudeError::Stream),
                Some(_) if event.data.is_empty() => Ok(()),
                Some(_) => match serde_json::from_str::<Value>(&event.data) {
                    Ok(value) => {
                        started.set(true);
                        acc.borrow_mut().event(&value, on_text, on_thinking)
                    }
                    Err(_) => Err(ClaudeError::Other),
                },
            };
            if let Err(e) = outcome {
                *failure.borrow_mut() = Some(e);
                stop.set(true);
            }
        });
        if let Some(e) = failure.into_inner() {
            return Err(e);
        }
        match sent {
            Ok(status) if (200..300).contains(&status) => return acc.into_inner().finish(),
            Ok(status) => {
                let res = Response { status, headers: Vec::new(), body: raw.into_inner().into_bytes() };
                if !last && should_retry(&res) {
                    if !client.pause(retry_pause_ms(Some(&res)), cancelled) {
                        return Err(ClaudeError::Cancelled);
                    }
                    continue;
                }
                return Err(ClaudeError::Status { status, message: key.scrub(&api_message(status, &res.body)) });
            }
            Err(Failure::Cancelled) => return Err(ClaudeError::Cancelled),
            // Once the answer has begun, the SDK does not ask again: the break is an error of its own.
            Err(_) if started.get() => return Err(ClaudeError::Other),
            Err(_) if last => return Err(ClaudeError::Connection),
            Err(_) => {
                if !client.pause(retry_pause_ms(None), cancelled) {
                    return Err(ClaudeError::Cancelled);
                }
            }
        }
    }
    Err(ClaudeError::Connection)
}
