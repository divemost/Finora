//! The assistant's tool loop (src/core/assistant-loop.ts), independent of the network and of the database so it can be tested:
//! the model is called, the tools it asks for are run (the ones that change data wait for the person to approve), and the results
//! go back to it, until it has answered. The conversation is kept in Anthropic's message shape (`{role, content}` as JSON); the
//! blocks of an assistant turn are kept exactly as the model returned them.
use serde_json::{json, Value};

/// What the loop tells while it works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoopEvent {
    Text(String),
    Thinking(String),
    ToolStart(String),
    Tool { name: String, ok: bool },
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnEnd {
    Done,
    Refusal,
    MaxTokens,
    Aborted,
    TooManySteps,
}

/// The model. `E` is the error of a call.
pub trait Model<E> {
    /// One model call. Streams text through `on_text` and the model's thinking (when shown) through `on_thinking`; gives the
    /// finished message `{content, stop_reason}`.
    fn call(&mut self, messages: &[Value], on_text: &mut dyn FnMut(&str), on_thinking: &mut dyn FnMut(&str)) -> Result<Value, E>;
    /// True for errors worth re-issuing the same turn for (an unparseable streamed tool input).
    fn retryable(&self, err: &E) -> bool;
}

/// What the loop needs from its surroundings besides the model.
pub trait Deps {
    /// Runs a tool: whether it worked, and what the model is told.
    fn run_tool(&mut self, name: &str, input: &Value) -> (bool, String);
    fn mutates(&self, name: &str) -> bool;
    /// Checks the input first, so the person is never asked to approve a call that would fail anyway.
    fn precheck(&self, name: &str, input: &Value) -> Option<String>;
    /// Whether the person (or their permissions) allows this change.
    fn confirm(&mut self, name: &str, input: &Value) -> bool;
    fn on_event(&mut self, event: LoopEvent);
    /// The turn was stopped (the person, the lock, a reset).
    fn aborted(&self) -> bool;
}

const MAX_STEPS: usize = 16;
/// How often a reply that hit the length limit is picked up again before giving up.
const MAX_CONTINUES: usize = 2;
/// How often a reply that stopped without finishing or asking for a tool is picked up again.
const MAX_RESUMES: usize = 2;
const RESUME: &str = "Your previous reply stopped before you did what you said you would do. Carry on: call the tools you need now.";
const CONTINUE: &str = "Your previous reply was cut off because it got too long (any unfinished tool call was dropped). Continue from there in smaller steps: keep your reasoning brief, use rules for shops that repeat, and send at most 200 ids per tool call.";
/// What a tool call the person declined is told as.
const DECLINED: &str = "The person declined this change. Do not retry it unless they ask.";

/// Adds a note for the model to the end of the conversation, keeping user and assistant turns alternating.
fn nudge(messages: &mut Vec<Value>, text: &str) {
    let Some(last) = messages.last_mut().filter(|m| m["role"] == "user") else {
        messages.push(json!({ "role": "user", "content": text }));
        return;
    };
    let mut content = match last["content"].take() {
        Value::String(s) => vec![json!({ "type": "text", "text": s })],
        Value::Array(items) => items,
        _ => Vec::new(),
    };
    content.push(json!({ "type": "text", "text": text }));
    last["content"] = Value::Array(content);
}

fn blocks(message: &Value) -> &[Value] {
    message["content"].as_array().map_or(&[], Vec::as_slice)
}

fn has_text(content: &[&Value]) -> bool {
    content.iter().any(|b| b["type"] == "text" && b["text"].as_str().is_some_and(|t| !kb_core::jsstr::js_trim(t).is_empty()))
}

/// `runTurn`: runs the conversation on until the model has answered, or the turn ends another way.
pub fn run_turn<E>(messages: &mut Vec<Value>, model: &mut dyn Model<E>, deps: &mut dyn Deps) -> Result<TurnEnd, E> {
    let (mut retries, mut continues, mut resumes) = (0, 0, 0);
    for step in 0..MAX_STEPS {
        if deps.aborted() {
            return Ok(TurnEnd::Aborted);
        }
        let first_thought = std::cell::Cell::new(true);
        let called = {
            let told = std::cell::RefCell::new(&mut *deps);
            let mut on_text = |t: &str| told.borrow_mut().on_event(LoopEvent::Text(t.to_owned()));
            let mut on_thinking = |t: &str| {
                // Each step's reasoning starts on its own paragraph.
                let text = if first_thought.get() && step > 0 { format!("\n\n{t}") } else { t.to_owned() };
                told.borrow_mut().on_event(LoopEvent::Thinking(text));
                first_thought.set(false);
            };
            model.call(messages, &mut on_text, &mut on_thinking)
        };
        let message = match called {
            Ok(m) => {
                retries = 0;
                m
            }
            Err(err) => {
                if deps.aborted() {
                    return Ok(TurnEnd::Aborted);
                }
                if model.retryable(&err) && retries < 2 {
                    retries += 1;
                    continue;
                }
                return Err(err);
            }
        };
        // Keep the whole assistant turn, thinking blocks included, exactly as returned.
        messages.push(json!({ "role": "assistant", "content": message["content"].clone() }));
        let stop = message["stop_reason"].as_str().unwrap_or("");
        if stop == "refusal" {
            return Ok(TurnEnd::Refusal);
        }
        let uses: Vec<Value> = blocks(&message).iter().filter(|b| b["type"] == "tool_use").cloned().collect();
        if stop == "max_tokens" {
            // A tool call cut off at max_tokens may parse as a partial object: never run it. Keep the text (and thinking) written
            // so far, and ask the model to carry on in smaller pieces.
            messages.pop();
            let kept: Vec<&Value> = blocks(&message).iter().filter(|b| b["type"] != "tool_use" && b["type"] != "server_tool_use").collect();
            let any_text = has_text(&kept);
            if any_text {
                messages.push(json!({ "role": "assistant", "content": kept }));
            }
            continues += 1;
            if continues > MAX_CONTINUES {
                return Ok(TurnEnd::MaxTokens);
            }
            nudge(messages, CONTINUE);
            if any_text {
                deps.on_event(LoopEvent::Text("\n\n".to_owned()));
            }
            continue;
        }
        if uses.is_empty() {
            // end_turn is the only real end. A reply that stopped for another reason (the server paused it, or it announced a
            // tool call that never came) is not finished: it is picked up again, never left as a silent dead end.
            let resume = resumes;
            resumes += 1;
            if stop == "end_turn" || resume >= MAX_RESUMES {
                return Ok(TurnEnd::Done);
            }
            if stop != "pause_turn" {
                nudge(messages, RESUME);
            }
            continue;
        }

        let mut results: Vec<Value> = Vec::new();
        for tool in &uses {
            if deps.aborted() {
                return Ok(TurnEnd::Aborted);
            }
            let name = tool["name"].as_str().unwrap_or("");
            let id = tool["id"].as_str().unwrap_or("");
            let input = tool.get("input").cloned().unwrap_or(Value::Null);
            let failed = |content: &str| json!({ "type": "tool_result", "tool_use_id": id, "is_error": true, "content": content });
            if let Some(invalid) = deps.precheck(name, &input) {
                results.push(failed(&invalid));
                deps.on_event(LoopEvent::Tool { name: name.to_owned(), ok: false });
                continue;
            }
            if deps.mutates(name) && !deps.confirm(name, &input) {
                results.push(failed(DECLINED));
                deps.on_event(LoopEvent::Tool { name: name.to_owned(), ok: false });
                continue;
            }
            deps.on_event(LoopEvent::ToolStart(name.to_owned()));
            let (ok, content) = deps.run_tool(name, &input);
            deps.on_event(LoopEvent::Tool { name: name.to_owned(), ok });
            results.push(if ok {
                json!({ "type": "tool_result", "tool_use_id": id, "content": content })
            } else {
                json!({ "type": "tool_result", "tool_use_id": id, "content": content, "is_error": true })
            });
        }
        // All results of one assistant turn go back in a single user message.
        messages.push(json!({ "role": "user", "content": results }));
    }
    Ok(TurnEnd::TooManySteps)
}
