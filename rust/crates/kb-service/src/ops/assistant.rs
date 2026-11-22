//! Service operations: assistant.status/setKey/models/clearKey/addProvider/renameProvider/removeProvider/configure (A1;
//! src/main/ipc.ts, src/main/assistant/{claude,models,provider}.ts, src/core/secrets.ts). The chat itself (send, confirm, stop,
//! reset) is `assistant_chat.rs` (batch A2).
//!
//! These operations run on job threads because the key check and the list of models go over the network. Being service
//! operations they do not pass `Core::dispatch_checked`, so each one repeats what it does: the assistant switch
//! (`Core::assistant_refusal`, the `ASSISTANT_OPS` guard), the validation of the contract, and the audit row. They are the
//! person's alone: `CoreService::invoke_as` refuses a service operation to any other actor, which is what keeps the assistant
//! away from the settings, the keys, the providers and its own permissions.
//!
//! The API key (src/core/secrets.ts) lives only in the `secrets` table of the encrypted database. It comes in through the input of
//! `assistant.setKey` straight into a zeroing [`Secret`], goes to the provider's own address and into the table, and is never in a
//! result, an event, the audit log or an error. The audit row of `assistant.setKey` is `{}`, as for the other operations
//! that carry a secret (the TypeScript writes the whole input there, the key included: that is not repeated).
use crate::http::{Http, HttpError, HttpRequest};
use crate::jobs::{JobCtx, ServiceTable};
use crate::{AppError, AppEvent};
use kb_assistant::providers::claude::{check_key, explain_error};
use kb_assistant::providers::claude_chat::claude_effort;
use kb_assistant::providers::openai::{explain_provider_error, list_models, ProviderFailure};
use kb_assistant::providers::{
    active_provider, add_custom_provider, check_base_url, is_custom_id, is_known_provider, is_provider_id, new_custom_id,
    remove_custom_provider, rename_custom_provider, resolve_provider, switch_provider, ActiveProvider, NewProvider, ASSISTANT_MODELS,
};
use kb_assistant::secret::key_name;
use kb_assistant::status::{assistant_status, ChatView};
use kb_assistant::{Failure, HttpClient, Request, Response, Secret};
use kb_core::input::{is_none, nullable_optional, optional, parse_input, Empty, Trimmed};
use kb_core::jsstr::{js_trim, zod_len};
use kb_core::settings::{get_settings, update_settings};
use kb_core::Actor;
use kb_db::queries::assistant::AssistantQueries;
use kb_db::Store;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

pub(super) fn register(table: &mut ServiceTable) {
    table.add("assistant.status", status);
    table.add("assistant.setKey", set_key);
    table.add("assistant.models", models);
    table.add("assistant.clearKey", clear_key);
    table.add("assistant.addProvider", add_provider);
    table.add("assistant.renameProvider", rename_provider);
    table.add("assistant.removeProvider", remove_provider);
    table.add("assistant.configure", configure);
}

/* ----- the network, as the assistant crate sees it ----- */

/// The service's [`Http`] as the assistant's [`HttpClient`]: the same requests, the same answers, the job's cancel flag.
pub(super) struct ServiceHttp<'a> {
    pub(super) http: &'a dyn Http,
    pub(super) cancel: &'a crate::Cancel,
    /// A second way to stop a call: the assistant's turn that is stopped by the person.
    pub(super) abort: Option<&'a kb_assistant::chat::Abort>,
}

fn failure(e: HttpError) -> Failure {
    match e {
        HttpError::Network(m) => Failure::Network(m),
        HttpError::Timeout => Failure::Timeout,
        HttpError::TooLarge => Failure::TooLarge,
        HttpError::Cancelled => Failure::Cancelled,
        HttpError::Unexpected(m) => Failure::Network(m),
    }
}

fn http_request(req: Request) -> HttpRequest {
    HttpRequest {
        method: req.method.to_owned(),
        url: req.url,
        headers: req.headers,
        body: req.body,
        max_body: req.max_body,
        timeout: Some(req.timeout),
        only_hosts: None,
    }
}

impl HttpClient for ServiceHttp<'_> {
    fn send(&self, req: Request) -> Result<Response, Failure> {
        let res = self.http.send(http_request(req)).map_err(failure)?;
        Ok(Response { status: res.status, headers: res.headers, body: res.body })
    }

    fn stream(&self, req: Request, cancelled: &dyn Fn() -> bool, line: &mut dyn FnMut(&str)) -> Result<u16, Failure> {
        // The service's stream looks at a `Cancel` flag. It is set from the caller's check between lines, and by a watcher that
        // looks at the job's own flags, so that a stop also ends a stream that has gone quiet.
        let flag = crate::Cancel::new();
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    if self.cancel.is_cancelled() || self.abort.is_some_and(kb_assistant::chat::Abort::is_aborted) {
                        flag.cancel();
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            });
            let mut inner = |l: &str| {
                if cancelled() {
                    flag.cancel();
                }
                line(l);
            };
            let result = self.http.stream(http_request(req), &flag, &mut inner).map_err(failure);
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            result
        })
    }
}

/* ----- helpers ----- */

fn cancelled_error() -> AppError {
    AppError::new("job.cancelled", "The job was cancelled.")
}

/// The refusal while the assistant is switched off (`assistantRefusal`): first, before the input is even looked at.
pub(super) fn refuse(ctx: &JobCtx, op: &'static str, input: Value) -> Result<(), AppError> {
    match ctx.with_core(move |w| w.core().assistant_refusal(op, Actor::User, &input))? {
        Some(refusal) => Err(refusal),
        None => Ok(()),
    }
}

/// The settings as the contract's `Settings` object.
fn settings_now(ctx: &JobCtx) -> Result<Map<String, Value>, AppError> {
    ctx.with_core(|w| get_settings(w.core().db()?))?
}

/// The provider in use with its key, or `None` while the assistant is switched off: the same as `activeProvider` with its failure
/// read as "nothing configured" (`status()` of chat.ts).
fn provider_in_use(w: &crate::Worker) -> Result<Option<ActiveProvider>, AppError> {
    if w.core().assistant_refusal("assistant.status", Actor::User, &Value::Null).is_some() {
        return Ok(None);
    }
    let db = w.core().db()?;
    let settings = get_settings(db)?;
    let id = resolve_provider(&settings, None).preset.id;
    let key = db.secret_get(&key_name(&id))?.map(Secret::new);
    Ok(Some(active_provider(&settings, key)))
}

/// `assistantStatus()` from a job thread.
pub(super) fn status_of(ctx: &JobCtx) -> Result<Value, AppError> {
    status_with(ctx, ctx.chat().view())
}

/// The status with the conversation as it was when `view` was taken (for an answer that must show the moment of the change).
pub(super) fn status_with(ctx: &JobCtx, view: ChatView) -> Result<Value, AppError> {
    ctx.with_core(move |w| Ok(assistant_status(provider_in_use(w)?.as_ref(), &view)))?
}

/// `publishStatus()`: tells the panel (`assistant.update`).
pub(super) fn publish_status(ctx: &JobCtx) -> Result<(), AppError> {
    publish(ctx, &status_of(ctx)?);
    Ok(())
}

/// Tells the panel this status.
pub(super) fn publish(ctx: &JobCtx, status: &Value) {
    ctx.emit(AppEvent::Other(json!({ "type": "assistant.update", "status": status })));
}

/// `resetChat()`: the conversation is tied to one provider's message format and starts over when the provider, its key or its
/// address changes.
fn reset_chat(ctx: &JobCtx) -> Result<(), AppError> {
    ctx.chat().reset();
    publish_status(ctx)
}

fn audit(store: &impl Store, op: &str, details: &impl Serialize) -> Result<(), AppError> {
    let text = serde_json::to_string(details).map_err(|_| AppError::failed())?;
    match store.audit_insert(Actor::User.as_str(), op, &text) {
        Ok(()) => Ok(()),
        Err(_) => Err(AppError::failed()),
    }
}

fn unknown_provider() -> AppError {
    AppError::new("assistant.unknown_provider", "That provider is no longer in your list.")
}

/* ----- the contract's types (src/shared/contract.ts) ----- */

/// `providerId`: a built-in provider or a custom one (`custom-…`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
struct ProviderId(String);

impl<'de> Deserialize<'de> for ProviderId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let id = String::deserialize(d)?;
        if is_provider_id(&id) {
            Ok(Self(id))
        } else {
            Err(de::Error::custom("Unknown provider."))
        }
    }
}

/// `baseUrl`: trimmed, at most 300 characters, and an address a key may be sent to (https, or http on this computer or network).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(transparent)]
struct BaseUrl(String);

impl<'de> Deserialize<'de> for BaseUrl {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let Trimmed::<0, 300>(url) = Trimmed::deserialize(d)?;
        match check_base_url(&url) {
            None => Ok(Self(url)),
            Some(why) => Err(de::Error::custom(why)),
        }
    }
}

type Name = Trimmed<1, 60>;
type Model = Trimmed<0, 200>;

/// `z.enum([...])` as a type: the value must be one of the names.
macro_rules! choice {
    ($name:ident, [$($value:literal),+]) => {
        #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
        #[serde(transparent)]
        struct $name(String);

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let v = String::deserialize(d)?;
                if [$($value),+].contains(&v.as_str()) {
                    Ok(Self(v))
                } else {
                    Err(de::Error::custom(concat!("expected one of ", $($value, " "),+)))
                }
            }
        }
    };
}

choice!(ClaudeModel, ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"]);
choice!(Effort, ["off", "low", "medium", "high", "xhigh", "max"]);
choice!(Reasoning, ["default", "off", "low", "medium", "high"]);
choice!(Mode, ["ask", "smart", "trust", "custom"]);
choice!(Rule, ["ask", "allow"]);
choice!(Kind, ["categorise", "rules", "organise", "balances", "deleteRules", "accounts", "import", "memory"]);

/// `z.partialRecord(kind, rule)`: only the known kinds, in the order they were given.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Rules(Vec<(Kind, Rule)>);

impl Serialize for Rules {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = s.serialize_map(Some(self.0.len()))?;
        for (k, v) in &self.0 {
            map.serialize_entry(k, v)?;
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Rules {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = Map::<String, Value>::deserialize(d)?;
        let mut rules = Vec::with_capacity(raw.len());
        for (k, v) in raw {
            let kind = Kind::deserialize(Value::String(k)).map_err(de::Error::custom)?;
            let rule = Rule::deserialize(v).map_err(de::Error::custom)?;
            rules.push((kind, rule));
        }
        Ok(Self(rules))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Permissions {
    mode: Mode,
    rules: Rules,
    mcp_always_ask: bool,
}

/// The input of `assistant.configure`: every field optional, in the order of the contract (the order of the audit row and of
/// the stored settings).
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ConfigureIn {
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    chat_model: Option<ClaudeModel>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    chat_effort: Option<Effort>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    csv_model: Option<ClaudeModel>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    csv_effort: Option<Effort>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    ai_reasoning: Option<Reasoning>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    ai_csv_reasoning: Option<Reasoning>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    permissions: Option<Permissions>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    mcp_enabled: Option<bool>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    page_context_enabled: Option<bool>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    ai_provider: Option<ProviderId>,
    #[serde(default, deserialize_with = "nullable_optional", skip_serializing_if = "is_none")]
    ai_base_url: Option<Option<BaseUrl>>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    ai_chat_model: Option<Model>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    ai_csv_model: Option<Model>,
    #[serde(default, deserialize_with = "optional", skip_serializing_if = "is_none")]
    ai_pdf_model: Option<Model>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SetKeyIn {
    api_key: zeroize::Zeroizing<String>,
    #[serde(default, deserialize_with = "optional")]
    provider: Option<ProviderId>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AddProviderIn {
    name: Name,
    base_url: BaseUrl,
    chat_model: Model,
    csv_model: Model,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RenameProviderIn {
    id: ProviderId,
    name: Name,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RemoveProviderIn {
    id: ProviderId,
}

/// The key of `assistant.setKey` as it is checked: trimmed, 1 to 500 characters, and for Claude shaped like one of its keys, for
/// the others without spaces and at least 8 characters.
fn checked_key(input: SetKeyIn) -> Result<(Secret, Option<ProviderId>), AppError> {
    let SetKeyIn { api_key, provider } = input;
    let key = Secret::new(js_trim(&api_key).to_owned());
    let len = zod_len(key.expose());
    if !(1..=500).contains(&len) {
        return Err(AppError::invalid_input("expected 1 to 500 characters"));
    }
    let text = key.expose();
    let anthropic = provider.as_ref().is_none_or(|p| p.0 == "anthropic");
    let claude_shape = text
        .strip_prefix("sk-ant-")
        .is_some_and(|r| r.len() >= 20 && r.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-'));
    if anthropic && !claude_shape {
        return Err(AppError::invalid_input("That doesn’t look like an Anthropic API key (it starts with sk-ant-)."));
    }
    if !(anthropic && claude_shape) && (text.chars().any(kb_core::jsstr::is_js_space) || len < 8) {
        return Err(AppError::invalid_input("That doesn’t look like an API key."));
    }
    Ok((key, provider))
}

/// Dev and test only: skip the online check of a key (`KASBOEK_SKIP_KEY_CHECK=1`). Ignored in release builds, which are the
/// packaged ones.
fn skip_key_check() -> bool {
    cfg!(debug_assertions) && std::env::var("KASBOEK_SKIP_KEY_CHECK").is_ok_and(|v| v == "1")
}

/* ----- the operations ----- */

fn status(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.status", Value::Null)?;
    parse_input::<Empty>(input)?;
    status_of(ctx)
}

fn set_key(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    // Not given to the closure of the guard: the key is not copied anywhere but into its `Secret`.
    refuse(ctx, "assistant.setKey", Value::Null)?;
    let (key, provider) = checked_key(parse_input(input)?)?;
    let settings = settings_now(ctx)?;
    let id = provider.map_or_else(|| settings.get("aiProvider").and_then(Value::as_str).unwrap_or("anthropic").to_owned(), |p| p.0);
    if !is_known_provider(&settings, &id) {
        return Err(unknown_provider());
    }
    if !skip_key_check() {
        let http = ServiceHttp { http: ctx.http(), cancel: ctx.cancel(), abort: None };
        let cancelled = || http.cancel.is_cancelled();
        if id == "anthropic" {
            check_key(&http, &key, &cancelled).map_err(|e| match e {
                kb_assistant::providers::claude::ClaudeError::Cancelled => cancelled_error(),
                other => AppError::new("assistant.bad_key", explain_error(&other)),
            })?;
        } else {
            // Check the key against this provider's own address, whether or not it is the one in use.
            let provider = ActiveProvider { resolved: resolve_provider(&settings, Some(&id)), key: Some(key.clone()) };
            list_models(&http, &provider, &cancelled).map_err(|e| match e {
                ProviderFailure::Cancelled => cancelled_error(),
                other => AppError::new("assistant.bad_key", explain_provider_error(&other, &provider.preset().name)),
            })?;
        }
    }
    ctx.cancel().check()?;
    let name = key_name(&id);
    ctx.with_core(move |w| {
        let db = w.core().db()?;
        db.transaction::<_, AppError, _>(|s| {
            s.secret_set(&name, key.expose())?;
            audit(s, "assistant.setKey", &json!({}))
        })
    })??;
    publish_status(ctx)?;
    status_of(ctx)
}

fn clear_key(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.clearKey", Value::Null)?;
    parse_input::<Empty>(input)?;
    ctx.with_core(|w| {
        let db = w.core().db()?;
        let id = resolve_provider(&get_settings(db)?, None).preset.id;
        db.transaction::<_, AppError, _>(|s| {
            s.secret_delete(&key_name(&id))?;
            audit(s, "assistant.clearKey", &json!({}))
        })
    })??;
    reset_chat(ctx)?;
    status_of(ctx)
}

fn models(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.models", Value::Null)?;
    parse_input::<Empty>(input)?;
    let provider = ctx.with_core(|w| provider_in_use(w))??.ok_or_else(AppError::failed)?;
    if provider.preset().id == "anthropic" {
        return Ok(json!(ASSISTANT_MODELS));
    }
    let http = ServiceHttp { http: ctx.http(), cancel: ctx.cancel(), abort: None };
    match list_models(&http, &provider, &|| http.cancel.is_cancelled()) {
        Ok(list) => Ok(json!(list)),
        Err(ProviderFailure::Cancelled) => Err(cancelled_error()),
        Err(other) => Err(AppError::new("assistant.models", explain_provider_error(&other, &provider.preset().name))),
    }
}

/// Writes the settings of a patch and the audit row of the operation together; returns the settings afterwards.
fn save(
    ctx: &JobCtx,
    op: &'static str,
    details: impl Serialize + Send + 'static,
    patch: Map<String, Value>,
    forget_key: Option<String>,
) -> Result<Value, AppError> {
    let next = ctx.with_core(move |w| {
        let db = w.core().db()?;
        db.transaction::<_, AppError, _>(|s| {
            let next = update_settings(s, &patch)?;
            if let Some(name) = &forget_key {
                s.secret_delete(name)?;
            }
            audit(s, op, &details)?;
            Ok(next)
        })
    })??;
    Ok(Value::Object(next))
}

fn add_provider(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.addProvider", Value::Null)?;
    let input: AddProviderIn = parse_input(input)?;
    let settings = settings_now(ctx)?;
    let id = new_custom_id(&kb_crypto::random_bytes::<6>().iter().map(|b| format!("{b:02x}")).collect::<String>());
    let init =
        NewProvider { name: &input.name.0, base_url: &input.base_url.0, chat_model: &input.chat_model.0, csv_model: &input.csv_model.0 };
    let patch = add_custom_provider(&settings, &id, &init);
    let next = save(ctx, "assistant.addProvider", input, patch, None)?;
    reset_chat(ctx)?;
    Ok(next)
}

fn rename_provider(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.renameProvider", Value::Null)?;
    let input: RenameProviderIn = parse_input(input)?;
    let settings = settings_now(ctx)?;
    if !is_custom_id(&input.id.0) || !is_known_provider(&settings, &input.id.0) {
        return Err(unknown_provider());
    }
    let patch = rename_custom_provider(&settings, &input.id.0, &input.name.0);
    let next = save(ctx, "assistant.renameProvider", input, patch, None)?;
    publish_status(ctx)?;
    Ok(next)
}

fn remove_provider(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.removeProvider", Value::Null)?;
    let input: RemoveProviderIn = parse_input(input)?;
    let settings = settings_now(ctx)?;
    if !is_custom_id(&input.id.0) || !is_known_provider(&settings, &input.id.0) {
        return Err(unknown_provider());
    }
    let patch = remove_custom_provider(&settings, &input.id.0);
    let key = key_name(&input.id.0);
    let next = save(ctx, "assistant.removeProvider", input, patch, Some(key))?;
    reset_chat(ctx)?;
    Ok(next)
}

fn configure(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "assistant.configure", input.clone())?;
    let input: ConfigureIn = parse_input(input)?;
    let before = settings_now(ctx)?;
    let Value::Object(given) = serde_json::to_value(&input).map_err(|_| AppError::failed())? else { return Err(AppError::failed()) };
    let text = |s: &Map<String, Value>, key: &str| s.get(key).and_then(Value::as_str).unwrap_or("").to_owned();
    // Another provider brings back its own address and models (or its suggested model the first time).
    let mut patch = Map::new();
    if let Some(to) =
        given.get("aiProvider").and_then(Value::as_str).filter(|to| Some(*to) != before.get("aiProvider").and_then(Value::as_str))
    {
        if !is_known_provider(&before, to) {
            return Err(unknown_provider());
        }
        patch = switch_provider(&before, to);
    }
    for (k, v) in &given {
        patch.insert(k.clone(), v.clone());
    }
    // A model that can't stop thinking gets the lowest level instead of "off".
    for (model_key, effort_key) in [("chatModel", "chatEffort"), ("csvModel", "csvEffort")] {
        let model = patch.get(model_key).map_or_else(|| text(&before, model_key), |v| v.as_str().unwrap_or("").to_owned());
        let effort = patch.get(effort_key).map_or_else(|| text(&before, effort_key), |v| v.as_str().unwrap_or("").to_owned());
        let lowered = claude_effort(&model, &effort);
        if lowered != effort {
            patch.insert(effort_key.into(), Value::String(lowered));
        }
    }
    let switched =
        patch.get("aiProvider").and_then(Value::as_str).is_some_and(|to| Some(to) != before.get("aiProvider").and_then(Value::as_str));
    let next = save(ctx, "assistant.configure", input, patch, None)?;
    // The conversation is tied to one provider's message format.
    if switched {
        reset_chat(ctx)?;
    } else {
        publish_status(ctx)?;
    }
    Ok(next)
}
