//! Service operations: assistant.send/confirm/stop/reset (A2; src/main/ipc.ts, src/main/assistant/chat.ts). The conversation, its
//! tool loop and the calls to the providers are in `kb-assistant` (`chat`); this file starts and stops a turn and answers what the
//! turn asks of the app while it runs.
//!
//! `assistant.send` answers at once with the state of the conversation (the person's message and an empty answer) and the turn goes
//! on in a thread of its own, registered as a job so that the lock cancels it. The panel hears of progress through
//! `assistant.update` events carrying the whole status. The tools the model asks for run through the operation table as the
//! assistant (`Worker::op`, which is `dispatch_checked`): it is offered no operation of the settings, the keys, the providers or its
//! own permissions, and every result is masked before the model sees it. A change that needs the person's approval waits for
//! `assistant.confirm` (30 minutes at most, then it counts as declined; stop, reset, the lock and switching the assistant off end
//! the wait at once).
//!
//! Like the other assistant operations these are the person's alone (`CoreService::invoke_as` refuses them to any other actor) and
//! repeat the assistant switch first, before the input is looked at.
use super::assistant::{publish, refuse, status_of, status_with, ServiceHttp};
use super::assistant_describe::{describe_change, is_pdf_commit};
use crate::jobs::{JobCtx, ServiceTable};
use crate::{AppError, AppEvent};
use kb_assistant::chat::{build_system, ChatError, Host, Plan, Review};
use kb_assistant::permissions::{needs_approval, Permissions, Source};
use kb_assistant::providers::{active_provider, configured_gap_error, resolve_provider, ActiveProvider};
use kb_assistant::secret::key_name;
use kb_assistant::status::{assistant_status, ChatView};
use kb_assistant::tools::{assistant_tools, is_memory_tool, ToolDef};
use kb_assistant::Secret;
use kb_core::input::{optional, parse_input, Empty, Trimmed, Uuid};
use kb_core::settings::get_settings;
use kb_core::Actor;
use kb_db::queries::assistant::AssistantQueries;
use serde::de::{self, Deserializer};
use serde::Deserialize;
use serde_json::{json, Value};

pub(super) fn register(table: &mut ServiceTable) {
    table.add("assistant.send", send);
    table.add("assistant.confirm", confirm);
    table.add("assistant.stop", stop);
    table.add("assistant.reset", reset);
}

/// `pageContext`: valid as `PageContextSchema` says (the text that goes to the model is made from it, masked, in `kb-assistant`).
struct PageContext(Value);

impl<'de> Deserialize<'de> for PageContext {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = Value::deserialize(d)?;
        if kb_assistant::page_context::parse(&raw).is_some() {
            Ok(Self(raw))
        } else {
            Err(de::Error::custom("Invalid page context."))
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SendIn {
    text: Trimmed<1, 8000>,
    #[serde(default, deserialize_with = "optional")]
    page_context: Option<PageContext>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmIn {
    id: Uuid,
    approve: bool,
}

fn busy() -> AppError {
    AppError::new("assistant.busy", "The assistant is still answering.")
}

/// A random version 4 UUID, for the messages of the conversation.
pub(super) fn new_id() -> String {
    let mut b = kb_crypto::random_bytes::<16>();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

/// What a turn takes from the database when the message is sent: the provider in use (which must be ready to answer), the models,
/// the system prompt with the day and what the assistant remembers, and the tools (without the memory tools while nothing is
/// remembered, as the TypeScript has it).
fn make_plan(w: &crate::Worker) -> Result<Plan, AppError> {
    let core = w.core();
    if let Some(refusal) = core.assistant_refusal("assistant.send", Actor::User, &Value::Null) {
        return Err(refusal);
    }
    let db = core.db()?;
    let settings = get_settings(db)?;
    let id = resolve_provider(&settings, None).preset.id;
    let key = db.secret_get(&key_name(&id))?.map(Secret::new);
    let provider = active_provider(&settings, key);
    if let Some((code, message)) = configured_gap_error(&provider) {
        return Err(AppError::new(code, message));
    }
    let memory = kb_core::memory::memory_prompt(db)?;
    let tools = assistant_tools().iter().filter(|t| !memory.is_empty() || !is_memory_tool(t)).collect();
    let system = build_system(&provider.preset().assistant_name, &core.today(), &memory);
    let text = |key: &str| settings.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    let page_context = match settings.get("pageContextEnabled") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|x| x != 0.0),
        Some(_) => true,
    };
    Ok(Plan {
        provider,
        chat_model: text("chatModel"),
        chat_effort: text("chatEffort"),
        reasoning: text("aiReasoning"),
        page_context,
        system,
        tools,
    })
}

/// What a running turn asks of the app, answered on the turn's own job thread.
struct ServiceHost<'a> {
    ctx: &'a JobCtx,
    /// The provider of the turn, for the status the panel is sent.
    provider: ActiveProvider,
}

impl Host for ServiceHost<'_> {
    fn cancelled(&self) -> bool {
        self.ctx.cancel().is_cancelled()
    }

    fn alive(&self) -> bool {
        self.ctx
            .with_core(|w| w.core().is_unlocked() && w.core().assistant_refusal("assistant.send", Actor::User, &Value::Null).is_none())
            .unwrap_or(false)
    }

    fn publish(&self, view: ChatView) {
        let status = assistant_status(Some(&self.provider), &view);
        self.ctx.emit(AppEvent::Other(json!({ "type": "assistant.update", "status": status })));
    }

    fn review(&self, def: &ToolDef, input: &Value) -> Review {
        let (op, input) = (def.op, input.clone());
        self.ctx
            .with_core(move |w| {
                let core = w.core();
                let permissions =
                    core.db().and_then(get_settings).map(|s| Permissions::from_setting(s.get("permissions"))).unwrap_or_default();
                let summary = describe_change(core, op, &input);
                let pdf = is_pdf_commit(core, op, &input);
                Review { needs_approval: needs_approval(&permissions, op, &input, Source::Chat, pdf), summary }
            })
            .unwrap_or_else(|_| Review { needs_approval: true, summary: op.to_owned() })
    }

    fn run_tool(&self, def: &ToolDef, input: &Value) -> Result<Value, String> {
        let (op, input) = (def.op, input.clone());
        let done = self.ctx.with_core(move |w| w.op(Actor::Assistant, op, input)).map_err(|e| e.message)?;
        let data = done.map_err(|e| e.message)?;
        if op.starts_with("import.") {
            self.ctx.emit(AppEvent::Other(json!({ "type": "import.updated" })));
        }
        Ok(data)
    }

    fn new_id(&self) -> String {
        new_id()
    }

    fn now_ms(&self) -> i64 {
        self.ctx.with_core(|w| w.now_ms()).unwrap_or(0)
    }
}

/// Starts the answer to a message: the person's message goes into the conversation, the turn goes on in the background.
fn send(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.send", Value::Null)?;
    let input: SendIn = parse_input(input)?;
    let chat = ctx.chat().clone();
    if chat.is_busy() {
        return Err(busy());
    }
    let plan = ctx.with_core(|w| make_plan(w))??;
    let host = ServiceHost { ctx, provider: plan.provider.clone() };
    let page_context = input.page_context.as_ref().map(|p| &p.0);
    let turn = chat.begin(&input.text.0, page_context, &plan, &host).map_err(|_: ChatError| busy())?;
    // The state is read before the turn can change it: what the person gets back is the message and the empty answer.
    let status = match status_of(ctx) {
        Ok(status) => status,
        Err(e) => {
            chat.reset();
            return Err(e);
        }
    };
    let abort = turn.abort().clone();
    let started = ctx.spawn_background("assistant.send", {
        let chat = chat.clone();
        move |bg| {
            let host = ServiceHost { ctx: bg, provider: plan.provider.clone() };
            let http = ServiceHttp { http: bg.http(), cancel: bg.cancel(), abort: Some(&abort) };
            chat.run(turn, &plan, &host, &http);
        }
    });
    if let Err(e) = started {
        chat.reset();
        return Err(e);
    }
    publish(ctx, &status);
    Ok(status)
}

/// The person's answer to a change that waits for it.
fn confirm(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.confirm", Value::Null)?;
    let ConfirmIn { id, approve } = parse_input(input)?;
    let view =
        ctx.chat().confirm(&id.0, approve).map_err(|_| AppError::new("assistant.no_confirm", "This request is no longer waiting."))?;
    let status = status_with(ctx, view)?;
    publish(ctx, &status);
    Ok(status)
}

/// Stops the answer that is coming in.
fn stop(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.stop", Value::Null)?;
    parse_input::<Empty>(input)?;
    status_with(ctx, ctx.chat().stop())
}

/// Starts the conversation over.
fn reset(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.reset", Value::Null)?;
    parse_input::<Empty>(input)?;
    let status = status_with(ctx, ctx.chat().reset())?;
    publish(ctx, &status);
    Ok(status)
}
