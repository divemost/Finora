//! One model call that must answer with JSON matching a schema, no tools (`callJson`, `callJsonSplit` and `withTimeLimit` of
//! src/main/assistant/{json,jobs}.ts, and `json` of openai.ts). Used by the CSV check, the PDF read and the tips of the
//! Overview. Claude gets the schema as its output format; the OpenAI-compatible providers get it as a strict JSON schema, or plain
//! JSON mode with the schema in the prompt where that is refused.
//!
//! Every request body is built here and nowhere else, as the TypeScript builds it: the JSON text of what is sent (key order,
//! numbers, string escapes) is the same, so the previews the person agrees to show exactly what goes out. The key goes in one
//! header, to the provider's own address only (`claude::stream_message` and `openai::request_with`).
use super::claude::{claude_failure, explain_error, ClaudeError};
use super::claude_chat::{claude_effort, model_params, stream_message};
use super::openai::{explain_provider_error, provider_failure, request_with, ProviderError, ProviderFailure, CHAT_TIMEOUT};
use super::openai_chat::{content_text, fallbacks, reasoning_params, Streamed};
use super::ActiveProvider;
use crate::http::{Failure, HttpClient, Request, Response};
use crate::sse::{parse_line, Line};
use kb_core::assist_plan::parse_json_answer;
use kb_core::jsstr::{is_js_space, js_trim};
use kb_core::AppError;
use serde_json::{json, Map, Value};
use std::cell::{Cell, RefCell};
use std::time::{Duration, Instant};

/// The longest answer asked for. Reasoning counts against it, so a part's expected answer is kept far below this. Servers that
/// allow less are lowered to 8192 (`openai_chat::fallbacks`).
const MAX_TOKENS: u64 = 32_000;
/// Most model calls for one part, with all its retries.
const MAX_CALLS: usize = 16;
/// The longest answer read of a provider that does not stream.
const MAX_BODY: usize = 32 * 1024 * 1024;
const TOO_LARGE: &str = "This part of the file was too large for one answer. Try again, or a shorter export.";

/// How a JSON call can end without an answer.
#[derive(Debug, Clone, PartialEq)]
pub enum JsonError {
    /// An error with its code and message, as the person sees it.
    Failed(AppError),
    /// The answer was cut off at the output limit (`TruncatedError`); `answered` says that some text of it came.
    Truncated { message: String, answered: bool },
    /// The job was stopped (by the person or the lock).
    Cancelled,
}

impl JsonError {
    fn truncated(answered: bool) -> Self {
        Self::Truncated { message: TOO_LARGE.to_owned(), answered }
    }
}

/// A schema as the two kinds of provider get it: `z.toJSONSchema` for the OpenAI-compatible ones, and what the Anthropic
/// SDK's `betaZodOutputFormat` makes of it for Claude. Both written by the TypeScript (`rust/crates/kb-assistant/src/data`).
pub struct Schema {
    pub openai: Value,
    pub claude: Value,
    /// What the schema accepts without forgiving anything. The Anthropic SDK checks every text block of Claude's answer against
    /// it (`betaZodOutputFormat`'s `parse`) and fails the call for one that does not fit, so the forgiving reader only ever sees
    /// answers that fit when Claude answers.
    pub accepts: fn(&Value) -> bool,
}

impl Schema {
    pub fn parse(openai: &str, claude: &str, accepts: fn(&Value) -> bool) -> Self {
        Self {
            openai: serde_json::from_str(openai).expect("the schema is JSON"),
            claude: serde_json::from_str(claude).expect("the schema is JSON"),
            accepts,
        }
    }
}

/* ----- the reasoning level of a job ----- */

/// Claude's levels for a model (`claudeEfforts`).
fn claude_efforts(model: &str) -> Vec<&'static str> {
    let can_stop = model == "claude-sonnet-5-5" || model == "claude-haiku-5-5";
    ["off", "low", "medium", "high", "xhigh", "max"].into_iter().filter(|e| can_stop || *e != "off").collect()
}

/// `lowerClaudeEffort`: one step less reasoning.
fn lower_claude_effort(model: &str, effort: &str) -> String {
    let levels = claude_efforts(model);
    let at = levels.iter().position(|l| *l == claude_effort(model, effort)).unwrap_or(0);
    levels[at.saturating_sub(1)].to_owned()
}

/// `lowerReasoning`: "default" counts as medium and goes to low, then off.
fn lower_reasoning(level: &str) -> String {
    let ladder = ["off", "low", "medium", "high"];
    let at: i64 = if level == "default" { 2 } else { ladder.iter().position(|l| *l == level).map_or(-1, |i| i as i64) };
    ladder[(at - 1).max(0) as usize].to_owned()
}

/// What the settings say of how the files-reading jobs think: Claude's model and level for them, and the level for the others.
#[derive(Debug, Clone, Default)]
pub struct Levels {
    pub csv_model: String,
    pub csv_effort: String,
    pub reasoning: String,
}

impl Levels {
    pub fn from_settings(settings: &Map<String, Value>) -> Self {
        let text = |k: &str| settings.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        Self { csv_model: text("csvModel"), csv_effort: text("csvEffort"), reasoning: text("aiCsvReasoning") }
    }

    /// The reasoning level of a job lowered `steps` times: Claude's and the other providers'.
    pub fn at(&self, model: Option<&str>, steps: usize) -> (String, String) {
        let (mut claude, mut other) = (self.csv_effort.clone(), self.reasoning.clone());
        for _ in 0..steps {
            claude = lower_claude_effort(model.unwrap_or(&self.csv_model), &claude);
            other = lower_reasoning(&other);
        }
        (claude, other)
    }
}

/* ----- one call ----- */

/// What a call is made with.
pub struct JsonCall<'a> {
    pub client: &'a dyn HttpClient,
    pub provider: &'a ActiveProvider,
    pub levels: &'a Levels,
    /// The job was stopped (a flag): the call ends as soon as it can.
    pub cancelled: &'a (dyn Fn() -> bool + Sync),
    /// The longest one call may take (`limitMs`).
    pub limit: Duration,
}

/// One request.
pub struct JsonRequest<'a> {
    pub system: &'a str,
    pub schema: &'a Schema,
    pub context: &'a str,
    /// The model to call; the one chosen for reading files when left out.
    pub model: Option<&'a str>,
    /// How many times the reasoning is lowered (a retry after the reasoning used the room up).
    pub lower: usize,
    /// What is being read, for the message when the model declines ("this file" when left out).
    pub what: Option<&'a str>,
    /// Gets the model's reasoning as it comes (the CSV check shows it in the panel).
    pub on_thinking: Option<&'a (dyn Fn(&str) + Sync)>,
}

fn failed(e: AppError) -> JsonError {
    JsonError::Failed(e)
}

fn claude_error(e: &ClaudeError) -> JsonError {
    if *e == ClaudeError::Cancelled {
        return JsonError::Cancelled;
    }
    let mut err = AppError::new("assistant.failed", explain_error(e));
    err.details = Some(claude_failure(e));
    failed(err)
}

fn provider_error(e: &ProviderFailure, name: &str) -> JsonError {
    if *e == ProviderFailure::Cancelled {
        return JsonError::Cancelled;
    }
    let mut err = AppError::new("assistant.failed", explain_provider_error(e, name));
    err.details = Some(provider_failure(e));
    failed(err)
}

/// The model's answer as JSON text (`callJson`), from the given model, else the one chosen for reading files. `stop` is the flag
/// of this call: the job's, and the time limit's.
pub fn call_json(call: &JsonCall<'_>, req: &JsonRequest<'_>, stop: &dyn Fn() -> bool) -> Result<String, JsonError> {
    let name = call.provider.preset().assistant_name.as_str();
    let (claude_level, other_level) = call.levels.at(req.model, req.lower);
    if call.provider.preset().id != "anthropic" {
        let model = req.model.map_or_else(|| call.provider.resolved.csv_model.as_str(), |m| m);
        let reasoning = reasoning_params(&call.provider.preset().id, &other_level);
        return openai_json(call, req, model, &reasoning, stop).map_err(|e| match e {
            Retry::Failure(f) => provider_error(&f, name),
            Retry::Truncated(answered) => JsonError::truncated(answered),
        });
    }
    let model = req.model.unwrap_or(&call.levels.csv_model);
    let (mut fields, betas) = model_params(model, &claude_level);
    fields.push(("max_tokens", json!(MAX_TOKENS)));
    let mut body = Map::new();
    for (k, v) in &fields {
        body.insert((*k).to_owned(), v.clone());
    }
    // `{...params.output_config, format}`: the effort, then the output format.
    let mut output = body.get("output_config").and_then(Value::as_object).cloned().unwrap_or_default();
    output.insert("format".into(), json!({ "type": "json_schema", "schema": req.schema.claude }));
    body.insert("output_config".into(), Value::Object(output));
    body.insert("system".into(), json!(req.system));
    body.insert("messages".into(), json!([{ "role": "user", "content": req.context }]));
    body.insert("stream".into(), Value::Bool(true));
    let Some(key) = call.provider.key.as_ref() else {
        return Err(failed(AppError::new("assistant.no_key", "Add your Anthropic API key in Settings → Assistant first.")));
    };
    let on_thinking = req.on_thinking;
    let message = stream_message(call.client, key, &betas, &Value::Object(body), stop, &mut |_| {}, &mut |t| {
        if let Some(f) = on_thinking {
            f(t);
        }
    })
    .map_err(|e| claude_error(&e))?;
    // The SDK reads every text block as the schema says and fails the call for one that does not fit (or is no JSON at all).
    let texts = || message["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str());
    if texts().any(|t| !serde_json::from_str::<Value>(t).is_ok_and(|v| (req.schema.accepts)(&v))) {
        return Err(claude_error(&ClaudeError::Other));
    }
    let stop_reason = message["stop_reason"].as_str().unwrap_or("");
    if stop_reason == "refusal" {
        return Err(failed(AppError::new("assistant.refused", format!("{name} declined to check {}.", req.what.unwrap_or("this file")))));
    }
    let text: String =
        message["content"].as_array().into_iter().flatten().filter(|b| b["type"] == "text").filter_map(|b| b["text"].as_str()).collect();
    if stop_reason == "max_tokens" {
        return Err(JsonError::truncated(!js_trim(&text).is_empty()));
    }
    Ok(text)
}

/* ----- the OpenAI-compatible call ----- */

enum Retry {
    Failure(ProviderFailure),
    /// Cut off at the output limit; whether some text of the answer came.
    Truncated(bool),
}

impl From<ProviderFailure> for Retry {
    fn from(f: ProviderFailure) -> Self {
        Self::Failure(f)
    }
}

/// What one request of a call gave.
struct Answer {
    text: String,
    finish: Option<String>,
}

/// A request sent as a stream and read to its end: the lines joined. The call can be stopped between lines, which a plain send
/// cannot be.
fn collected(client: &dyn HttpClient, req: Request, stop: &dyn Fn() -> bool) -> Result<Response, Failure> {
    let mut raw = String::new();
    let mut too_large = false;
    let status = client.stream(req, stop, &mut |line| {
        if raw.len() + line.len() >= MAX_BODY {
            too_large = true;
        } else if !too_large {
            if !raw.is_empty() {
                raw.push('\n');
            }
            raw.push_str(line);
        }
    })?;
    if too_large {
        return Err(Failure::TooLarge);
    }
    Ok(Response { status, headers: Vec::new(), body: raw.into_bytes() })
}

/// The text and the finish reason of a whole (not streamed) answer.
fn whole_answer(body: &[u8]) -> Result<Answer, ProviderFailure> {
    let value: Value = serde_json::from_slice(body).map_err(|_| ProviderFailure::Unreadable)?;
    if value.is_null() {
        return Err(ProviderFailure::Unreadable);
    }
    let choice = value.get("choices").and_then(|c| c.get(0));
    let finish = choice.and_then(|c| c.get("finish_reason")).and_then(Value::as_str).map(str::to_owned);
    let text = choice.and_then(|c| c.get("message")).and_then(|m| m.get("content")).map_or_else(String::new, content_text);
    Ok(Answer { text, finish })
}

/// One request of the call: with `stream` the answer is read as it comes (the reasoning goes to `on_thinking`), else whole.
fn post_once(call: &JsonCall<'_>, req: &JsonRequest<'_>, body: &Value, stop: &dyn Fn() -> bool) -> Result<Answer, ProviderFailure> {
    let p = call.provider;
    let bytes = serde_json::to_vec(body).map_err(|_| ProviderFailure::Unreadable)?;
    if req.on_thinking.is_none() {
        let res = request_with(
            call.client,
            p,
            "/chat/completions",
            "POST",
            Some(bytes),
            stop,
            CHAT_TIMEOUT,
            &mut |r| collected(call.client, r, stop),
            &|| false,
        )?;
        return whole_answer(&res.body);
    }
    // Streamed: the events are read as they come. Some servers ignore "stream" and answer with plain JSON: that is read whole.
    let state = RefCell::new(Streamed::default());
    let started = Cell::new(false);
    let halt = Cell::new(false);
    let stop_now = || halt.get() || stop();
    let mut on_text = |_: &str| {};
    let mut on_thinking = |t: &str| {
        if let Some(f) = req.on_thinking {
            f(t);
        }
    };
    let mut sent = request_with(
        call.client,
        p,
        "/chat/completions",
        "POST",
        Some(bytes),
        stop,
        CHAT_TIMEOUT,
        &mut |r| {
            // A new try: nothing of an earlier, failed one stays.
            *state.borrow_mut() = Streamed::default();
            started.set(false);
            let mut text = String::new();
            let status = call.client.stream(r, &stop_now, &mut |line| {
                if text.len() < MAX_BODY {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(line);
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
                        s.chunk(p, &chunk, &mut on_text, &mut on_thinking);
                        if s.failure.is_some() {
                            halt.set(true);
                        }
                    }
                }
            });
            Ok(Response { status: status?, headers: Vec::new(), body: text.into_bytes() })
        },
        &|| started.get(),
    )?;
    let mut s = state.into_inner();
    if let Some(f) = s.failure.take() {
        return Err(f);
    }
    if !started.get() {
        // Plain JSON where a stream was asked for.
        let body = std::mem::take(&mut sent.body);
        return whole_answer(&body);
    }
    Ok(Answer { text: std::mem::take(&mut s.text), finish: s.finish.take() })
}

/// `text.replace(/^\s*```(?:json)?\s*/i, '').replace(/\s*```\s*$/, '')`: some models wrap JSON in a code fence.
fn unfenced(text: &str) -> String {
    let mut t = text.trim_start_matches(is_js_space);
    if let Some(rest) = t.strip_prefix("```") {
        let rest = match rest.get(..4) {
            Some(word) if word.eq_ignore_ascii_case("json") => &rest[4..],
            _ => rest,
        };
        t = rest.trim_start_matches(is_js_space);
    }
    let end = t.trim_end_matches(is_js_space);
    match end.strip_suffix("```") {
        Some(rest) => rest.trim_end_matches(is_js_space).to_owned(),
        None => t.to_owned(),
    }
}

/// `json` of openai.ts: a strict JSON schema where the provider supports it, else plain JSON mode (with the schema in the prompt).
fn openai_json(
    call: &JsonCall<'_>,
    req: &JsonRequest<'_>,
    model: &str,
    reasoning: &Map<String, Value>,
    stop: &dyn Fn() -> bool,
) -> Result<String, Retry> {
    let streaming = req.on_thinking.is_some();
    let build = |strict: bool| -> Map<String, Value> {
        let mut body = Map::new();
        body.insert("model".into(), json!(model));
        if strict {
            body.insert(
                "response_format".into(),
                json!({ "type": "json_schema", "json_schema": { "name": "plan", "strict": true, "schema": req.schema.openai } }),
            );
            body.insert(
                "messages".into(),
                json!([{ "role": "system", "content": req.system }, { "role": "user", "content": req.context }]),
            );
        } else {
            body.insert("response_format".into(), json!({ "type": "json_object" }));
            let system = format!("{}\n\nAnswer with one JSON object only, matching this JSON schema:\n{}", req.system, req.schema.openai);
            body.insert("messages".into(), json!([{ "role": "system", "content": system }, { "role": "user", "content": req.context }]));
        }
        body.insert("max_tokens".into(), json!(MAX_TOKENS));
        if streaming {
            body.insert("stream".into(), Value::Bool(true));
        }
        body
    };
    // A strict schema where the provider supports it, else plain JSON mode. A too-high output limit is lowered first (keeping the
    // schema); only a refused schema drops it.
    let mut strict = true;
    let answer = loop {
        let base = build(strict);
        match fallbacks(call.provider, model, &base, reasoning, stop, |body| post_once(call, req, body, stop)) {
            Ok(answer) => break answer,
            Err(ProviderFailure::Status(ProviderError { status: 400 | 422, .. })) if strict && !(call.cancelled)() => strict = false,
            Err(e) => return Err(e.into()),
        }
    };
    if answer.finish.as_deref() == Some("length") {
        return Err(Retry::Truncated(!js_trim(&answer.text).is_empty()));
    }
    Ok(unfenced(&answer.text))
}

/* ----- a call with a time limit, and a job in parts ----- */

/// `withTimeLimit`: runs one call with its own time limit. `timed_out` makes the error for a call that ran out of time.
pub fn with_time_limit<T>(
    call: &JsonCall<'_>,
    timed_out: &dyn Fn() -> AppError,
    work: impl FnOnce(&dyn Fn() -> bool) -> Result<T, JsonError>,
) -> Result<T, JsonError> {
    let deadline = Instant::now() + call.limit;
    let late = || Instant::now() >= deadline;
    let stop = || (call.cancelled)() || late();
    match work(&stop) {
        Err(JsonError::Cancelled) if !(call.cancelled)() && late() => Err(failed(timed_out())),
        other => other,
    }
}

/// A job that can be answered in smaller pieces: what a part is, how it is sent and how it splits.
pub struct SplitJob<'a, P, R> {
    pub part: P,
    /// The text to send for a part.
    pub context: &'a (dyn Fn(&P) -> String + Sync),
    /// Reads the answer for a part; fails when it can't be read.
    pub parse: &'a (dyn Fn(&str, &P) -> Result<R, AppError> + Sync),
    /// The two halves of a part (in order), or none when it is too small to split.
    pub split: &'a (dyn Fn(&P) -> Option<(P, P)> + Sync),
    /// Where the part is in the file, for the message when it can't be handled ("rows 12 to 40").
    pub describe: &'a (dyn Fn(&P) -> String + Sync),
    /// Called once for each part that was answered, never for a part that was split.
    pub done: &'a (dyn Fn(&P, &R) + Sync),
    /// The error for a model call that ran out of time.
    pub timed_out: &'a (dyn Fn() -> AppError + Sync),
}

pub struct SplitResult<P, R> {
    pub answered: Vec<(P, R)>,
    pub failed: Vec<(P, JsonError)>,
}

/// Whether the text is JSON that stops half way, which is what a cut-off answer looks like.
fn cut_off(text: &str) -> bool {
    !js_trim(text).is_empty() && parse_json_answer(text, "").is_err()
}

/// `callJsonSplit`: `call_json` for one part of a file, with what to do when the answer does not fit: an answer cut off (or
/// unreadable because it was) is asked again for each half of the part, with less reasoning, down to the smallest part. The
/// number of calls and the time are limited. A part that still fails is reported with where it is; the answers of the other parts
/// are kept. Stopping ends it at once (`Err(Cancelled)`).
pub fn call_json_split<P: Clone, R>(
    call: &JsonCall<'_>,
    base: &JsonRequest<'_>,
    job: &SplitJob<'_, P, R>,
) -> Result<SplitResult<P, R>, JsonError> {
    let name = call.provider.preset().assistant_name.clone();
    let started = Instant::now();
    let calls = Cell::new(0_usize);
    let mut out = SplitResult { answered: Vec::new(), failed: Vec::new() };
    let too_long = |part: &P| {
        failed(AppError::new(
            "assistant.too_long",
            format!(
                "{name}’s answer for {} was too long to fit, even in smaller pieces. Try again, pick a model with a bigger output limit in Settings → Assistant, or split the file.",
                (job.describe)(part)
            ),
        ))
    };
    // The level of reasoning after `steps` lowerings, as one text, to tell whether lowering changes anything.
    let used = |steps: usize| {
        let (claude, other) = call.levels.at(base.model, steps);
        if call.provider.preset().id == "anthropic" {
            claude
        } else {
            other
        }
    };

    #[allow(clippy::too_many_arguments)]
    fn run<P: Clone, R>(
        call: &JsonCall<'_>,
        base: &JsonRequest<'_>,
        job: &SplitJob<'_, P, R>,
        started: Instant,
        calls: &Cell<usize>,
        out: &mut SplitResult<P, R>,
        too_long: &dyn Fn(&P) -> JsonError,
        used: &dyn Fn(usize) -> String,
        part: P,
        lower: usize,
    ) -> Result<(), JsonError> {
        if calls.get() >= MAX_CALLS || started.elapsed() > call.limit * 3 {
            out.failed.push((part.clone(), too_long(&part)));
            return Ok(());
        }
        calls.set(calls.get() + 1);
        let context = (job.context)(&part);
        let request = JsonRequest { context: &context, lower, ..*base };
        let result = with_time_limit(call, job.timed_out, |stop| call_json(call, &request, stop));
        let error = match result {
            Ok(text) => match (job.parse)(&text, &part) {
                Ok(value) => {
                    (job.done)(&part, &value);
                    out.answered.push((part, value));
                    return Ok(());
                }
                Err(e) if e.code == "assistant.bad_plan" && cut_off(&text) => JsonError::Truncated { message: e.message, answered: true },
                Err(e) => JsonError::Failed(e),
            },
            Err(JsonError::Cancelled) => return Err(JsonError::Cancelled),
            Err(e) => e,
        };
        if (call.cancelled)() {
            return Err(JsonError::Cancelled);
        }
        let JsonError::Truncated { answered, .. } = error else {
            out.failed.push((part, error));
            return Ok(());
        };
        // Only reasoning came out: the same part gets less of it before it is cut in pieces.
        if !answered && used(lower + 1) != used(lower) {
            return run(call, base, job, started, calls, out, too_long, used, part, lower + 1);
        }
        let Some((first, second)) = (job.split)(&part) else {
            out.failed.push((part.clone(), too_long(&part)));
            return Ok(());
        };
        run(call, base, job, started, calls, out, too_long, used, first, lower + 1)?;
        run(call, base, job, started, calls, out, too_long, used, second, lower + 1)
    }

    run(call, base, job, started, &calls, &mut out, &too_long, &used, job.part.clone(), 0)?;
    Ok(out)
}
