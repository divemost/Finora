//! The assistant's check of an open import (batch B8): what the last check changed (so each part can be undone) and what it
//! proposes outside the import, the notes of the session, the table a PDF read by the assistant puts in, and how a plan the
//! model returned is applied. In the TypeScript this is `CheckState`, `snapshot`, `applyCheckProposals`, `undoCheck` and
//! `replaceGrid` of src/core/import.ts and `applyPlan` / `checkRules` of src/main/assistant/csv.ts.
//!
//! The model never writes anything itself: a plan is read and validated (`assist_plan.rs`), then applied through the same
//! functions a manual change goes through (`remap`, `update_rows`), so every check of the person's own edits holds for it too.
//! The header row cannot be moved above the one found on opening (`remap` with the source `assistant`), and the model's
//! amounts are only used for a row it corrects, as a whole number of cents.
use super::{
    detect_layout, detect_mapping, parse_mapping, preview, preview_session, raw_window, remap, update_rows, ImportPreview, RawWindow,
    RowChange, MAX_ROWS,
};
use crate::assist_plan::{row_group_key, row_groups, ExistingTx, FixAction, Plan, RowGroup, MAX_GROUPS};
use crate::core::Core;
use crate::error::{AppError, AppResult};
use crate::finance::{require_category, rule_matches, RuleText};
use crate::jsstr::{collapse_spaces, js_trim, slice_units, utf16_len};
use crate::rules::{create_rule, list_rules};
use kb_db::Store;
use kb_import::csv::mapping::Mapping;
use kb_import::rows::{CategorySource, Decision, ImportRow, RowOverride, RowStatus};
use kb_pdf::{PdfNote, PdfSessionData, ReadBy};
use serde::Serialize;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};

/// A rule the check suggests, checked against this file and what is already in Kasboek.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposedRule {
    pub id: i64,
    pub field: String,
    #[serde(rename = "match")]
    pub match_kind: String,
    pub pattern: String,
    pub category_id: i64,
    pub category_name: String,
    /// Rows of this import it categorises.
    pub rows_here: usize,
    /// Uncategorised transactions already in Kasboek it would categorise.
    pub existing: usize,
}

/// Transactions already in Kasboek without a category that the check would categorise.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProposedCategorisation {
    pub id: i64,
    pub label: String,
    pub category_id: i64,
    pub category_name: String,
    pub count: usize,
    pub total_cents: i64,
}

/// What "Apply selected" already saved.
#[derive(Debug, Clone, Serialize)]
pub struct Applied {
    pub rules: usize,
    pub categorised: u64,
}

/// What the check says about itself (`CheckSummary` without the counts of the parts, which are the parts' lengths).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckSummary {
    /// Who checked it (the assistant's name).
    pub by: String,
    pub already_imported: usize,
    pub total: usize,
    pub mapping_changed: bool,
    pub rules: Vec<ProposedRule>,
    pub existing: Vec<ProposedCategorisation>,
    /// Suggestions that were dropped, and why.
    pub dropped: Vec<String>,
    pub applied: Option<Applied>,
}

/// The overrides and the mapping from before the check.
#[derive(Debug, Clone)]
pub struct Before {
    pub overrides: HashMap<usize, RowOverride>,
    pub mapping: Option<Mapping>,
    pub mapping_source: &'static str,
}

/// The rows each part of the check changed.
#[derive(Debug, Clone, Default)]
pub struct Parts {
    pub categories: Vec<usize>,
    pub names: Vec<usize>,
    pub fixes: Vec<usize>,
}

/// What the last Check changed (so each part can be undone) and what it proposes outside the import.
#[derive(Debug, Clone)]
pub struct CheckState {
    pub summary: CheckSummary,
    pub before: Before,
    pub parts: Parts,
    /// Proposed categorisations of transactions already in Kasboek: transaction ids per proposal id.
    pub existing_ids: HashMap<i64, Vec<i64>>,
}

impl CheckState {
    /// The summary as the preview shows it: with the number of rows each part changed.
    pub fn summary_json(&self) -> Value {
        let mut v = serde_json::to_value(&self.summary).unwrap_or(Value::Null);
        if let Value::Object(o) = &mut v {
            o.insert("categorised".into(), json!(self.parts.categories.len()));
            o.insert("renamed".into(), json!(self.parts.names.len()));
            o.insert("fixed".into(), json!(self.parts.fixes.len()));
        }
        v
    }

    /// Every row a part of the check changed.
    pub fn changed_rows(&self) -> HashSet<usize> {
        self.parts.categories.iter().chain(&self.parts.names).chain(&self.parts.fixes).copied().collect()
    }
}

/* ----- the session as the check reads it ----- */

/// Remembers the state before a check, so its changes can be undone. Call before changing anything.
pub fn snapshot<S: Store>(core: &Core<S>, id: &str) -> AppResult<Before> {
    let mut state = core.import.borrow_mut();
    let s = state.find(id)?;
    Ok(Before { overrides: s.overrides.clone(), mapping: s.mapping.clone(), mapping_source: s.mapping_source })
}

pub fn get_check<S: Store>(core: &Core<S>, id: &str) -> AppResult<Option<CheckState>> {
    Ok(core.import.borrow_mut().find(id)?.check.clone())
}

pub fn set_check<S: Store>(core: &Core<S>, id: &str, check: Option<CheckState>) -> AppResult<()> {
    core.import.borrow_mut().find(id)?.check = check;
    Ok(())
}

pub fn add_notes<S: Store>(core: &Core<S>, id: &str, notes: Vec<String>) -> AppResult<()> {
    core.import.borrow_mut().find(id)?.notes = notes;
    Ok(())
}

/// `csv`, `pdf` or `xml`.
pub fn session_kind<S: Store>(core: &Core<S>, id: &str) -> AppResult<&'static str> {
    Ok(core.import.borrow_mut().find(id)?.kind.as_str())
}

/// What an open PDF session holds (the lines and what the statement says about itself); `None` for any other file.
pub fn pdf_data<S: Store>(core: &Core<S>, id: &str) -> AppResult<Option<PdfSessionData>> {
    Ok(core.import.borrow_mut().find(id)?.pdf.clone())
}

/// What the check reads of a row apart from the row: the bank's own text.
pub struct BankText {
    pub counterparty_name: Option<String>,
    pub description: String,
    pub counterparty_iban: Option<String>,
}

/// The rows with the bank's own text next to them (for checking rules against future imports).
pub fn rows_with_bank_text<S: Store>(core: &Core<S>, id: &str) -> AppResult<Vec<(ImportRow, BankText)>> {
    let mut state = core.import.borrow_mut();
    let s = state.find(id)?;
    let built = super::build(core.db()?, s)?;
    Ok(built
        .into_iter()
        .map(|b| {
            let raw = BankText {
                counterparty_name: b.raw.counterparty_name,
                description: b.raw.description,
                counterparty_iban: b.raw.counterparty_iban,
            };
            (b.row, raw)
        })
        .collect())
}

/// What a PDF read again changes in the statement's own data.
pub struct PdfPatch {
    pub read_by: ReadBy,
    pub balances: kb_pdf::statement::StatementBalances,
    pub period: kb_pdf::statement::StatementPeriod,
    pub notes: Vec<PdfNote>,
}

/// Puts a new table in an open session (a PDF read again): the changes made to the old rows and the last check no longer
/// apply. A mapping is detected when none is given; `pdf` updates what the statement says about itself.
pub fn replace_grid<S: Store>(
    core: &Core<S>,
    id: &str,
    grid: Vec<Vec<String>>,
    mapping: Option<Mapping>,
    pdf: Option<PdfPatch>,
) -> AppResult<ImportPreview> {
    let store = core.db()?;
    let mut state = core.import.borrow_mut();
    let s = state.find(id)?;
    if grid.len() > MAX_ROWS {
        return Err(AppError::new("import.too_many", "This file has more than 50,000 rows."));
    }
    let (next, source) = match mapping {
        Some(m) => (Some(m), "detected"),
        None => detect_mapping(store, &grid, s.kind, s.mapping.as_ref().map_or(',', |m| m.delimiter))?,
    };
    let header_row = next.as_ref().map_or(0, |m| m.header_row);
    s.layout = detect_layout(grid.get(header_row).map_or(&[][..], Vec::as_slice));
    s.rows = grid;
    s.mapping = next;
    s.mapping_source = source;
    s.header_floor = header_row;
    s.overrides = HashMap::new();
    s.notes = Vec::new();
    s.check = None;
    if let (Some(data), Some(patch)) = (s.pdf.as_mut(), pdf) {
        data.read_by = patch.read_by;
        data.balances = patch.balances;
        data.period = patch.period;
        data.notes = patch.notes;
    }
    preview_session(store, s)
}

/* ----- applying and undoing a check ----- */

/// Applies the Check proposals the person ticked: categorises transactions already in Kasboek and creates rules (which also
/// categorise uncategorised transactions and this import's rows).
pub fn apply_check<S: Store>(core: &Core<S>, id: &str, pick_rules: &[i64], pick_existing: &[i64]) -> AppResult<Value> {
    let store = core.db()?;
    let (existing, new_rules, ids) = {
        let mut state = core.import.borrow_mut();
        let c = state
            .find(id)?
            .check
            .as_ref()
            .ok_or_else(|| AppError::new("import.no_check", "There is nothing to apply: check the file first."))?;
        (c.summary.existing.clone(), c.summary.rules.clone(), c.existing_ids.clone())
    };
    let mut rules = 0_usize;
    let mut categorised = 0_u64;
    let mut skipped = 0_u64;
    store.transaction(|store| -> AppResult<()> {
        for p in existing.iter().filter(|e| pick_existing.contains(&e.id)) {
            let ids = ids.get(&p.id).map(Vec::as_slice).unwrap_or_default();
            // Only those still without a category: one set since the check (by hand, a rule or the assistant) is left as it is.
            if !ids.is_empty() {
                require_category(store, Some(p.category_id))?;
                let mut n = 0;
                for tx in ids {
                    n += store.tx_set_category(*tx, Some(p.category_id), true)?;
                }
                categorised += n;
                skipped += ids.len() as u64 - n;
            }
        }
        for r in new_rules.iter().filter(|x| pick_rules.contains(&x.id)) {
            match create_rule(store, &r.field, &r.pattern, &r.match_kind, r.category_id, true) {
                Ok(done) => {
                    categorised += done.applied;
                    rules += 1;
                }
                // A rule for this text was made in the meantime: nothing to add.
                Err(e) if e.code == "rules.duplicate" => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    })?;
    {
        let mut state = core.import.borrow_mut();
        if let Some(c) = state.find(id)?.check.as_mut() {
            let (prev_rules, prev_categorised) = c.summary.applied.as_ref().map_or((0, 0), |a| (a.rules, a.categorised));
            c.summary.rules.retain(|x| !pick_rules.contains(&x.id));
            c.summary.existing.retain(|x| !pick_existing.contains(&x.id));
            c.summary.applied = Some(Applied { rules: prev_rules + rules, categorised: prev_categorised + categorised });
        }
    }
    Ok(
        json!({ "preview": serde_json::to_value(preview(core, id)?).map_err(|_| AppError::failed())?, "rules": rules, "categorised": categorised, "skipped": skipped }),
    )
}

/// Which part of a check to undo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoPart {
    Categories,
    Names,
    Fixes,
    All,
}

/// Undoes one part of the last check (or all of it), putting back what the rows had before.
pub fn undo_check<S: Store>(core: &Core<S>, id: &str, part: UndoPart) -> AppResult<ImportPreview> {
    {
        let mut state = core.import.borrow_mut();
        let s = state.find(id)?;
        let Some(c) = s.check.as_mut() else {
            drop(state);
            return preview(core, id);
        };
        if part == UndoPart::All {
            let before = c.before.clone();
            s.overrides = before.overrides;
            s.mapping = before.mapping;
            s.mapping_source = before.mapping_source;
            s.check = None;
            s.notes = Vec::new();
        } else {
            let rows = match part {
                UndoPart::Categories => std::mem::take(&mut c.parts.categories),
                UndoPart::Names => std::mem::take(&mut c.parts.names),
                _ => std::mem::take(&mut c.parts.fixes),
            };
            for index in rows {
                let was = c.before.overrides.get(&index).cloned().unwrap_or_default();
                let now = s.overrides.entry(index).or_default();
                match part {
                    UndoPart::Categories => {
                        now.category_id = was.category_id;
                        now.category_source = was.category_source;
                    }
                    UndoPart::Names => {
                        now.counterparty_name = was.counterparty_name;
                        now.description = was.description;
                    }
                    _ => {
                        now.decided = was.decided;
                        now.booking_date = was.booking_date;
                        now.amount_cents = was.amount_cents;
                        now.description = was.description;
                        now.note = was.note;
                    }
                }
            }
        }
    }
    preview(core, id)
}

/* ----- what the check sends ----- */

/// An account as the check describes it to the model.
pub struct AccountFacts {
    pub name: String,
    pub currency: String,
    pub bank: Option<String>,
    pub kind: String,
}

/// A rule as the check lists it.
pub struct RuleFacts {
    pub field: String,
    pub match_kind: String,
    pub pattern: String,
    pub category_id: i64,
}

/// Everything the text of a check's requests is made from, read once so that the requests can be made without the database
/// (the model calls run on a thread of their own). The preview is the one the assistant may see: nothing from above the header
/// row found on opening.
pub struct CheckData {
    pub preview: ImportPreview,
    /// The header row and the first 25 rows, raw.
    pub raw: RawWindow,
    /// The raw cells of every row the check may flag, by row index (rows hidden from the assistant have none).
    pub cells: HashMap<usize, Vec<String>>,
    pub groups: Vec<RowGroup>,
    /// Every category by id, archived ones too.
    pub category_names: HashMap<i64, String>,
    /// The categories in use, by kind and name.
    pub categories: Vec<(i64, String, String)>,
    pub account: AccountFacts,
    /// What the assistant remembers (empty when remembering is off).
    pub memory: Vec<String>,
    pub rules: Vec<RuleFacts>,
}

/// Flagged rows sent for fixes at most (spread over the file).
pub const MAX_FLAGGED: usize = 150;

/// At most `n` items spread over the whole list rather than only the first ones.
fn spread<T>(items: Vec<T>, n: usize) -> Vec<T> {
    if items.len() <= n {
        return items;
    }
    let len = items.len();
    let mut keep: Vec<Option<T>> = items.into_iter().map(Some).collect();
    (0..n).filter_map(|i| keep[i * len / n].take()).collect()
}

/// The rows the app couldn't read or isn't sure of; exact duplicates are already in Kasboek and not sent again.
pub fn flagged_rows(rows: &[ImportRow]) -> Vec<&ImportRow> {
    let flagged: Vec<&ImportRow> = rows.iter().filter(|r| r.status != RowStatus::Ready && r.status != RowStatus::Duplicate).collect();
    spread(flagged, MAX_FLAGGED)
}

fn existing_of<S: Store>(store: &S, account_id: i64) -> AppResult<Vec<ExistingTx>> {
    Ok(store
        .assist_uncategorised(account_id)?
        .into_iter()
        .map(|r| ExistingTx {
            id: r.id,
            booking_date: r.booking_date,
            amount_cents: r.amount_cents,
            counterparty_name: r.counterparty_name,
            description: r.description,
            bank_counterparty: r.bank_counterparty,
            bank_description: r.bank_description,
            counterparty_iban: r.counterparty_iban,
            communication: r.communication,
        })
        .collect())
}

/// Reads what a check of this import sends, as far as it is the database's and the session's.
pub fn check_data<S: Store>(core: &Core<S>, id: &str) -> AppResult<CheckData> {
    let store = core.db()?;
    let preview = preview(core, id)?.assistant_view();
    let raw = raw_window(core, id, 0, 25)?;
    let mut cells = HashMap::new();
    for r in flagged_rows(&preview.rows) {
        if let Some(row) = raw_window(core, id, r.index, 1)?.rows.into_iter().find(|x| x.index == r.index) {
            cells.insert(r.index, row.cells);
        }
    }
    let groups: Vec<RowGroup> = row_groups(&preview.rows, &existing_of(store, preview.account_id)?).into_iter().take(MAX_GROUPS).collect();
    let all = store.categories_all()?;
    let category_names = all.iter().map(|c| (c.id, c.name.clone())).collect();
    let mut categories: Vec<(i64, String, String)> =
        all.iter().filter(|c| !c.archived).map(|c| (c.id, c.name.clone(), c.kind.clone())).collect();
    categories.sort_by(|a, b| (&a.2, &a.1).cmp(&(&b.2, &b.1)));
    let account = store.account_get(preview.account_id)?.ok_or_else(AppError::failed)?;
    let memory = crate::memory::memory_state(store)?;
    let memory = if memory["enabled"].as_bool().unwrap_or(false) {
        memory["items"]
            .as_array()
            .map(|items| items.iter().filter_map(|m| m["text"].as_str().map(str::to_owned)).collect())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let rules = list_rules(store)?
        .into_iter()
        .map(|r| RuleFacts { field: r.field, match_kind: r.match_kind, pattern: r.pattern, category_id: r.category_id })
        .collect();
    Ok(CheckData {
        preview,
        raw,
        cells,
        groups,
        category_names,
        categories,
        account: AccountFacts { name: account.name, currency: account.currency, bank: Some(account.bank), kind: account.kind },
        memory,
        rules,
    })
}

/* ----- applying a plan ----- */

/// `/^\d{4}-\d{2}-\d{2}$/` and a date `Date.parse` reads: month 1 to 12 and day 1 to 31 (V8 does not look at the month's length).
fn parsable_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' || !b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit()) {
        return false;
    }
    let num = |from: usize, to: usize| s[from..to].parse::<u32>().unwrap_or(0);
    (1..=12).contains(&num(5, 7)) && (1..=31).contains(&num(8, 10))
}

/// `Number.isSafeInteger`.
fn safe_amount(n: i64) -> bool {
    n != 0 && n.unsigned_abs() <= 9_007_199_254_740_991
}

/// A mapping as the model gave it, with the delimiter of the file and without the columns it set to null.
fn candidate(plan: &Value, delimiter: &str) -> Value {
    let mut out = Map::new();
    if let Value::Object(o) = plan {
        for (k, v) in o {
            if k == "columns" {
                let columns: Map<String, Value> = v
                    .as_object()
                    .map(|c| c.iter().filter(|(_, x)| !x.is_null()).map(|(k, x)| (k.clone(), x.clone())).collect())
                    .unwrap_or_default();
                // The delimiter goes in before the columns, as the object is written in the TypeScript.
                out.insert("delimiter".into(), Value::from(delimiter));
                out.insert("columns".into(), Value::Object(columns));
            } else {
                out.insert(k.clone(), v.clone());
            }
        }
    }
    out.entry("delimiter").or_insert_with(|| Value::from(delimiter));
    Value::Object(out)
}

/// Applies a plan: the columns (only when they read at least as many rows), the fixes, the categories, names and descriptions
/// per group, and the rules and categorisations it proposes, each checked first. `groups` are the groups as the model saw
/// them. Returns the preview.
pub fn apply_plan<S: Store>(core: &Core<S>, id: &str, groups: &[RowGroup], mut plan: Plan, name: &str) -> AppResult<ImportPreview> {
    let store = core.db()?;
    let preview0 = preview(core, id)?;
    let mut notes: Vec<String> = plan.notes.iter().take(6).cloned().collect();
    let mut dropped: Vec<String> = Vec::new();
    // Checked before: Undo goes back to how the rows were before the first check.
    let earlier = get_check(core, id)?;
    let before = match &earlier {
        Some(e) => e.before.clone(),
        None => snapshot(core, id)?,
    };
    let mut current = preview0.clone();
    let mut mapping_changed = false;
    // The columns of an XML statement are the app's own and its signs come from the file: a column plan is ignored.
    if session_kind(core, id)? == "xml" {
        plan.mapping = None;
    }
    if let (Some(proposed), Some(own)) = (&plan.mapping, &preview0.mapping) {
        let parsed = parse_mapping(candidate(proposed, &own.delimiter.to_string()));
        let tried = (|| -> AppResult<()> {
            let parsed = parsed.ok_or_else(|| AppError::new("import.bad_mapping", "invalid"))?;
            let next = remap(core, id, parsed.clone(), "assistant")?;
            // Keep the new mapping only if it doesn't make things worse.
            if next.stats.ready + next.stats.duplicates < preview0.stats.ready + preview0.stats.duplicates {
                current = remap(core, id, own.clone(), preview0.mapping_source)?.clone();
                notes.push(format!("{name} suggested different columns, but they read fewer rows, so the detected columns were kept."));
            } else {
                mapping_changed = serde_json::to_value(&parsed).ok() != serde_json::to_value(&preview0.mapping).ok();
                current = next.clone();
            }
            Ok(())
        })();
        if tried.is_err() {
            notes.push(format!("{name}’s column suggestion didn’t fit this file, so the detected columns were kept."));
        }
    } else if let (Some(proposed), None) = (&plan.mapping, &preview0.mapping) {
        if let Some(parsed) = parse_mapping(candidate(proposed, ";")) {
            match remap(core, id, parsed, "assistant") {
                Ok(next) => {
                    current = next.clone();
                    mapping_changed = true;
                }
                Err(_) => notes.push(format!("{name}’s column suggestion didn’t fit this file.")),
            }
        }
    }

    let by_index: HashMap<usize, &ImportRow> = current.rows.iter().map(|r| (r.index, r)).collect();
    let valid_cats: HashMap<i64, String> = store.categories_all()?.into_iter().map(|c| (c.id, c.name)).collect();
    let mut changes: Vec<RowChange> = Vec::new();
    let mut parts = Parts::default();
    for f in &plan.fixes {
        let Some(row) = usize::try_from(f.index).ok().and_then(|i| by_index.get(&i)) else { continue };
        let index = row.index;
        let note = slice_units(&f.reason, 200).to_owned();
        match f.action {
            FixAction::Skip => changes.push(RowChange {
                index,
                change: RowOverride { decided: Some(Some(Decision::Skip)), note: Some(Some(note)), ..RowOverride::default() },
            }),
            FixAction::Include => {
                if row.status == RowStatus::Problem {
                    continue;
                }
                changes.push(RowChange {
                    index,
                    change: RowOverride { decided: Some(Some(Decision::Include)), note: Some(Some(note)), ..RowOverride::default() },
                });
            }
            FixAction::Fix => {
                let mut c = RowOverride { note: Some(Some(note)), ..RowOverride::default() };
                let mut set = false;
                if let Some(date) = f.booking_date.as_deref().filter(|d| parsable_date(d)) {
                    c.booking_date = Some(date.to_owned());
                    set = true;
                }
                if let Some(cents) = f.amount_cents.filter(|n| safe_amount(*n)) {
                    c.amount_cents = Some(cents);
                    set = true;
                }
                if let Some(text) = f.description.as_deref().map(js_trim).filter(|t| !t.is_empty()) {
                    c.description = Some(slice_units(text, 300).to_owned());
                    set = true;
                }
                if !set {
                    continue;
                }
                changes.push(RowChange { index, change: c });
            }
        }
        parts.fixes.push(index);
    }

    // Groups as the model saw them; after a column change rows are matched by their text again.
    let mut by_key: HashMap<&str, &crate::assist_plan::GroupPart> = HashMap::new();
    for g in &plan.groups {
        if let Some(group) = usize::try_from(g.group).ok().and_then(|i| groups.get(i)) {
            by_key.insert(&group.key, g);
        }
    }
    let fixed: HashSet<usize> = parts.fixes.iter().copied().collect();
    for r in &current.rows {
        if r.status != RowStatus::Ready || fixed.contains(&r.index) {
            continue;
        }
        let Some(g) = by_key.get(row_group_key(r).as_str()) else { continue };
        let mut c = RowOverride::default();
        let mut keys = 0;
        if r.category_id.is_none() {
            if let Some(cat) = g.category_id.filter(|c| valid_cats.contains_key(c)) {
                c.category_id = Some(Some(cat));
                c.category_source = Some(CategorySource::Assistant);
                parts.categories.push(r.index);
                keys += 2;
            }
        }
        let new_name = g.name.as_deref().map(|n| slice_units(js_trim(n), 120)).filter(|n| !n.is_empty());
        let new_description = g.description.as_deref().map(|n| slice_units(js_trim(n), 300)).filter(|n| !n.is_empty());
        let mut named = false;
        if let Some(n) = new_name.filter(|n| Some(*n) != r.counterparty_name.as_deref()) {
            c.counterparty_name = Some(Some(n.to_owned()));
            named = true;
            keys += 1;
        }
        if let Some(d) = new_description.filter(|d| *d != r.description) {
            c.description = Some(d.to_owned());
            named = true;
            keys += 1;
        }
        if named {
            parts.names.push(r.index);
        }
        if keys > 0 {
            changes.push(RowChange { index: r.index, change: c });
        }
    }
    if !changes.is_empty() {
        current = update_rows(core, id, changes)?.clone();
    }

    // Transactions already in Kasboek: proposals only, applied when the person accepts them.
    let mut existing: Vec<ProposedCategorisation> = Vec::new();
    let mut existing_ids: HashMap<i64, Vec<i64>> = HashMap::new();
    for g in &plan.groups {
        let Some(group) = usize::try_from(g.group).ok().and_then(|i| groups.get(i)) else { continue };
        let Some(cat) = g.category_id.filter(|c| valid_cats.contains_key(c)) else { continue };
        if group.existing.is_empty() {
            continue;
        }
        let pid = existing.len() as i64 + 1;
        let label = g
            .name
            .as_deref()
            .map(js_trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .or_else(|| group.example.counterparty_name.clone().filter(|n| !n.is_empty()))
            .unwrap_or_else(|| slice_units(&group.example.description, 60).to_owned());
        existing.push(ProposedCategorisation {
            id: pid,
            label,
            category_id: cat,
            category_name: valid_cats[&cat].clone(),
            count: group.existing.len(),
            total_cents: group.existing.iter().map(|e| e.amount_cents).sum(),
        });
        existing_ids.insert(pid, group.existing.iter().map(|e| e.id).collect());
    }

    let rules = check_rules(core, id, groups, &plan, &valid_cats, &mut dropped)?;
    let duplicates = current.stats.duplicates;
    let merge = |a: &[usize], b: &[usize]| -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        for i in a.iter().chain(b) {
            if !out.contains(i) {
                out.push(*i);
            }
        }
        out
    };
    let (earlier_parts, earlier_changed, earlier_applied) = match &earlier {
        Some(e) => (e.parts.clone(), e.summary.mapping_changed, e.summary.applied.clone()),
        None => (Parts::default(), false, None),
    };
    set_check(
        core,
        id,
        Some(CheckState {
            summary: CheckSummary {
                by: name.to_owned(),
                already_imported: duplicates,
                total: current.stats.total,
                mapping_changed: mapping_changed || earlier_changed,
                rules,
                existing,
                dropped,
                applied: earlier_applied,
            },
            before,
            parts: Parts {
                categories: merge(&earlier_parts.categories, &parts.categories),
                names: merge(&earlier_parts.names, &parts.names),
                fixes: merge(&earlier_parts.fixes, &parts.fixes),
            },
            existing_ids,
        }),
    )?;
    add_notes(core, id, notes)?;
    preview(core, id)
}

/// Shortest text a suggested rule may use: shorter ones catch unrelated payments.
const MIN_RULE_PATTERN: usize = 4;

/// What a rule looks at, from a text the check holds.
struct Text<'a> {
    counterparty_name: Option<&'a str>,
    description: Option<&'a str>,
    bank_counterparty: Option<&'a str>,
    bank_description: Option<&'a str>,
    counterparty_iban: Option<&'a str>,
}

impl<'a> Text<'a> {
    fn view(&self) -> RuleText<'a> {
        RuleText {
            counterparty_name: self.counterparty_name,
            description: self.description,
            bank_counterparty: self.bank_counterparty,
            bank_description: self.bank_description,
            counterparty_iban: self.counterparty_iban,
        }
    }
}

/// Keeps the suggested rules that are safe: the text is long enough, is in every transaction of its group (as the bank writes
/// it, so the next import matches too), and doesn't catch transactions that belong in another category.
fn check_rules<S: Store>(
    core: &Core<S>,
    id: &str,
    groups: &[RowGroup],
    plan: &Plan,
    cats: &HashMap<i64, String>,
    dropped: &mut Vec<String>,
) -> AppResult<Vec<ProposedRule>> {
    let store = core.db()?;
    let existing_rules = list_rules(store)?;
    let rows: Vec<(ImportRow, BankText)> =
        rows_with_bank_text(core, id)?.into_iter().filter(|(r, _)| r.status == RowStatus::Ready).collect();
    // Which group each row was in when the model saw it (names may have changed since).
    let mut group_of: HashMap<usize, &str> = HashMap::new();
    for g in groups {
        for r in &g.rows {
            group_of.insert(r.index, &g.key);
        }
    }
    let mut planned: HashMap<&str, Option<i64>> = HashMap::new();
    for g in &plan.groups {
        if let Some(group) = usize::try_from(g.group).ok().and_then(|i| groups.get(i)) {
            planned.insert(&group.key, g.category_id.or(group.example.category_id));
        }
    }
    for g in groups {
        planned.entry(&g.key).or_insert(g.example.category_id);
    }
    // Matched on the readable and the bank's own text, as rules are.
    let all_texts = store.rule_texts(false)?;
    let categorised: Vec<_> = all_texts.iter().filter(|t| t.category_id.is_some()).collect();
    let uncategorised: Vec<_> = all_texts.iter().filter(|t| t.category_id.is_none()).collect();
    fn tx_text(t: &kb_db::rows::RuleTextRow) -> Text<'_> {
        Text {
            counterparty_name: t.counterparty_name.as_deref(),
            description: Some(&t.description),
            bank_counterparty: t.bank_counterparty.as_deref(),
            bank_description: t.bank_description.as_deref(),
            counterparty_iban: t.counterparty_iban.as_deref(),
        }
    }
    let mut out: Vec<ProposedRule> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for r in &plan.rules {
        let group = usize::try_from(r.group).ok().and_then(|i| groups.get(i));
        let pattern = slice_units(&collapse_spaces(js_trim(&r.pattern)), 100).to_owned();
        let label = format!("“{pattern}”");
        let Some(group) = group else { continue };
        let Some(category_name) = cats.get(&r.category_id) else { continue };
        if utf16_len(&pattern) < MIN_RULE_PATTERN {
            dropped.push(format!("Rule {label} left out: the text is too short to be safe."));
            continue;
        }
        let lower = pattern.to_lowercase();
        let key = format!("{}|{lower}", r.field);
        if seen.contains(&key) || existing_rules.iter().any(|e| e.field == r.field && e.pattern.to_lowercase() == lower) {
            continue;
        }
        seen.insert(key);
        let hit = |t: &Text<'_>| rule_matches(&r.field, &pattern, &r.match_kind, &t.view());
        let hit_existing = |e: &ExistingTx| {
            hit(&Text {
                counterparty_name: e.counterparty_name.as_deref(),
                description: Some(&e.description),
                bank_counterparty: e.bank_counterparty.as_deref(),
                bank_description: e.bank_description.as_deref(),
                counterparty_iban: e.counterparty_iban.as_deref(),
            })
        };
        let row_hit = |(row, raw): &(ImportRow, BankText)| {
            hit(&Text {
                counterparty_name: raw.counterparty_name.as_deref(),
                description: Some(&raw.description),
                bank_counterparty: None,
                bank_description: None,
                counterparty_iban: raw.counterparty_iban.as_deref(),
            }) || hit(&Text {
                counterparty_name: row.counterparty_name.as_deref(),
                description: Some(&row.description),
                bank_counterparty: None,
                bank_description: None,
                counterparty_iban: row.counterparty_iban.as_deref(),
            })
        };
        let own: Vec<&(ImportRow, BankText)> = rows.iter().filter(|x| group_of.get(&x.0.index) == Some(&group.key.as_str())).collect();
        if own.len() + group.existing.len() == 0 || !own.iter().all(|x| row_hit(x)) || !group.existing.iter().all(hit_existing) {
            dropped.push(format!("Rule {label} left out: it doesn’t match every transaction it was meant for."));
            continue;
        }
        // Other payees it would also catch, in this file and among the uncategorised transactions.
        let mut other_groups: HashSet<&str> = HashSet::new();
        let mut clash = 0_usize;
        for x in &rows {
            let k = group_of.get(&x.0.index).copied();
            if k == Some(group.key.as_str()) || !row_hit(x) {
                continue;
            }
            if let Some(k) = k {
                other_groups.insert(k);
            }
            let planned_category = k.and_then(|k| planned.get(k).copied().flatten());
            if x.0.category_id.or(planned_category) != Some(r.category_id) {
                clash += 1;
            }
        }
        for g in groups {
            if g.key == group.key {
                continue;
            }
            let n = g.existing.iter().filter(|e| hit_existing(e)).count();
            if n == 0 {
                continue;
            }
            other_groups.insert(&g.key);
            if planned.get(g.key.as_str()).copied().flatten() != Some(r.category_id) {
                clash += n;
            }
        }
        // A text like "BETALING" or "BANKREFERENTIE" is in many unrelated payments.
        if other_groups.len() > 5 {
            dropped
                .push(format!("Rule {label} left out: the text is too general (it is in {} other kinds of payment).", other_groups.len()));
            continue;
        }
        let clash_before = categorised.iter().filter(|t| t.category_id != Some(r.category_id) && hit(&tx_text(t))).count();
        let agree_before = categorised.iter().filter(|t| t.category_id == Some(r.category_id) && hit(&tx_text(t))).count();
        if clash > 0 || clash_before as f64 > 1.0_f64.max(agree_before as f64 / 5.0) {
            dropped.push(format!(
                "Rule {label} → {category_name} left out: it would also catch {} transaction(s) that belong elsewhere.",
                clash + clash_before
            ));
            continue;
        }
        out.push(ProposedRule {
            id: out.len() as i64 + 1,
            field: r.field.clone(),
            match_kind: r.match_kind.clone(),
            pattern: pattern.clone(),
            category_id: r.category_id,
            category_name: category_name.clone(),
            rows_here: rows.iter().filter(|x| row_hit(x)).count(),
            existing: uncategorised.iter().filter(|t| hit(&tx_text(t))).count(),
        });
    }
    Ok(out)
}
