//! "Check with the assistant" on the import screen (src/main/assistant/csv.ts, the part that needs no database): what is sent
//! (`checkPayload`, the one place the text is made: the preview in the consent dialog shows the same strings the requests send),
//! how a big file is cut into parts (`batches`, `splitBatch`), how the answers are put together (`mergePlans`) and what the person
//! agrees to (the consent record). The model returns a plan; applying it is `kb_core::import::check::apply_plan`.
//!
//! Privacy: every free text (names, descriptions, cells, the file name, rules, remembered notes) goes through `mask_private`, so
//! account and card numbers, e-mail addresses and international phone numbers never leave the computer. Only the number of the header
//! line is sent, never the lines above it, and the preview the data comes from is the one the assistant may see (nothing from above
//! the header row found on opening). Amounts are the file's; the model's `amountCents` is only used for a row it corrects.
use crate::providers::json_call::Schema;
use crate::providers::ActiveProvider;
use kb_core::assist_plan::{Plan, RowGroup};
use kb_core::import::check::{flagged_rows, CheckData};
use kb_core::insight_plan::consent_address;
use kb_core::jsstr::{slice_units, utf16_len};
use kb_rules::iban::mask_account;
use kb_rules::mask::mask_private;
use serde_json::{json, Map, Value};
use std::collections::HashSet;
use std::sync::LazyLock;

/// The system prompt of a check. It holds no data of the person.
pub const INSTRUCTIONS: &str = include_str!("data/csv_instructions.txt");

pub static PLAN_SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    Schema::parse(include_str!("data/plan.schema.json"), include_str!("data/plan.claude.json"), kb_core::assist_plan::is_strict_plan)
});

/// Groups per model call at most: a big file is checked in parts.
pub const BATCH_GROUPS: usize = 80;
/// What a part's answer is expected to take, in tokens, so that a typical part fits in one answer (reasoning shares the same limit,
/// and some servers allow only 8192 in total).
const ANSWER_TOKENS: i64 = 6000;
const OVERHEAD_TOKENS: i64 = 600;
const GROUP_TOKENS: i64 = 60;
const FIX_TOKENS: i64 = 55;
/// A part of this many groups and flagged rows or fewer is not split further.
const MIN_UNITS: usize = 5;
/// Longer texts are cut before masking, so a huge cell can't make the masking slow.
const MAX_TEXT: usize = 2000;
/// Roughly how many characters a token is, for the estimate shown before anything is sent.
pub const CHARS_PER_TOKEN: usize = 3;

/// Raise this whenever the list of what a check sends changes (see `check_payload`): everyone is asked again before the next
/// request.
pub const CHECK_CONSENT_VERSION: i64 = 2;

/// A part of a check: the groups `from..from + len` and the flagged rows it answers.
#[derive(Debug, Clone, PartialEq)]
pub struct Batch {
    /// Index of the first group of this part among all groups.
    pub from: usize,
    pub len: usize,
    /// The first part also checks the columns, flagged rows and possible duplicates.
    pub first: bool,
    pub n: usize,
    pub of: usize,
    /// Indexes of the flagged rows this part answers.
    pub flagged: Vec<usize>,
    /// Set when this is half of a part that was too big for one answer.
    pub split: bool,
}

/// Splits the groups and flagged rows into parts, each sized so that its expected answer fits; the first part also carries the
/// columns.
pub fn batches(groups: usize, size: usize, flagged: &[usize]) -> Vec<Batch> {
    let mut out: Vec<Batch> = Vec::new();
    let (mut from, mut f) = (0_usize, 0_usize);
    loop {
        let mut rows = Vec::new();
        let mut cost = OVERHEAD_TOKENS;
        while f < flagged.len() && cost + FIX_TOKENS <= ANSWER_TOKENS {
            rows.push(flagged[f]);
            f += 1;
            cost += FIX_TOKENS;
        }
        let room = ((ANSWER_TOKENS - cost) / GROUP_TOKENS).max(0) as usize;
        let n = size.min(room).min(groups - from);
        out.push(Batch { from, len: n, first: from == 0 && out.is_empty(), n: out.len() + 1, of: 0, flagged: rows, split: false });
        from += n;
        if !(from < groups || f < flagged.len()) {
            break;
        }
    }
    let of = out.len();
    for b in &mut out {
        b.of = of;
    }
    out
}

/// A part in two halves (the first keeps the column check), or none when it is small enough.
pub fn split_batch(b: &Batch) -> Option<(Batch, Batch)> {
    if b.len + b.flagged.len() <= MIN_UNITS {
        return None;
    }
    let g = b.len.div_ceil(2);
    let f = b.flagged.len().div_ceil(2);
    let first = Batch { split: true, len: g, flagged: b.flagged[..f].to_vec(), ..b.clone() };
    let second = Batch { split: true, first: false, from: b.from + g, len: b.len - g, flagged: b.flagged[f..].to_vec(), ..b.clone() };
    Some((first, second))
}

/// What is in a part, in words for the person: the flagged rows and the payees in it.
pub fn describe_batch(b: &Batch, groups: &[RowGroup]) -> String {
    let some = |items: &[String]| {
        format!("{}{}", items.iter().take(3).cloned().collect::<Vec<_>>().join(", "), if items.len() > 3 { ", …" } else { "" })
    };
    let names: Vec<String> = groups[b.from..b.from + b.len]
        .iter()
        .map(|g| {
            let text = g.example.counterparty_name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&g.example.description);
            format!("“{}”", slice_units(text, 30))
        })
        .collect();
    let rows: Vec<String> = b.flagged.iter().map(|i| (i + 1).to_string()).collect();
    let mut bits = Vec::new();
    if !rows.is_empty() {
        bits.push(format!("{} flagged row{} (rows {})", rows.len(), if rows.len() == 1 { "" } else { "s" }, some(&rows)));
    }
    if !names.is_empty() {
        bits.push(format!("{} group{} of transactions ({})", names.len(), if names.len() == 1 { "" } else { "s" }, some(&names)));
    }
    if b.first {
        bits.push("the column check".to_owned());
    }
    bits.join(" and ")
}

/// Puts the parts' answers together: columns come only from the first part, fixes from it and for the flagged rows of the others.
pub fn merge_plans(parts: &[(Batch, Plan)]) -> Plan {
    let first = parts.iter().find(|(b, _)| b.first).map(|(_, p)| p);
    let mut fixes = Vec::new();
    let mut seen: HashSet<i64> = HashSet::new();
    for (b, p) in parts.iter().filter(|(b, _)| b.first).chain(parts.iter().filter(|(b, _)| !b.first)) {
        for f in &p.fixes {
            let own = b.first || usize::try_from(f.index).ok().is_some_and(|i| b.flagged.contains(&i));
            if own && seen.insert(f.index) {
                fixes.push(f.clone());
            }
        }
    }
    // Only answers about the part's own groups count (a model may renumber them from 0).
    let own = |b: &Batch, g: i64| g >= b.from as i64 && g < (b.from + b.len) as i64;
    let mut notes: Vec<String> = Vec::new();
    for n in parts.iter().flat_map(|(_, p)| &p.notes) {
        if !notes.contains(n) {
            notes.push(n.clone());
        }
    }
    notes.truncate(6);
    Plan {
        mapping: first.and_then(|p| p.mapping.clone()),
        fixes,
        groups: parts.iter().flat_map(|(b, p)| p.groups.iter().filter(move |g| own(b, g.group)).cloned()).collect(),
        rules: parts.iter().flat_map(|(b, p)| p.rules.iter().filter(move |r| own(b, r.group)).cloned()).collect(),
        notes,
    }
}

/// `JSON.stringify(value, null, 1)`.
pub fn pretty(value: &Value) -> String {
    use serde::Serialize;
    let mut out = Vec::new();
    let formatter = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut out, formatter);
    if value.serialize(&mut ser).is_err() {
        return String::new();
    }
    String::from_utf8(out).unwrap_or_default()
}

fn mask(text: &str) -> String {
    mask_private(text, Some(MAX_TEXT))
}

/// The text of one request of a check: what the assistant gets to see.
pub fn check_payload(data: &CheckData, batch: &Batch, language: &str) -> String {
    let preview = &data.preview;
    let raw = &data.raw;
    let own: HashSet<usize> = batch.flagged.iter().copied().collect();
    let flagged: Vec<Value> = flagged_rows(&preview.rows)
        .into_iter()
        .filter(|r| own.contains(&r.index))
        .map(|r| {
            let mut m = Map::new();
            m.insert("index".into(), json!(r.index));
            m.insert("status".into(), serde_json::to_value(r.status).unwrap_or(Value::Null));
            m.insert("issues".into(), json!(r.issues));
            if let Some(cells) = data.cells.get(&r.index) {
                m.insert("cells".into(), Value::Array(cells.iter().map(|c| json!(mask(c))).collect()));
            }
            if let Some(found) = &r.matched {
                m.insert(
                    "inKasboek".into(),
                    json!({
                        "date": found.booking_date,
                        "counterparty": found.counterparty_name.as_deref().map(mask),
                        "description": mask(slice_units(&found.description, 300)),
                    }),
                );
            }
            Value::Object(m)
        })
        .collect();
    let label = if batch.of > 1 { format!("Part {} of {}", batch.n, batch.of) } else { "Part of the file".to_owned() };
    let lines: Vec<String> = data.groups[batch.from..batch.from + batch.len]
        .iter()
        .enumerate()
        .map(|(i, g)| {
            let cat = match g.example.category_id {
                None => "uncategorised".to_owned(),
                Some(id) => data.category_names.get(&id).cloned().unwrap_or_else(|| "categorised".to_owned()),
            };
            let comm = g
                .example
                .communication
                .as_deref()
                .filter(|c| !c.is_empty())
                .map(|c| format!(" | communication: {}", mask(slice_units(c, 120))))
                .unwrap_or_default();
            format!(
                "{} | {} | {} | {} | {} | {} | {} | {} | {}{}",
                batch.from + i,
                g.rows.len(),
                g.existing.len(),
                g.sign,
                g.example.amount_cents,
                g.total_cents,
                cat,
                mask(g.example.counterparty_name.as_deref().unwrap_or("")),
                mask(slice_units(&g.example.description, 400)),
                comm
            )
        })
        .collect();
    let categories: Vec<String> = data.categories.iter().map(|(id, name, kind)| format!("{id}: {} ({kind})", mask(name))).collect();
    let rules: Vec<String> = data
        .rules
        .iter()
        .map(|r| {
            let pattern = if r.field == "iban" { mask_account(&r.pattern) } else { mask(&r.pattern) };
            format!("{} {} \"{}\" → {}", r.field, r.match_kind, pattern, r.category_id)
        })
        .collect();
    let mut body = Map::new();
    if batch.of > 1 || batch.split {
        let text = if batch.first {
            format!("{label}: check the columns, the flagged rows listed below and the groups below. The other groups and flagged rows are checked separately.")
        } else {
            format!("{label}: only the groups and flagged rows listed below. Return mapping null; give fixes only for the flaggedRows listed here. The columns are checked in part 1.")
        };
        body.insert("batch".into(), json!(text));
    }
    body.insert("noteLanguage".into(), json!(kb_core::insight_plan::language_name(language)));
    body.insert(
        "account".into(),
        json!({
            "name": mask(&data.account.name),
            "currency": data.account.currency,
            "bank": data.account.bank.as_deref().map(mask),
            "kind": data.account.kind,
        }),
    );
    body.insert("fileName".into(), json!(mask(&preview.file_name)));
    body.insert("recognisedLayout".into(), json!(preview.layout));
    if let Some(m) = &preview.mapping {
        body.insert("delimiter".into(), json!(m.delimiter.to_string()));
    }
    body.insert("currentMapping".into(), serde_json::to_value(&preview.mapping).unwrap_or(Value::Null));
    body.insert("stats".into(), serde_json::to_value(&preview.stats).unwrap_or(Value::Null));
    // Only the number of the header line: the free text above it (a holder's name and address) is never sent.
    body.insert("headerRow".into(), json!(raw.header_row));
    body.insert("header".into(), Value::Array(raw.header.iter().enumerate().map(|(i, h)| json!(format!("{i}: {}", mask(h)))).collect()));
    let first_rows = if batch.first { &raw.rows[..] } else { &raw.rows[..raw.rows.len().min(5)] };
    body.insert(
        "firstRows".into(),
        Value::Array(
            first_rows.iter().map(|r| json!({ "index": r.index, "cells": r.cells.iter().map(|c| mask(c)).collect::<Vec<_>>() })).collect(),
        ),
    );
    body.insert("flaggedRows".into(), Value::Array(flagged));
    body.insert(
        "groups".into(),
        json!({ "format": "group | new rows | already in Kasboek | in/out | example amountCents | total amountCents | category now | counterparty | bank text", "groups": lines }),
    );
    body.insert("categories".into(), json!(categories));
    body.insert("rules".into(), json!(rules));
    if !data.memory.is_empty() {
        body.insert("personNotes".into(), json!(data.memory.iter().map(|m| mask(m)).collect::<Vec<_>>()));
    }
    let mut value = Value::Object(body);
    kb_core::numbers::normalize(&mut value);
    pretty(&value)
}

/// What a check would send, as the consent dialog shows it: the text of every request, and the figures around it.
pub struct CheckPreviewText {
    pub text: String,
    pub approx_tokens: usize,
    pub parts: usize,
}

/// The preview of a check, made by the same code as the requests.
pub fn check_preview_text(data: &CheckData, parts: &[Batch], language: &str) -> CheckPreviewText {
    let bodies: Vec<String> = parts.iter().map(|b| check_payload(data, b, language)).collect();
    let text = if bodies.len() == 1 {
        bodies[0].clone()
    } else {
        bodies
            .iter()
            .enumerate()
            .map(|(i, b)| format!("--- Request {} of {} ---\n{b}", i + 1, bodies.len()))
            .collect::<Vec<_>>()
            .join("\n\n")
    };
    // Every request also carries the instructions.
    let chars = utf16_len(INSTRUCTIONS) * bodies.len() + bodies.iter().map(|b| utf16_len(b)).sum::<usize>();
    CheckPreviewText { text, approx_tokens: chars.div_ceil(CHARS_PER_TOKEN), parts: bodies.len() }
}

/* ----- what the person agrees to ----- */

/// The model that reads the file: Claude's own setting, else the provider's model for reading files.
pub fn check_model(settings: &Map<String, Value>, p: &ActiveProvider) -> String {
    if p.preset().id == "anthropic" {
        settings.get("csvModel").and_then(Value::as_str).unwrap_or("").to_owned()
    } else {
        p.resolved.csv_model.clone()
    }
}

/// What the person agrees to: where the rows go (provider and address) and which model reads them.
pub fn consent_target(settings: &Map<String, Value>, p: &ActiveProvider) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("provider".into(), json!(p.preset().id));
    m.insert("baseUrl".into(), json!(consent_address(p.base_url())));
    m.insert("model".into(), json!(check_model(settings, p)));
    m
}

/// A record from an older list of what is sent, or for another provider, address or model, never matches: the person is asked
/// again.
pub fn agreed(settings: &Map<String, Value>, p: &ActiveProvider) -> bool {
    let Some(consent) = settings.get("aiCheckConsent").and_then(Value::as_object) else { return false };
    let now = consent_target(settings, p);
    consent.get("version").and_then(Value::as_f64) == Some(CHECK_CONSENT_VERSION as f64)
        && ["provider", "baseUrl", "model"].iter().all(|k| consent.get(*k) == now.get(*k))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_file_is_one_part_with_the_columns() {
        let b = batches(3, BATCH_GROUPS, &[0, 4]);
        assert_eq!(b.len(), 1);
        assert!(b[0].first && !b[0].split && b[0].of == 1);
        assert_eq!((b[0].from, b[0].len, b[0].flagged.clone()), (0, 3, vec![0, 4]));
    }

    #[test]
    fn nothing_to_send_is_still_one_part() {
        assert_eq!(batches(0, BATCH_GROUPS, &[]).len(), 1);
    }

    #[test]
    fn a_big_file_is_cut_so_that_an_answer_fits() {
        let b = batches(200, BATCH_GROUPS, &[]);
        assert_eq!(b.iter().map(|x| x.len).collect::<Vec<_>>(), [80, 80, 40]);
        assert_eq!(b.iter().filter(|x| x.first).count(), 1);
        assert!(b.iter().all(|x| x.of == 3));
        // Many flagged rows take the room of groups in the first part.
        let many: Vec<usize> = (0..120).collect();
        let b = batches(10, BATCH_GROUPS, &many);
        assert!(b.len() > 1 && b[0].flagged.len() == 98 && b[0].len == 0);
        assert_eq!(b.iter().map(|x| x.flagged.len()).sum::<usize>(), 120);
        assert_eq!(b.iter().map(|x| x.len).sum::<usize>(), 10);
    }

    #[test]
    fn a_part_splits_in_halves_down_to_five_units() {
        let b = batches(11, BATCH_GROUPS, &[1, 2, 3]).remove(0);
        let (x, y) = split_batch(&b).unwrap();
        assert_eq!((x.len, y.len, x.flagged.clone(), y.flagged.clone()), (6, 5, vec![1, 2], vec![3]));
        assert!(x.first && !y.first && x.split && y.split && y.from == 6);
        assert!(split_batch(&batches(5, BATCH_GROUPS, &[]).remove(0)).is_none());
    }

    #[test]
    fn answers_are_merged_by_what_each_part_owns() {
        use kb_core::assist_plan::{Fix, FixAction, GroupPart};
        let fix = |i: i64| Fix {
            index: i,
            action: FixAction::Skip,
            booking_date: None,
            amount_cents: None,
            description: None,
            reason: String::new(),
        };
        let group = |g: i64| GroupPart { group: g, category_id: Some(1), name: None, description: None };
        let parts = batches(6, 3, &[7, 8]);
        assert_eq!(parts.len(), 2);
        let a = Plan { fixes: vec![fix(1), fix(7)], groups: vec![group(0), group(4)], notes: vec!["x".into()], ..Plan::default() };
        let b = Plan {
            fixes: vec![fix(1), fix(8), fix(9)],
            groups: vec![group(0), group(4)],
            notes: vec!["x".into(), "y".into()],
            ..Plan::default()
        };
        let merged = merge_plans(&[(parts[0].clone(), a), (parts[1].clone(), b)]);
        // The flagged rows all went to the first part: the others may only answer for their own.
        assert_eq!(merged.fixes.iter().map(|f| f.index).collect::<Vec<_>>(), [1, 7]);
        assert_eq!(merged.groups.iter().map(|g| g.group).collect::<Vec<_>>(), [0, 4]);
        assert_eq!(merged.notes, ["x", "y"]);
    }

    #[test]
    fn the_pretty_text_is_what_json_stringify_gives_with_one_space() {
        assert_eq!(
            pretty(&json!({"a": [1, {"b": null}], "c": [], "d": {}})),
            "{\n \"a\": [\n  1,\n  {\n   \"b\": null\n  }\n ],\n \"c\": [],\n \"d\": {}\n}"
        );
    }
}
