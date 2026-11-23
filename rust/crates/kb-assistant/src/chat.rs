//! The in-app conversation (src/main/assistant/chat.ts), without the database and without the operating system: the messages the
//! model gets and the ones the panel shows, the turn that runs on a thread of its own, the confirmations the person gives, stopping
//! and starting over. It is held in memory only; the service clears it when the app locks.
//!
//! The service hands over what a turn needs from the database as a [`Plan`] (the provider with its key, the models, the system
//! prompt, the tools) and answers the questions the turn asks while it runs through a [`Host`]: may this change go ahead without
//! asking (the permissions), what to tell the person about it, run it as the assistant, and tell the panel.
//!
//! Privacy: the person's own text is masked before it leaves (account and card numbers, e-mail addresses, phone numbers), a
//! tool's result is masked at the boundary (`compact_result`) before the model sees it, and what the model asks for goes through the
//! operation table as the assistant, which offers it no operation of the settings, the keys, the providers or its own permissions.
use crate::http::HttpClient;
use crate::page_context::with_page_context;
use crate::precheck::precheck;
use crate::providers::claude::{explain_error, ClaudeError};
use crate::providers::claude_chat::{model_params, request_body, stream_message, tool_list, MAX_TOKENS};
use crate::providers::openai::{explain_provider_error, ProviderFailure};
use crate::providers::openai_chat::{chat as openai_chat, reasoning_params, ChatRequest};
use crate::providers::ActiveProvider;
use crate::r#loop::{run_turn, Deps, LoopEvent, Model, TurnEnd};
use crate::status::ChatView;
use crate::tools::{compact_result, op_for_tool, ToolDef};
use kb_rules::mask::mask_private;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// The longest message that goes to the model (what the person typed, after masking).
const MAX_MESSAGE: usize = 20_000;
/// How often the panel hears of text that is still coming in.
const PUBLISH_EVERY: Duration = Duration::from_millis(60);
/// How long a change waits for the person before it counts as declined.
pub const CONFIRM_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const PROMPT: &str = include_str!("system_prompt.txt");

/// `systemPrompt`.
pub fn system_prompt(name: &str) -> String {
    PROMPT.replace("${name}", name)
}

/// The system prompt of a call: the instructions, the day, and what the assistant remembers (when it does).
pub fn build_system(name: &str, today: &str, memory: &str) -> String {
    let memory = if memory.is_empty() { String::new() } else { format!("\n\n{memory}") };
    format!("{}\n\nToday is {today}.{memory}", system_prompt(name))
}

/// Stops a turn. Cloning shares the flag.
#[derive(Clone, Debug, Default)]
pub struct Abort(Arc<AtomicBool>);

impl Abort {
    pub fn abort(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_aborted(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Everything a turn takes from the database, read when the message is sent.
pub struct Plan {
    pub provider: ActiveProvider,
    /// Claude only: `chatModel` and `chatEffort` of the settings.
    pub chat_model: String,
    pub chat_effort: String,
    /// Other providers: `aiReasoning` of the settings.
    pub reasoning: String,
    /// `pageContextEnabled`.
    pub page_context: bool,
    pub system: String,
    pub tools: Vec<&'static ToolDef>,
}

/// What the person's permissions say of one change, and the sentence for the confirmation card.
pub struct Review {
    pub needs_approval: bool,
    pub summary: String,
}

/// What a running turn asks of its surroundings.
pub trait Host {
    /// The job was cancelled (the lock): a flag, cheap.
    fn cancelled(&self) -> bool;
    /// Whether the assistant may go on (the app is unlocked and the assistant is switched on): looked up in the database.
    fn alive(&self) -> bool;
    /// Tells the panel the conversation changed.
    fn publish(&self, view: ChatView);
    /// May this change go ahead without asking, and what to tell the person about it.
    fn review(&self, def: &ToolDef, input: &Value) -> Review;
    /// Runs the operation of a tool as the assistant: its result, or the message of its error. Everything that comes back still
    /// has to go through `compact_result`.
    fn run_tool(&self, def: &ToolDef, input: &Value) -> Result<Value, String>;
    /// A random UUID.
    fn new_id(&self) -> String;
    fn now_ms(&self) -> i64;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatError {
    /// A turn is still running.
    Busy,
    /// Nothing is waiting for that answer.
    NoConfirm,
}

/// What can go wrong with a model call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallError {
    Claude(ClaudeError),
    Provider(ProviderFailure),
}

/// A message as the panel shows it (`ChatMessage` of src/shared/types.ts).
#[derive(Debug, Clone)]
enum Msg {
    User {
        id: String,
        text: String,
    },
    Assistant {
        id: String,
        text: String,
        tools: Vec<(String, bool)>,
        error: Option<String>,
        thinking: Option<String>,
        check: Option<Map<String, Value>>,
    },
    Confirm {
        id: String,
        op: String,
        summary: String,
        state: &'static str,
        failed: bool,
    },
}

impl Msg {
    fn assistant(id: String) -> Self {
        Self::Assistant { id, text: String::new(), tools: Vec::new(), error: None, thinking: None, check: None }
    }

    fn id(&self) -> &str {
        match self {
            Self::User { id, .. } | Self::Assistant { id, .. } | Self::Confirm { id, .. } => id,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            Self::User { id, text } => json!({ "id": id, "role": "user", "text": text }),
            Self::Assistant { id, text, tools, error, thinking, check } => {
                let mut m = Map::new();
                m.insert("id".into(), json!(id));
                m.insert("role".into(), json!("assistant"));
                m.insert("text".into(), json!(text));
                m.insert("tools".into(), Value::Array(tools.iter().map(|(name, ok)| json!({ "name": name, "ok": ok })).collect()));
                if let Some(c) = check {
                    m.insert("check".into(), Value::Object(c.clone()));
                }
                if let Some(e) = error {
                    m.insert("error".into(), json!(e));
                }
                if let Some(t) = thinking {
                    m.insert("thinking".into(), json!(t));
                }
                Value::Object(m)
            }
            Self::Confirm { id, op, summary, state, failed } => {
                let mut m = Map::new();
                m.insert("id".into(), json!(id));
                m.insert("role".into(), json!("confirm"));
                m.insert("op".into(), json!(op));
                m.insert("summary".into(), json!(summary));
                m.insert("state".into(), json!(state));
                if *failed {
                    m.insert("failed".into(), json!(true));
                }
                Value::Object(m)
            }
        }
    }
}

#[derive(Default)]
struct Inner {
    /// The conversation as the model gets it (Anthropic's message shape). Taken by the running turn.
    history: Vec<Value>,
    display: Vec<Msg>,
    busy: Option<Abort>,
    /// The page block last put in the conversation, so an unchanged page is not repeated.
    last_page_block: Option<String>,
    /// The changes waiting for the person, and the answers given and not yet picked up.
    pending: Vec<String>,
    decided: HashMap<String, bool>,
    /// The tool being run right now (named so the panel can say so), until its result is in.
    running: Option<String>,
    /// Counts the times the conversation was cleared.
    generation: u64,
}

impl Inner {
    fn view(&self) -> ChatView {
        let activity = if self.busy.is_none() {
            Value::Null
        } else if !self.pending.is_empty() {
            json!({ "kind": "approval" })
        } else if let Some(tool) = &self.running {
            json!({ "kind": "tool", "tool": tool })
        } else {
            json!({ "kind": "model" })
        };
        ChatView { busy: self.busy.is_some(), activity, messages: self.display.iter().map(Msg::to_json).collect() }
    }

    fn message(&mut self, id: &str) -> Option<&mut Msg> {
        self.display.iter_mut().find(|m| m.id() == id)
    }
}

/// One turn, from the moment the message is accepted until [`Chat::run`] has finished it.
pub struct Turn {
    abort: Abort,
    history: Vec<Value>,
    before: usize,
    prev_block: Option<String>,
    current: String,
    generation: u64,
}

impl Turn {
    /// Stops the turn from outside (for a lock that cancels the job it runs on).
    pub fn abort(&self) -> &Abort {
        &self.abort
    }
}

/// The conversation.
pub struct Chat {
    inner: Mutex<Inner>,
    /// The jobs of the import and Overview screens (`import.assist*`, `insights.run`), which the lock and switching the assistant off
    /// stop (`jobs.rs`).
    ai: crate::jobs::AiJobs,
    wake: Condvar,
    confirm_timeout: Duration,
}

impl Default for Chat {
    fn default() -> Self {
        Self::new()
    }
}

impl Chat {
    pub fn new() -> Self {
        Self::with_confirm_timeout(CONFIRM_TIMEOUT)
    }

    pub fn with_confirm_timeout(confirm_timeout: Duration) -> Self {
        Self { inner: Mutex::default(), ai: crate::jobs::AiJobs::default(), wake: Condvar::new(), confirm_timeout }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The state of the assistant's jobs for the screens of the import and the Overview.
    pub fn ai(&self) -> &crate::jobs::AiJobs {
        &self.ai
    }

    /// A CSV check shown in the chat (`checkActivity`): its reasoning while it runs (one section per part of the file) and its notes
    /// at the end. Display only: the conversation with the model is not changed. Returns the id of its message.
    pub fn check_begin(&self, id: String, file_name: &str) -> String {
        let mut check = Map::new();
        check.insert("fileName".into(), json!(file_name));
        check.insert("groupsDone".into(), json!(0));
        check.insert("groupsTotal".into(), json!(0));
        check.insert("done".into(), json!(false));
        let mut m = Msg::assistant(id.clone());
        if let Msg::Assistant { check: slot, .. } = &mut m {
            *slot = Some(check);
        }
        self.lock().display.push(m);
        id
    }

    fn with_check(&self, id: &str, f: impl FnOnce(&mut String, &mut Option<String>, &mut Option<String>, &mut Map<String, Value>)) {
        let mut i = self.lock();
        if let Some(Msg::Assistant { text, error, thinking, check: Some(check), .. }) = i.message(id) {
            f(text, error, thinking, check);
        }
    }

    /// The reasoning of part `part` of `of`, as it comes.
    pub fn check_thinking(&self, id: &str, sections: &mut std::collections::BTreeMap<usize, String>, part: usize, of: usize, piece: &str) {
        sections.entry(part).or_default().push_str(piece);
        let joined =
            sections
                .iter()
                .map(|(n, t)| {
                    if of > 1 {
                        format!("— {n}/{of} —\n{}", kb_core::jsstr::js_trim(t))
                    } else {
                        kb_core::jsstr::js_trim(t).to_owned()
                    }
                })
                .collect::<Vec<_>>()
                .join("\n\n");
        self.with_check(id, |_, _, thinking, _| *thinking = Some(joined));
    }

    pub fn check_progress(&self, id: &str, done: usize, total: usize) {
        self.with_check(id, |_, _, _, c| {
            c.insert("groupsDone".into(), json!(done));
            c.insert("groupsTotal".into(), json!(total));
        });
    }

    /// The check ended: its notes are the text, and the counts of what it did go in the card.
    pub fn check_finish(&self, id: &str, notes: &[String], counts: [usize; 4]) {
        self.with_check(id, |text, _, _, c| {
            c.insert("done".into(), json!(true));
            for (key, n) in ["categorised", "renamed", "rules", "existing"].iter().zip(counts) {
                c.insert((*key).into(), json!(n));
            }
            *text = notes.iter().map(|n| format!("- {n}")).collect::<Vec<_>>().join("\n");
        });
    }

    pub fn check_fail(&self, id: &str, message: &str) {
        self.with_check(id, |_, error, _, c| {
            c.insert("done".into(), json!(true));
            *error = Some(message.to_owned());
        });
    }

    /// What the panel shows.
    pub fn view(&self) -> ChatView {
        self.lock().view()
    }

    pub fn is_busy(&self) -> bool {
        self.lock().busy.is_some()
    }

    /// Takes the person's message: shows it, adds it to the conversation (masked, with the page when they allow it) and starts a
    /// turn that [`run`](Self::run) carries out. `Busy` while the assistant is still answering.
    pub fn begin(&self, text: &str, page_context: Option<&Value>, plan: &Plan, host: &dyn Host) -> Result<Turn, ChatError> {
        let (user_id, current) = (host.new_id(), host.new_id());
        let mut i = self.lock();
        if i.busy.is_some() {
            return Err(ChatError::Busy);
        }
        i.display.push(Msg::User { id: user_id, text: text.to_owned() });
        i.display.push(Msg::assistant(current.clone()));
        let before = i.history.len();
        // What the person typed may hold an account number or an address too: it is masked before it leaves, like everything else.
        let (content, block) =
            with_page_context(&mask_private(text, Some(MAX_MESSAGE)), page_context, plan.page_context, i.last_page_block.as_deref());
        let prev_block = std::mem::replace(&mut i.last_page_block, block);
        i.history.push(json!({ "role": "user", "content": content }));
        let abort = Abort::default();
        i.busy = Some(abort.clone());
        let history = std::mem::take(&mut i.history);
        Ok(Turn { abort, history, before, prev_block, current, generation: i.generation })
    }

    /// Stops the answer: what is running ends, what waits for the person counts as declined. Gives what the panel shows at that
    /// moment (the turn is still winding down).
    pub fn stop(&self) -> ChatView {
        let mut i = self.lock();
        if let Some(abort) = &i.busy {
            abort.abort();
        }
        for id in std::mem::take(&mut i.pending) {
            i.decided.insert(id, false);
        }
        self.wake.notify_all();
        i.view()
    }

    /// Starts over: stops what is running and forgets the conversation. Gives what the panel shows then.
    pub fn reset(&self) -> ChatView {
        let mut i = self.lock();
        if let Some(abort) = &i.busy {
            abort.abort();
        }
        for id in std::mem::take(&mut i.pending) {
            i.decided.insert(id, false);
        }
        i.history.clear();
        i.display.clear();
        i.last_page_block = None;
        i.generation += 1;
        self.wake.notify_all();
        i.view()
    }

    /// The person's answer to a change that waits for it. Gives what the panel shows once the answer is in.
    pub fn confirm(&self, id: &str, approve: bool) -> Result<ChatView, ChatError> {
        let mut i = self.lock();
        let Some(at) = i.pending.iter().position(|p| p == id) else { return Err(ChatError::NoConfirm) };
        i.pending.remove(at);
        if let Some(Msg::Confirm { state, .. }) = i.message(id) {
            *state = if approve { "approved" } else { "declined" };
        }
        i.decided.insert(id.to_owned(), approve);
        self.wake.notify_all();
        Ok(i.view())
    }

    /// Carries out a turn on the calling thread, to its end.
    pub fn run(&self, turn: Turn, plan: &Plan, host: &dyn Host, http: &dyn HttpClient) {
        let Turn { abort, mut history, before, prev_block, current, generation } = turn;
        let native = plan.provider.preset().id == "anthropic";
        let mut model = ProviderModel { http, plan, host, abort: &abort, native };
        let mut deps = ChatDeps { chat: self, host, abort: &abort, current, auto: None, last_publish: Instant::now() };
        let result = run_turn(&mut history, &mut model, &mut deps);
        let current = deps.current.clone();
        self.finish(Finished { history, before, prev_block, generation, current }, plan, result, native);
        host.publish(self.view());
    }

    /// What follows a turn (`.then`, `.catch` and `.finally` of `send`): the turn is made valid again, the error is told, and the
    /// assistant is free to answer the next message.
    fn finish(&self, mut turn: Finished, plan: &Plan, result: Result<TurnEnd, CallError>, native: bool) {
        let name = plan.provider.preset().assistant_name.clone();
        let mut i = self.lock();
        let same = i.generation == turn.generation;
        let error: Option<String> = match &result {
            Ok(end) => {
                if *end != TurnEnd::Done {
                    settle(if same { &mut turn.history } else { &mut i.history }, turn.before, "(Stopped before finishing.)");
                }
                match end {
                    TurnEnd::Refusal => Some(format!("{name} declined to answer this.")),
                    TurnEnd::MaxTokens => Some("The answer was cut off. Ask for something shorter.".to_owned()),
                    TurnEnd::TooManySteps => Some(format!("{name} took too many steps. Try a more specific question.")),
                    TurnEnd::Aborted => Some("Stopped.".to_owned()),
                    TurnEnd::Done => None,
                }
            }
            Err(err) => {
                let text = explain(err, native, &name);
                settle(if same { &mut turn.history } else { &mut i.history }, turn.before, &format!("(Stopped: {text})"));
                Some(text)
            }
        };
        let short = (if same { turn.history.len() } else { i.history.len() }) <= turn.before;
        if short {
            i.last_page_block = turn.prev_block.take();
        }
        if let (Some(text), Some(Msg::Assistant { error, .. })) = (error, i.message(&turn.current)) {
            *error = Some(text);
        }
        i.display.retain(|m| !matches!(m, Msg::Assistant { text, tools, error, thinking, check, .. } if text.is_empty() && tools.is_empty() && error.is_none() && thinking.is_none() && check.is_none()));
        i.busy = None;
        i.running = None;
        i.pending.clear();
        i.decided.clear();
        if same {
            i.history = turn.history;
        }
    }

    /// Waits for the person's answer to the change `id`; declined when the turn is stopped, the job is cancelled or too long passes.
    fn wait_for(&self, id: &str, abort: &Abort, host: &dyn Host) -> bool {
        let deadline = Instant::now() + self.confirm_timeout;
        let mut i = self.lock();
        loop {
            if let Some(answer) = i.decided.remove(id) {
                return answer;
            }
            if abort.is_aborted() || host.cancelled() || Instant::now() >= deadline {
                i.pending.retain(|p| p != id);
                if let Some(Msg::Confirm { state, .. }) = i.message(id).filter(|_| !abort.is_aborted()) {
                    *state = "declined";
                }
                return false;
            }
            i = self.wake.wait_timeout(i, Duration::from_millis(100)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }
}

/// What a finished turn carries to [`Chat::finish`].
struct Finished {
    history: Vec<Value>,
    before: usize,
    prev_block: Option<String>,
    generation: u64,
    current: String,
}

/// `settleTurn`: leaves the conversation valid after a turn that did not finish. An unanswered tool call is dropped; changes that
/// already ran stay in the history (so the model knows they were made) and the turn is closed with a short note; a turn where
/// nothing ran is taken back.
pub fn settle(history: &mut Vec<Value>, before: usize, note: &str) {
    if let Some(last) = history.last() {
        if last["role"] == "assistant" && last["content"].to_string().contains("\"tool_use\"") {
            history.pop();
        }
    }
    let ran_tools =
        history.get(before..).unwrap_or(&[]).iter().any(|m| {
            m["role"] == "user" && m["content"].as_array().is_some_and(|blocks| blocks.iter().any(|b| b["type"] == "tool_result"))
        });
    if history.last().is_none_or(|m| m["role"] != "user") {
        return;
    }
    if ran_tools {
        history.push(json!({ "role": "assistant", "content": note }));
    } else {
        history.truncate(before);
    }
}

/// The plain-language error for a failed call.
fn explain(err: &CallError, native: bool, name: &str) -> String {
    match err {
        CallError::Claude(e) if native => explain_error(e),
        CallError::Claude(_) => format!("Something went wrong talking to {name}."),
        CallError::Provider(e) => explain_provider_error(e, name),
    }
}

/// The model of a turn: Claude's or an OpenAI-compatible provider's.
struct ProviderModel<'a> {
    http: &'a dyn HttpClient,
    plan: &'a Plan,
    host: &'a dyn Host,
    abort: &'a Abort,
    native: bool,
}

impl Model<CallError> for ProviderModel<'_> {
    fn call(&mut self, messages: &[Value], on_text: &mut dyn FnMut(&str), on_thinking: &mut dyn FnMut(&str)) -> Result<Value, CallError> {
        let (abort, host) = (self.abort, self.host);
        let cancelled = move || abort.is_aborted() || host.cancelled();
        let plan = self.plan;
        if self.native {
            let key = plan.provider.key.as_ref().ok_or(CallError::Claude(ClaudeError::Status { status: 401, message: String::new() }))?;
            let (fields, betas) = model_params(&plan.chat_model, &plan.chat_effort);
            let body = request_body(&fields, &plan.system, &tool_list(&plan.tools), messages);
            stream_message(self.http, key, &betas, &body, &cancelled, on_text, on_thinking).map_err(CallError::Claude)
        } else {
            let request = ChatRequest {
                system: &plan.system,
                messages,
                tools: &plan.tools,
                max_tokens: MAX_TOKENS,
                reasoning: reasoning_params(&plan.provider.preset().id, &plan.reasoning),
            };
            openai_chat(self.http, &plan.provider, &request, host.now_ms(), &cancelled, on_text, on_thinking).map_err(CallError::Provider)
        }
    }

    fn retryable(&self, err: &CallError) -> bool {
        match err {
            CallError::Claude(e) => self.native && *e == ClaudeError::Other,
            CallError::Provider(e) => !self.native && *e == ProviderFailure::ToolArguments,
        }
    }
}

/// What the loop does with the conversation: the tools, the confirmations, and what the panel shows.
struct ChatDeps<'a> {
    chat: &'a Chat,
    host: &'a dyn Host,
    abort: &'a Abort,
    /// The assistant message the answer goes into now.
    current: String,
    /// The last change made without asking: marked when it then fails.
    auto: Option<(String, &'static str)>,
    last_publish: Instant,
}

impl ChatDeps<'_> {
    /// `publish`: now, or at most every [`PUBLISH_EVERY`] while text is streaming in (the end of the turn tells the last state).
    fn publish(&mut self, now: bool) {
        if now || self.last_publish.elapsed() >= PUBLISH_EVERY {
            self.host.publish(self.chat.view());
            self.last_publish = Instant::now();
        }
    }

    /// A card for a change, and a new bubble for what the model says after it.
    fn card(&mut self, card: Msg) -> bool {
        let next = self.host.new_id();
        let mut i = self.chat.lock();
        let pending = matches!(&card, Msg::Confirm { state: "pending", .. });
        let id = card.id().to_owned();
        i.display.push(card);
        if pending {
            i.pending.push(id);
        }
        i.display.push(Msg::assistant(next.clone()));
        self.current = next;
        pending
    }
}

impl Deps for ChatDeps<'_> {
    fn run_tool(&mut self, name: &str, input: &Value) -> (bool, String) {
        let Some(def) = op_for_tool(name) else { return (false, format!("Unknown tool {name}.")) };
        match self.host.run_tool(def, input) {
            Ok(data) => (true, compact_result(def.op, &data, Some(input))),
            Err(message) => (false, message),
        }
    }

    fn mutates(&self, name: &str) -> bool {
        op_for_tool(name).is_some_and(|d| d.mutates)
    }

    fn precheck(&self, name: &str, input: &Value) -> Option<String> {
        precheck(name, input)
    }

    fn confirm(&mut self, name: &str, input: &Value) -> bool {
        let def = op_for_tool(name);
        let id = self.host.new_id();
        let none = json!({});
        let review = def.map(|d| self.host.review(d, if input.is_null() { &none } else { input }));
        let op = def.map_or(name, |d| d.op);
        let summary = review.as_ref().map_or_else(|| name.to_owned(), |r| r.summary.clone());
        // Allowed by the person's permissions: done without asking, and shown as such.
        if let (Some(d), Some(Review { needs_approval: false, .. })) = (def, &review) {
            self.card(Msg::Confirm { id: id.clone(), op: op.to_owned(), summary, state: "auto", failed: false });
            self.auto = Some((id, d.op));
            self.publish(true);
            return true;
        }
        self.card(Msg::Confirm { id: id.clone(), op: op.to_owned(), summary, state: "pending", failed: false });
        self.publish(true);
        self.chat.wait_for(&id, self.abort, self.host)
    }

    fn on_event(&mut self, event: LoopEvent) {
        if let LoopEvent::ToolStart(name) = event {
            self.chat.lock().running = Some(name);
            self.publish(true);
            return;
        }
        {
            let mut i = self.chat.lock();
            let current = self.current.clone();
            match &event {
                LoopEvent::Text(t) => {
                    if let Some(Msg::Assistant { text, .. }) = i.message(&current) {
                        text.push_str(t);
                    }
                }
                LoopEvent::Thinking(t) => {
                    if let Some(Msg::Assistant { thinking, .. }) = i.message(&current) {
                        thinking.get_or_insert_with(String::new).push_str(t);
                    }
                }
                LoopEvent::Tool { name, ok } => {
                    i.running = None;
                    if let Some(Msg::Assistant { tools, .. }) = i.message(&current) {
                        tools.push((name.clone(), *ok));
                    }
                    if let Some((card, _)) = self.auto.clone().filter(|(_, op)| op_for_tool(name).is_some_and(|d| d.op == *op)) {
                        if !ok {
                            if let Some(Msg::Confirm { failed, .. }) = i.message(&card) {
                                *failed = true;
                            }
                        }
                        self.auto = None;
                    }
                }
                LoopEvent::ToolStart(_) => {}
            }
        }
        self.publish(false);
    }

    fn aborted(&self) -> bool {
        self.abort.is_aborted() || self.host.cancelled() || !self.host.alive()
    }
}
