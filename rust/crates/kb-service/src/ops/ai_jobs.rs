//! Service operations: import.assist, .assistPreview, .assistStatus, .assistCancel, .pdfAssistPreview, .pdfAssist and
//! insights.run, .status, .cancel (B8; src/main/ipc.ts, src/main/assistant/{csv,pdf,insights,jobs}.ts).
//!
//! The model calls run on the job thread of the operation and never on the database worker; what needs the database (reading what
//! is sent, applying the answer) is handed to the worker in short steps (`JobCtx::with_core`). Every request body is made by
//! `kb-assistant` from data read in one step, so the previews and the requests are the same text.
//!
//! Privacy and consent, in the order they are checked: the assistant is switched on (`refuse`, first, before the input is looked
//! at); the provider is ready; the person agreed (`aiCheckConsent` / `aiInsightsConsent` for this provider, address and model and
//! this list of data, or `consent: true` in this very call, which records it; a PDF read needs `consent: true` every time); only
//! then does anything go to a provider. A PDF never goes out: only its masked text lines, from the first line with a date and an
//! amount on each page. The model never types an amount; an import the assistant changed is still committed by the person. Jobs stop
//! when the app locks and when the assistant is switched off (`Chat::ai`); the person's own Stop button ends one too.
use super::assistant::{publish_status, refuse, ServiceHttp};
use super::assistant_chat::new_id;
use crate::jobs::{JobCtx, ServiceTable};
use crate::{AppError, AppEvent, Cancel, Worker};
use kb_assistant::import_check::{
    agreed, batches, check_payload, check_preview_text, consent_target, describe_batch, merge_plans, split_batch, Batch, BATCH_GROUPS,
    INSTRUCTIONS as CSV_INSTRUCTIONS, PLAN_SCHEMA,
};
use kb_assistant::insights_run::{agreed as insights_agreed, consent_target as insights_target, TIPS_SCHEMA};
use kb_assistant::jobs::{limit, pool, Job, PARALLEL};
use kb_assistant::pdf_assist::{apply_rows_plan, describe_part, no_rows, parse_pdf_plan, system as pdf_system, PlanPart, PDF_SCHEMA};
use kb_assistant::providers::json_call::{call_json, call_json_split, with_time_limit, JsonCall, JsonError, JsonRequest, Levels, SplitJob};
use kb_assistant::providers::{active_provider, configured_gap_error, resolve_provider, ActiveProvider};
use kb_assistant::secret::key_name;
use kb_assistant::Secret;
use kb_core::assist_plan::{parse_plan, Plan};
use kb_core::import::check::{add_notes, apply_plan, check_data, flagged_rows, pdf_data, replace_grid, PdfPatch};
use kb_core::import::{preview as import_preview, update_rows, RowChange};
use kb_core::input::{optional, parse_input, Empty, Month, Uuid};
use kb_core::insight_plan::{facts_payload, insights_system, parse_suggestions, verify_suggestions, INSIGHTS_CONSENT_VERSION};
use kb_core::insights::{build_facts, dismissed_keys, insights_view, interface_language, save_insights};
use kb_core::jsstr::slice_units;
use kb_core::settings::{get_settings, update_settings};
use kb_core::Actor;
use kb_db::queries::assistant::AssistantQueries;
use kb_db::Queries;
use kb_import::rows::RowOverride;
use kb_pdf::plan::pages_of;
use kb_pdf::{part_text, prepare, preview_text, split_part, split_parts, PdfNote, PdfPart, ReadBy};
use serde::de::{self, Deserializer};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub(super) fn register(table: &mut ServiceTable) {
    table.add("import.assist", assist);
    table.add("import.assistPreview", assist_preview);
    table.add("import.assistStatus", assist_status);
    table.add("import.assistCancel", assist_cancel);
    table.add("import.pdfAssistPreview", pdf_assist_preview);
    table.add("import.pdfAssist", pdf_assist);
    table.add("insights.run", insights_run);
    table.add("insights.status", insights_status);
    table.add("insights.cancel", insights_cancel);
}

/* ----- inputs (src/shared/contract.ts) ----- */

/// `z.literal(true)`.
#[derive(Debug, Clone, Copy)]
struct True;

impl<'de> Deserialize<'de> for True {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        if bool::deserialize(d)? {
            Ok(Self)
        } else {
            Err(de::Error::custom("Invalid input: expected true"))
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SessionIn {
    session_id: Uuid,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AssistIn {
    session_id: Uuid,
    #[serde(default, deserialize_with = "optional")]
    consent: Option<True>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PdfAssistIn {
    session_id: Uuid,
    #[serde(rename = "consent")]
    _consent: True,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InsightsIn {
    month: Month,
    #[serde(default, deserialize_with = "optional")]
    consent: Option<True>,
}

/* ----- helpers ----- */

/// The provider in use with its key and the settings it was made from; the assistant must be on and the provider ready
/// (`activeProvider` and `requireConfigured`).
fn provider_now(w: &Worker, op: &str) -> Result<(Map<String, Value>, ActiveProvider), AppError> {
    let core = w.core();
    if let Some(refusal) = core.assistant_refusal(op, Actor::User, &Value::Null) {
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
    Ok((settings, provider))
}

fn emit(ctx: &JobCtx, event: Value) {
    ctx.emit(AppEvent::Other(event));
}

fn cancelled() -> AppError {
    AppError::new("assistant.cancelled", "Check stopped.")
}

/// A model call's failure as the error the person sees.
fn app_error(e: JsonError) -> AppError {
    match e {
        JsonError::Failed(a) => a,
        JsonError::Cancelled => cancelled(),
        JsonError::Truncated { message, .. } => AppError::new("assistant.failed", message),
    }
}

fn to_value<T: serde::Serialize>(v: &T) -> Result<Value, AppError> {
    let mut value = serde_json::to_value(v).map_err(|_| AppError::failed())?;
    kb_core::numbers::normalize(&mut value);
    Ok(value)
}

/// Runs `f` with a [`Cancel`] that is set as soon as the job is stopped (by the lock, the Stop button, a newer job): the network
/// calls look at it between the lines of an answer.
fn with_flag<R>(stopped: &(dyn Fn() -> bool + Sync), f: impl FnOnce(&Cancel) -> R) -> R {
    let flag = Cancel::new();
    let done = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::SeqCst) {
                if stopped() {
                    flag.cancel();
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let r = f(&flag);
        done.store(true, Ordering::SeqCst);
        r
    })
}

/// The assistant's panel shows a check while it runs (`checkActivity`): its reasoning and its notes. Display only.
struct Panel<'a> {
    ctx: &'a JobCtx,
    id: String,
    last: Mutex<Instant>,
    sections: Mutex<BTreeMap<usize, String>>,
}

impl<'a> Panel<'a> {
    fn begin(ctx: &'a JobCtx, file_name: &str) -> Self {
        let id = ctx.chat().check_begin(new_id(), file_name);
        let panel = Self { ctx, id, last: Mutex::new(Instant::now()), sections: Mutex::default() };
        panel.publish(true);
        panel
    }

    /// Sends the state to the panel now, or at most every 60 ms.
    fn publish(&self, force: bool) {
        let mut last = self.last.lock().unwrap_or_else(|e| e.into_inner());
        if force || last.elapsed() >= Duration::from_millis(60) {
            *last = Instant::now();
            let _ = publish_status(self.ctx);
        }
    }

    fn thinking(&self, part: usize, of: usize, piece: &str) {
        self.ctx.chat().check_thinking(&self.id, &mut self.sections.lock().unwrap_or_else(|e| e.into_inner()), part, of, piece);
        self.publish(false);
    }

    fn progress(&self, done: usize, total: usize) {
        self.ctx.chat().check_progress(&self.id, done, total);
        self.publish(false);
    }

    fn finish(&self, notes: &[String], counts: [usize; 4]) {
        self.ctx.chat().check_finish(&self.id, notes, counts);
        self.publish(true);
    }

    fn fail(&self, message: &str) {
        self.ctx.chat().check_fail(&self.id, message);
        self.publish(true);
    }
}

/// Runs `work` as the job of this import (`runJob`): a job already running for it is stopped first, and the import screen is told
/// when it ends, also one that was opened again while the job ran.
fn run_job(
    ctx: &JobCtx,
    session: &str,
    kind: &'static str,
    work: impl FnOnce(&Job, &(dyn Fn() -> bool + Sync)) -> Result<Value, AppError>,
) -> Result<Value, AppError> {
    let started = ctx.with_core(|w| w.now_ms())?;
    let ai = ctx.chat().ai();
    let job = ai.begin(session, kind, started);
    let cancel = ctx.cancel().clone();
    let stopped = || cancel.is_cancelled() || job.stopped();
    let result = work(&job, &stopped).map_err(|e| if stopped() { cancelled() } else { e });
    let message = result.as_ref().err().map(|e| e.message.clone());
    if ai.finish(&job, message.as_deref()) {
        let error = match &result {
            Ok(_) => Value::Null,
            Err(e) => e.to_json(),
        };
        emit(ctx, json!({ "type": "import.checkDone", "sessionId": session, "error": error }));
    }
    result
}

fn progress_event(ctx: &JobCtx, job: &Job, done: usize, total: usize, parts: usize) {
    if ctx.chat().ai().progress(job, done, total, parts) {
        emit(
            ctx,
            json!({ "type": "import.checkProgress", "sessionId": job.session(), "groupsDone": done, "groupsTotal": total, "partsTotal": parts }),
        );
    }
}

/* ----- the CSV check ----- */

/// Everything a check takes from the database before the first request.
struct CheckPlan {
    data: kb_core::import::check::CheckData,
    parts: Vec<Batch>,
    provider: ActiveProvider,
    levels: Levels,
    language: String,
}

fn make_check_plan(w: &Worker, sid: &str) -> Result<CheckPlan, AppError> {
    let core = w.core();
    let (settings, provider) = provider_now(w, "import.assist")?;
    let data = check_data(core, sid)?;
    let flagged: Vec<usize> = flagged_rows(&data.preview.rows).iter().map(|r| r.index).collect();
    let parts = batches(data.groups.len(), BATCH_GROUPS, &flagged);
    Ok(CheckPlan { data, parts, provider, levels: Levels::from_settings(&settings), language: interface_language(core)? })
}

fn assist_preview(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "import.assistPreview", Value::Null)?;
    let i: SessionIn = parse_input(input)?;
    ctx.with_core(move |w| {
        let (settings, provider) = provider_now(w, "import.assistPreview")?;
        let plan = make_check_plan(w, &i.session_id.0)?;
        let shown = check_preview_text(&plan.data, &plan.parts, &plan.language);
        Ok(json!({
            "text": shown.text,
            "approxTokens": shown.approx_tokens,
            "rows": plan.data.preview.stats.total,
            "parts": shown.parts,
            "providerName": provider.preset().assistant_name,
            "company": provider.preset().company,
            "address": provider.shown_address(),
            "model": kb_assistant::import_check::check_model(&settings, &provider),
        }))
    })?
}

fn assist(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "import.assist", Value::Null)?;
    let i: AssistIn = parse_input(input)?;
    let sid = i.session_id.0;
    let consent = i.consent.is_some();
    // Without the person's agreement for this provider, address, model and list of data it refuses (`consent: true` records it).
    ctx.with_core(move |w| -> Result<(), AppError> {
        let (settings, provider) = provider_now(w, "import.assist")?;
        if !agreed(&settings, &provider) {
            if !consent {
                return Err(AppError::new(
                    "import.consent_needed",
                    format!("Agree to send the rows of this file to {} first.", provider.preset().assistant_name),
                ));
            }
            let mut record = consent_target(&settings, &provider);
            record.insert("version".into(), json!(kb_assistant::import_check::CHECK_CONSENT_VERSION));
            record.insert("at".into(), json!(kb_session::time::iso(w.now_ms())));
            let mut patch = Map::new();
            patch.insert("aiCheckConsent".into(), Value::Object(record));
            update_settings(w.core().db()?, &patch)?;
        }
        Ok(())
    })??;
    let session = sid.clone();
    run_job(ctx, &session, "check", |job, stopped| check(ctx, job, stopped, &sid))
}

fn check(ctx: &JobCtx, job: &Job, stopped: &(dyn Fn() -> bool + Sync), sid: &str) -> Result<Value, AppError> {
    let sid_owned = sid.to_owned();
    let plan = ctx.with_core(move |w| make_check_plan(w, &sid_owned))??;
    let CheckPlan { data, parts, provider, levels, language } = plan;
    let name = provider.preset().assistant_name.clone();
    let rows = &data.preview.rows;
    if data.groups.is_empty()
        && !rows.iter().any(|r| matches!(r.status, kb_import::rows::RowStatus::Problem | kb_import::rows::RowStatus::PossibleDuplicate))
        && data.preview.mapping.is_some()
    {
        return Err(AppError::new(
            "assistant.nothing_to_check",
            format!("There is nothing for {name} to check: every row is already in Kasboek and no transactions of this account are uncategorised."),
        ));
    }
    // Shown in the assistant panel too: the reasoning as it comes, and the notes at the end.
    let panel = Panel::begin(ctx, &data.preview.file_name);
    let result = run_parts(ctx, job, stopped, sid, &data, &parts, &provider, &levels, &language, &panel);
    match &result {
        Ok(preview) => {
            let c = &preview["check"];
            let count = |key: &str| c[key].as_u64().unwrap_or(0) as usize;
            let rules = c["rules"].as_array().map_or(0, Vec::len);
            let existing = c["existing"].as_array().map_or(0, Vec::len);
            let notes: Vec<String> =
                preview["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)).collect();
            panel.finish(&notes, [count("categorised"), count("renamed"), rules, existing]);
        }
        Err(e) => panel.fail(&if stopped() { "Check stopped.".to_owned() } else { e.message.clone() }),
    }
    result
}

#[allow(clippy::too_many_arguments)]
fn run_parts(
    ctx: &JobCtx,
    job: &Job,
    stopped: &(dyn Fn() -> bool + Sync),
    sid: &str,
    data: &kb_core::import::check::CheckData,
    parts: &[Batch],
    provider: &ActiveProvider,
    levels: &Levels,
    language: &str,
    panel: &Panel<'_>,
) -> Result<Value, AppError> {
    let name = provider.preset().assistant_name.clone();
    let total = data.groups.len();
    let done = AtomicUsize::new(0);
    let progress = || {
        let d = done.load(Ordering::SeqCst);
        progress_event(ctx, job, d, total, parts.len());
        panel.progress(d, total);
    };
    progress();
    let results = with_flag(stopped, |flag| {
        let http = ServiceHttp { http: ctx.http(), cancel: flag, abort: None };
        let call = JsonCall { client: &http, provider, levels, cancelled: stopped, limit: limit() };
        pool(parts, PARALLEL, &|batch: &Batch| {
            let thinking = |t: &str| panel.thinking(batch.n, batch.of, t);
            let base = JsonRequest {
                system: CSV_INSTRUCTIONS,
                schema: &PLAN_SCHEMA,
                context: "",
                model: None,
                lower: 0,
                what: None,
                on_thinking: Some(&thinking),
            };
            let context = |b: &Batch| check_payload(data, b, language);
            let parse = |text: &str, _: &Batch| parse_plan(text, &name);
            let describe = |b: &Batch| describe_batch(b, &data.groups);
            let on_done = |b: &Batch, _: &Plan| {
                // The parts that were answered never overlap, so this only goes up.
                done.fetch_add(b.len, Ordering::SeqCst);
                progress();
            };
            let timed_out = || {
                AppError::new(
                    "assistant.timeout",
                    format!("{name} took longer than 4 minutes for part {} and was stopped. Try again, or pick a faster model for CSV checks in Settings → Assistant.", batch.n),
                )
            };
            let split = |b: &Batch| split_batch(b);
            let job = SplitJob {
                part: batch.clone(),
                context: &context,
                parse: &parse,
                split: &split,
                describe: &describe,
                done: &on_done,
                timed_out: &timed_out,
            };
            call_json_split(&call, &base, &job)
        })
    });
    if stopped() {
        return Err(cancelled());
    }
    let mut finished: Vec<(Batch, Plan)> = Vec::new();
    let mut failed: Vec<(Batch, JsonError)> = Vec::new();
    for r in results {
        let outcome = r.map_err(app_error)?;
        finished.extend(outcome.answered);
        failed.extend(outcome.failed);
    }
    if finished.is_empty() {
        return Err(app_error(failed.remove(0).1));
    }
    let mut plan = merge_plans(&finished);
    // Parts that failed are left out; what the others found is kept.
    if !failed.is_empty() {
        let too_long = failed.iter().any(|(_, e)| matches!(e, JsonError::Failed(a) if a.code == "assistant.too_long"));
        let hint = if too_long { " A model with a bigger output limit, or a smaller file, avoids this." } else { "" };
        let mut lost: Vec<usize> = Vec::new();
        for (b, _) in &failed {
            if !lost.contains(&b.n) {
                lost.push(b.n);
            }
        }
        let each: Vec<String> = failed.iter().map(|(b, _)| describe_batch(b, &data.groups)).collect();
        plan.notes.insert(
            0,
            format!(
                "{} of {} parts couldn’t be checked (part {}): {}. Run Check again to try them.{hint}",
                lost.len(),
                parts.len(),
                lost.iter().map(usize::to_string).collect::<Vec<_>>().join(", "),
                each.join("; ")
            ),
        );
    }
    let groups = data.groups.clone();
    let (sid, name) = (sid.to_owned(), name.clone());
    ctx.with_core(move |w| -> Result<Value, AppError> {
        let preview = apply_plan(w.core(), &sid, &groups, plan, &name)?;
        to_value(&preview)
    })?
}

/* ----- status and cancel ----- */

fn assist_status(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "import.assistStatus", Value::Null)?;
    let i: SessionIn = parse_input(input)?;
    match ctx.chat().ai().status(&i.session_id.0) {
        Some(state) => to_value(&state),
        None => Ok(Value::Null),
    }
}

fn assist_cancel(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "import.assistCancel", Value::Null)?;
    let i: SessionIn = parse_input(input)?;
    ctx.chat().ai().cancel(&i.session_id.0);
    Ok(json!({ "ok": true }))
}

/* ----- reading a PDF statement ----- */

fn pdf_error(e: kb_pdf::PlanError) -> AppError {
    AppError::new(e.code, e.message)
}

fn pdf_assist_preview(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "import.pdfAssistPreview", Value::Null)?;
    let i: SessionIn = parse_input(input)?;
    ctx.with_core(move |w| {
        let data = pdf_data(w.core(), &i.session_id.0)?
            .ok_or_else(|| AppError::new("assistant.pdf_not_pdf", "This import is not a PDF statement."))?;
        to_value(&preview_text(&data.lines).map_err(pdf_error)?)
    })?
}

fn pdf_assist(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "import.pdfAssist", Value::Null)?;
    let i: PdfAssistIn = parse_input(input)?;
    let sid = i.session_id.0;
    let session = sid.clone();
    run_job(ctx, &session, "pdf", |job, stopped| read_pdf(ctx, job, stopped, &sid))
}

fn read_pdf(ctx: &JobCtx, job: &Job, stopped: &(dyn Fn() -> bool + Sync), sid: &str) -> Result<Value, AppError> {
    let sid_owned = sid.to_owned();
    let (provider, levels, language, data, masked) = ctx.with_core(move |w| -> Result<_, AppError> {
        let (settings, provider) = provider_now(w, "import.pdfAssist")?;
        let data =
            pdf_data(w.core(), &sid_owned)?.ok_or_else(|| AppError::new("assistant.pdf_not_pdf", "This import is not a PDF statement."))?;
        let masked = prepare(&data.lines).map_err(pdf_error)?;
        import_preview(w.core(), &sid_owned)?;
        Ok((provider, Levels::from_settings(&settings), interface_language(w.core())?, data, masked))
    })??;
    let name = provider.preset().assistant_name.clone();
    let parts = split_parts(&masked);
    let total_pages = pages_of(&masked);
    let system = pdf_system(&language);
    // A page cut between two halves counts once, so the progress only goes up and ends at the total.
    let pages: Mutex<HashSet<usize>> = Mutex::new(HashSet::new());
    let progress = || {
        let d = pages.lock().unwrap_or_else(|e| e.into_inner()).len();
        progress_event(ctx, job, d, total_pages, parts.len());
    };
    progress();
    let results = with_flag(stopped, |flag| {
        let http = ServiceHttp { http: ctx.http(), cancel: flag, abort: None };
        let call = JsonCall { client: &http, provider: &provider, levels: &levels, cancelled: stopped, limit: limit() };
        pool(&parts, PARALLEL, &|top: &PdfPart| {
            let base = JsonRequest {
                system: &system,
                schema: &PDF_SCHEMA,
                context: "",
                model: Some(&provider.resolved.pdf_model),
                lower: 0,
                what: None,
                on_thinking: None,
            };
            let context = |p: &PdfPart| part_text(p);
            let parse = |text: &str, _: &PdfPart| parse_pdf_plan(text, &name);
            let split = |p: &PdfPart| split_part(p);
            let describe = |p: &PdfPart| describe_part(p);
            let on_done = |p: &PdfPart, _: &kb_assistant::pdf_assist::PdfPlan| {
                pages.lock().unwrap_or_else(|e| e.into_inner()).extend(p.own.iter().map(|m| m.page));
                progress();
            };
            let timed_out = || {
                AppError::new(
                    "assistant.timeout",
                    format!("{name} took longer than 4 minutes for part {} and was stopped. Try again, or pick a faster model for reading PDF statements in Settings → Assistant.", top.n),
                )
            };
            let job = SplitJob {
                part: top.clone(),
                context: &context,
                parse: &parse,
                split: &split,
                describe: &describe,
                done: &on_done,
                timed_out: &timed_out,
            };
            call_json_split(&call, &base, &job)
        })
    });
    if stopped() {
        return Err(cancelled());
    }
    let mut finished: Vec<(PdfPart, kb_assistant::pdf_assist::PdfPlan)> = Vec::new();
    let mut failed: Vec<(PdfPart, JsonError)> = Vec::new();
    for r in results {
        let outcome = r.map_err(app_error)?;
        finished.extend(outcome.answered);
        failed.extend(outcome.failed);
    }
    if finished.is_empty() {
        return Err(app_error(failed.remove(0).1));
    }
    let total_parts = parts.len();
    let sid_owned = sid.to_owned();
    ctx.with_core(move |w| -> Result<Value, AppError> {
        let core = w.core();
        let account_id = import_preview(core, &sid_owned)?.account_id;
        let iban = core.db()?.account_get(account_id)?.and_then(|a| a.iban);
        let plan_parts: Vec<PlanPart> = finished.iter().map(|(p, plan)| PlanPart { own: p.own.clone(), plan: plan.clone() }).collect();
        let outcome = apply_rows_plan(&data.lines, &plan_parts, &data.period, iban.as_deref());
        if outcome.accepted == 0 {
            return Err(no_rows(&name));
        }
        // The balances Kasboek read from the statement itself come first.
        let balances = kb_pdf::statement::StatementBalances {
            opening: data.balances.opening.or(outcome.balances.opening),
            closing: data.balances.closing.or(outcome.balances.closing),
        };
        let notes_of_file: Vec<PdfNote> = data.notes.iter().filter(|n| !matches!(n, PdfNote::NoTable { .. })).cloned().collect();
        replace_grid(
            core,
            &sid_owned,
            outcome.grid,
            Some(outcome.mapping),
            Some(PdfPatch { read_by: ReadBy::Assistant, balances, period: data.period.clone(), notes: notes_of_file }),
        )?;
        if !outcome.rejected.is_empty() {
            let changes = outcome
                .rejected
                .iter()
                .map(|r| RowChange {
                    index: r.row,
                    change: RowOverride { note: Some(Some(slice_units(&r.reason, 200).to_owned())), ..RowOverride::default() },
                })
                .collect();
            update_rows(core, &sid_owned, changes)?;
        }
        let mut notes: Vec<String> = Vec::new();
        if !failed.is_empty() {
            let mut lost: Vec<usize> = Vec::new();
            for (p, _) in &failed {
                if !lost.contains(&p.n) {
                    lost.push(p.n);
                }
            }
            let hint = if failed.iter().any(|(_, e)| matches!(e, JsonError::Failed(a) if a.code == "assistant.too_long")) {
                " A model with a bigger output limit avoids this."
            } else {
                ""
            };
            notes.push(format!(
                "{} of {} parts couldn’t be read (part {}); the transactions in {} are missing. Read again to try them.{hint}",
                lost.len(),
                total_parts,
                lost.iter().map(usize::to_string).collect::<Vec<_>>().join(", "),
                failed.iter().map(|(p, _)| describe_part(p)).collect::<Vec<_>>().join(", ")
            ));
        }
        let n = outcome.rejected.len();
        if n > 0 {
            notes.push(format!(
                "{n} row{} couldn’t be matched to the statement’s text and {} shown as problems: fix or skip {}.",
                if n == 1 { "" } else { "s" },
                if n == 1 { "is" } else { "are" },
                if n == 1 { "it" } else { "them" }
            ));
        }
        let mut model_notes: Vec<String> = Vec::new();
        for note in finished.iter().flat_map(|(_, plan)| &plan.notes) {
            if !model_notes.contains(note) {
                model_notes.push(note.clone());
            }
        }
        notes.extend(model_notes.into_iter().take(5));
        add_notes(core, &sid_owned, notes)?;
        to_value(&import_preview(core, &sid_owned)?)
    })?
}

/* ----- the tips on the Overview ----- */

/// What a run of tips takes from the database before the first request.
enum Prepared {
    /// Nothing to write about: no request, so nothing to agree to.
    Nothing(Value),
    Run(Box<TipsRun>),
}

struct TipsRun {
    provider: ActiveProvider,
    levels: Levels,
    language: String,
    facts: Vec<kb_core::insights::InsightFact>,
    context: String,
    today: String,
    started: String,
}

fn insights_run(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "insights.run", Value::Null)?;
    let i: InsightsIn = parse_input(input)?;
    let month = i.month.0;
    let consent = i.consent.is_some();
    let ai = ctx.chat().ai();
    let busy = || AppError::new("insights.busy", "Tips are already being written.");
    if ai.insights_busy() {
        return Err(busy());
    }
    let m = month.clone();
    let prepared = ctx.with_core(move |w| -> Result<Prepared, AppError> {
        let core = w.core();
        let today = core.today();
        let (settings, provider) = provider_now(w, "insights.run")?;
        let language = interface_language(core)?;
        let facts = build_facts(core, &m, &today)?;
        if facts.is_empty() {
            return Ok(Prepared::Nothing(insights_view(core, &m, Some(&language), &today)?));
        }
        if !insights_agreed(&settings, &provider) {
            if !consent {
                return Err(AppError::new(
                    "insights.consent_needed",
                    format!("Agree to send the summary to {} first.", provider.preset().assistant_name),
                ));
            }
            let mut record = insights_target(&provider);
            record.insert("version".into(), json!(INSIGHTS_CONSENT_VERSION));
            record.insert("at".into(), json!(kb_session::time::iso(w.now_ms())));
            let mut patch = Map::new();
            patch.insert("aiInsightsConsent".into(), Value::Object(record));
            update_settings(core.db()?, &patch)?;
        }
        let currency = settings.get("currency").and_then(Value::as_str).unwrap_or("").to_owned();
        let context = facts_payload(&facts, &currency, &m, &today).0;
        Ok(Prepared::Run(Box::new(TipsRun {
            levels: Levels::from_settings(&settings),
            provider,
            language,
            facts,
            context,
            today,
            started: kb_session::time::iso(w.now_ms()),
        })))
    })??;
    let TipsRun { provider, levels, language, facts, context, today, started } = match prepared {
        Prepared::Run(run) => *run,
        Prepared::Nothing(view) => return Ok(view),
    };
    let Some(job) = ai.begin_insights(&month, started) else { return Err(busy()) };
    let cancel = ctx.cancel().clone();
    let stopped = || cancel.is_cancelled() || job.stopped();
    let result = write_tips(ctx, &stopped, &month, &provider, &levels, &language, &facts, &context, &today);
    ai.end_insights(&job);
    // However it ended, so a card that was left and came back stops showing it as running.
    ctx.emit(AppEvent::InsightsUpdated { month });
    result.map_err(|e| if stopped() { AppError::new("insights.cancelled", "Stopped.") } else { e })
}

#[allow(clippy::too_many_arguments)]
fn write_tips(
    ctx: &JobCtx,
    stopped: &(dyn Fn() -> bool + Sync),
    month: &str,
    provider: &ActiveProvider,
    levels: &Levels,
    language: &str,
    facts: &[kb_core::insights::InsightFact],
    context: &str,
    today: &str,
) -> Result<Value, AppError> {
    let name = provider.preset().assistant_name.clone();
    let system = insights_system(language);
    let timed_out = || {
        AppError::new(
            "assistant.timeout",
            format!("{name} took longer than 4 minutes and was stopped. Try again, or choose another model."),
        )
    };
    let answer = with_flag(stopped, |flag| {
        let http = ServiceHttp { http: ctx.http(), cancel: flag, abort: None };
        let call = JsonCall { client: &http, provider, levels, cancelled: stopped, limit: limit() };
        let ask = |lower: usize| {
            let request = JsonRequest {
                system: &system,
                schema: &TIPS_SCHEMA,
                context,
                model: Some(&provider.resolved.insights_model),
                lower,
                what: Some("these tips"),
                on_thinking: None,
            };
            with_time_limit(&call, &timed_out, |stop| call_json(&call, &request, stop))
        };
        match ask(0) {
            Err(JsonError::Truncated { .. }) if !stopped() => {
                // Cut off: once more with less reasoning, which is what usually used the room up.
                ask(1).map_err(|e| match e {
                    JsonError::Truncated { .. } => JsonError::Failed(AppError::new(
                        "insights.too_long",
                        format!("{name}’s answer was too long to fit. Try again, or choose a model with a bigger output limit in Settings → Assistant."),
                    )),
                    other => other,
                })
            }
            other => other,
        }
    })
    .map_err(app_error)?;
    let tips = parse_suggestions(&answer, &name)?;
    let (provider_id, model) = (provider.preset().id.clone(), provider.resolved.insights_model.clone());
    let (month, language, today) = (month.to_owned(), language.to_owned(), today.to_owned());
    let facts = facts.to_vec();
    // Stopped (also by the app locking) while the answer came in: the database may be closed, so write nothing.
    if stopped() {
        return Err(AppError::new("insights.cancelled", "Stopped."));
    }
    ctx.with_core(move |w| -> Result<Value, AppError> {
        let core = w.core();
        let dismissed = dismissed_keys(core.db()?)?;
        let (kept, _rejected) = verify_suggestions(&tips, &facts, &dismissed, &name)?;
        let created = kb_session::time::iso(w.now_ms());
        let stored: Vec<Value> = kept.iter().map(|s| s.to_json()).collect();
        save_insights(core.db()?, &month, (&provider_id, &model, &language), &facts, &stored, &created)?;
        insights_view(core, &month, Some(&language), &today)
    })?
}

fn insights_status(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "insights.status", Value::Null)?;
    let _: Empty = parse_input(input)?;
    let (running, month, started_at) = ctx.chat().ai().insights_status();
    Ok(json!({ "running": running, "month": month, "startedAt": started_at }))
}

fn insights_cancel(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    refuse(ctx, "insights.cancel", Value::Null)?;
    let _: Empty = parse_input(input)?;
    ctx.chat().ai().cancel_insights();
    Ok(json!({ "ok": true }))
}
