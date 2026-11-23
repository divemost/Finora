//! The plan a model returns when it checks a CSV import, how the rows are grouped for it, and a forgiving reader for its answer
//! (src/core/assist-plan.ts). Nothing here touches the network or the database.
//!
//! The reader does what the zod schema `Plan` and `parsePlan` do: the strict reading first, then, when a model slipped, every
//! entry read on its own (numbers written as text accepted, a bad entry dropped). What comes out is checked data; applying it
//! (`kb-core` `import::check`) is a second set of checks.
use crate::error::{AppError, AppResult};
use crate::jsstr::{is_js_space, js_trim};
use kb_import::group::group_key;
use kb_import::rows::{ImportRow, RowStatus};
use serde_json::{Map, Value};
use std::collections::HashMap;

/// At most this many groups are sent (the most frequent first).
pub const MAX_GROUPS: usize = 400;

const SAFE_INT: f64 = 9_007_199_254_740_991.0;

/// What `z.number().int()` accepts: a whole number in the safe range (`5.0` is the number 5 in JavaScript).
pub fn int_of(v: &Value) -> Option<i64> {
    let Value::Number(n) = v else { return None };
    if let Some(i) = n.as_i64() {
        return (i.unsigned_abs() as f64 <= SAFE_INT).then_some(i);
    }
    let f = n.as_f64()?;
    (f.fract() == 0.0 && f.abs() <= SAFE_INT).then_some(f as i64)
}

fn string_of(v: &Value) -> Option<String> {
    v.as_str().map(str::to_owned)
}

/// `z.T.nullable()`: `null` is null; anything else must read as `T`. `None` is a failure.
fn nullable<T>(v: Option<&Value>, read: impl Fn(&Value) -> Option<T>) -> Option<Option<T>> {
    match v? {
        Value::Null => Some(None),
        other => read(other).map(Some),
    }
}

fn object_of(v: &Value) -> Option<&Map<String, Value>> {
    v.as_object()
}

/// The columns of a plan's mapping, by name; `description` is a list.
const COLUMN_KEYS: [&str; 13] = [
    "bookingDate",
    "valueDate",
    "amount",
    "debit",
    "credit",
    "direction",
    "currency",
    "counterpartyName",
    "counterpartyIban",
    "communication",
    "bankReference",
    "status",
    "balance",
];

/// `MappingPart`: a mapping the model proposes, as the validated object (known keys only, as zod's output has them).
fn read_mapping(v: &Value) -> Option<Value> {
    let o = object_of(v)?;
    let header_row = int_of(o.get("headerRow")?)?;
    let date_order = o.get("dateOrder")?.as_str().filter(|s| ["DMY", "YMD", "MDY"].contains(s))?;
    let decimal = o.get("decimal")?.as_str().filter(|s| [",", "."].contains(s))?;
    let invert = o.get("invertSign")?.as_bool()?;
    let c = object_of(o.get("columns")?)?;
    let mut columns = Map::new();
    columns.insert("bookingDate".into(), Value::from(int_of(c.get("bookingDate")?)?));
    for key in &COLUMN_KEYS[1..] {
        let value = nullable(c.get(*key), int_of)?;
        columns.insert((*key).into(), value.map_or(Value::Null, Value::from));
    }
    let description: Option<Vec<i64>> = c.get("description")?.as_array()?.iter().map(int_of).collect();
    columns.insert("description".into(), Value::from(description?));
    let mut out = Map::new();
    out.insert("headerRow".into(), Value::from(header_row));
    out.insert("dateOrder".into(), Value::from(date_order));
    out.insert("decimal".into(), Value::from(decimal));
    out.insert("invertSign".into(), Value::from(invert));
    out.insert("columns".into(), Value::Object(columns));
    Some(Value::Object(out))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FixAction {
    Fix,
    Skip,
    Include,
}

/// `FixPart`: a correction (or a skip, or an include) for one row.
#[derive(Debug, Clone, PartialEq)]
pub struct Fix {
    pub index: i64,
    pub action: FixAction,
    pub booking_date: Option<String>,
    pub amount_cents: Option<i64>,
    pub description: Option<String>,
    pub reason: String,
}

fn read_fix(v: &Value) -> Option<Fix> {
    let o = object_of(v)?;
    let action = match o.get("action")?.as_str()? {
        "fix" => FixAction::Fix,
        "skip" => FixAction::Skip,
        "include" => FixAction::Include,
        _ => return None,
    };
    Some(Fix {
        index: int_of(o.get("index")?)?,
        action,
        booking_date: nullable(o.get("bookingDate"), string_of)?,
        amount_cents: nullable(o.get("amountCents"), int_of)?,
        description: nullable(o.get("description"), string_of)?,
        reason: string_of(o.get("reason")?)?,
    })
}

/// `GroupPart`: the category, a readable name and a description for one group of similar transactions.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupPart {
    pub group: i64,
    pub category_id: Option<i64>,
    pub name: Option<String>,
    pub description: Option<String>,
}

fn read_group(v: &Value) -> Option<GroupPart> {
    let o = object_of(v)?;
    Some(GroupPart {
        group: int_of(o.get("group")?)?,
        category_id: nullable(o.get("categoryId"), int_of)?,
        name: nullable(o.get("name"), string_of)?,
        description: nullable(o.get("description"), string_of)?,
    })
}

/// `RulePart`: a rule for a payee that comes back.
#[derive(Debug, Clone, PartialEq)]
pub struct RulePart {
    pub group: i64,
    pub field: String,
    pub match_kind: String,
    pub pattern: String,
    pub category_id: i64,
}

fn read_rule(v: &Value) -> Option<RulePart> {
    let o = object_of(v)?;
    Some(RulePart {
        group: int_of(o.get("group")?)?,
        field: o.get("field")?.as_str().filter(|s| ["counterparty", "description", "any"].contains(s))?.to_owned(),
        match_kind: o.get("match")?.as_str().filter(|s| ["contains", "word", "starts"].contains(s))?.to_owned(),
        pattern: string_of(o.get("pattern")?)?,
        category_id: int_of(o.get("categoryId")?)?,
    })
}

/// What the model must return.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Plan {
    /// The validated mapping object (`headerRow`, `dateOrder`, `decimal`, `invertSign`, `columns`), or none.
    pub mapping: Option<Value>,
    pub fixes: Vec<Fix>,
    pub groups: Vec<GroupPart>,
    pub rules: Vec<RulePart>,
    pub notes: Vec<String>,
}

fn all<T>(v: Option<&Value>, read: impl Fn(&Value) -> Option<T>) -> Option<Vec<T>> {
    v?.as_array()?.iter().map(read).collect()
}

/// `Plan.safeParse`: the whole answer must fit.
fn strict(raw: &Value) -> Option<Plan> {
    let o = object_of(raw)?;
    Some(Plan {
        mapping: nullable(o.get("mapping"), read_mapping)?,
        fixes: all(o.get("fixes"), read_fix)?,
        groups: all(o.get("groups"), read_group)?,
        rules: all(o.get("rules"), read_rule)?,
        notes: all(o.get("notes"), string_of)?,
    })
}

/// Whether the value is a plan as the schema `Plan` reads it, with nothing forgiven (`Plan.safeParse(value).success`).
pub fn is_strict_plan(v: &Value) -> bool {
    strict(v).is_some()
}

/// The JSON in a model's answer, with a code fence around it ignored; `assistant.bad_plan` when it does not read.
pub fn parse_json_answer(text: &str, name: &str) -> AppResult<Value> {
    let bad = || AppError::new("assistant.bad_plan", format!("{name}’s answer couldn’t be read. Try again, or try another model."));
    serde_json::from_str(&strip_fence(text)).map_err(|_| bad())
}

/// `text.trim().replace(/^```(?:json)?\s*/i, '').replace(/\s*```$/, '')`.
fn strip_fence(text: &str) -> String {
    let mut t = js_trim(text);
    if let Some(rest) = t.strip_prefix("```") {
        let rest = match rest.get(..4) {
            Some(word) if word.eq_ignore_ascii_case("json") => &rest[4..],
            _ => rest,
        };
        t = rest.trim_start_matches(is_js_space);
    }
    if let Some(rest) = t.strip_suffix("```") {
        t = rest.trim_end_matches(is_js_space);
    }
    t.to_owned()
}

/// `numbers`: whole numbers written as text (`"12"`) become numbers where a number is expected.
fn numbers(v: &Value, key: &str, in_columns: bool) -> Value {
    const NUMERIC: [&str; 5] = ["index", "group", "categoryId", "amountCents", "headerRow"];
    fn num(x: &Value) -> Value {
        if let Value::String(s) = x {
            let t = js_trim(s);
            let digits = t.strip_prefix('-').unwrap_or(t);
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                return t.parse::<i64>().map(Value::from).unwrap_or_else(|_| {
                    t.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map_or_else(|| x.clone(), Value::Number)
                });
            }
        }
        x.clone()
    }
    // Inside mapping.columns every value is a column number (or a list of them).
    if in_columns {
        return match v {
            Value::Array(items) => Value::Array(items.iter().map(num).collect()),
            other => num(other),
        };
    }
    match v {
        Value::Array(items) => Value::Array(items.iter().map(|x| numbers(x, "", false)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, x)| {
                    let converted = match x {
                        Value::Object(cols) if k == "columns" => {
                            Value::Object(cols.iter().map(|(c, y)| (c.clone(), numbers(y, c, true))).collect())
                        }
                        _ => numbers(x, k, false),
                    };
                    (k.clone(), converted)
                })
                .collect(),
        ),
        other if NUMERIC.contains(&key) => num(other),
        other => other.clone(),
    }
}

/// `{ ...defaults, ...given }` for an entry that is an object; anything else is left for the reader to refuse.
fn with_defaults(v: &Value, defaults: &[(&str, Value)]) -> Value {
    match v {
        Value::Object(given) => {
            let mut out = Map::new();
            for (k, d) in defaults {
                out.insert((*k).to_owned(), d.clone());
            }
            for (k, x) in given {
                out.insert(k.clone(), x.clone());
            }
            Value::Object(out)
        }
        // An array spreads into keys "0", "1", … which none of the entries has.
        Value::Array(_) => Value::Object(Map::new()),
        other => other.clone(),
    }
}

/// Column fields a model left out count as "not in this file".
fn with_columns(m: &Value) -> Value {
    let Value::Object(o) = m else { return m.clone() };
    let Some(Value::Object(columns)) = o.get("columns") else { return m.clone() };
    let mut merged = Map::new();
    merged.insert("description".into(), Value::Array(Vec::new()));
    for key in COLUMN_KEYS {
        merged.insert(key.into(), Value::Null);
    }
    for (k, v) in columns {
        merged.insert(k.clone(), v.clone());
    }
    let mut out = o.clone();
    out.insert("columns".into(), Value::Object(merged));
    Value::Object(out)
}

fn list(v: Option<&Value>) -> Vec<&Value> {
    v.and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default()
}

/// Reads the model's plan. Strict where it matters (each fix and category is checked), forgiving where models slip: numbers
/// written as text are accepted, and a single bad entry is dropped instead of throwing away the whole answer.
pub fn parse_plan(text: &str, name: &str) -> AppResult<Plan> {
    let raw = parse_json_answer(text, name)?;
    if let Some(plan) = strict(&raw) {
        return Ok(plan);
    }
    let empty = Map::new();
    let o = raw.as_object().unwrap_or(&empty);
    let mapping = match o.get("mapping") {
        None | Some(Value::Null) => None,
        Some(m) => read_mapping(&numbers(&with_columns(m), "", false)),
    };
    let group_defaults = [("categoryId", Value::Null), ("name", Value::Null), ("description", Value::Null)];
    let plan = Plan {
        mapping,
        fixes: list(o.get("fixes")).into_iter().filter_map(|f| read_fix(&numbers(f, "", false))).collect(),
        groups: list(o.get("groups"))
            .into_iter()
            .filter_map(|g| read_group(&numbers(&with_defaults(g, &group_defaults), "", false)))
            .collect(),
        rules: list(o.get("rules"))
            .into_iter()
            .filter_map(|r| read_rule(&numbers(&with_defaults(r, &[("match", Value::from("contains"))]), "", false)))
            .collect(),
        notes: list(o.get("notes")).into_iter().filter_map(|n| n.as_str().map(str::to_owned)).collect(),
    };
    if plan.fixes.is_empty() && plan.groups.is_empty() && plan.rules.is_empty() && plan.notes.is_empty() && plan.mapping.is_none() {
        return Err(AppError::new("assistant.bad_plan", format!("{name}’s answer couldn’t be read. Try again, or try another model.")));
    }
    Ok(plan)
}

/* ----- the groups ----- */

/// A transaction already in Kasboek without a category, grouped with the import's rows.
#[derive(Debug, Clone)]
pub struct ExistingTx {
    pub id: i64,
    pub booking_date: String,
    pub amount_cents: i64,
    pub counterparty_name: Option<String>,
    pub description: String,
    pub bank_counterparty: Option<String>,
    pub bank_description: Option<String>,
    pub counterparty_iban: Option<String>,
    pub communication: Option<String>,
}

/// The text shown to the model for a group: the first row of the import, else the first existing one.
#[derive(Debug, Clone)]
pub struct Example {
    pub counterparty_name: Option<String>,
    pub description: String,
    pub communication: Option<String>,
    pub amount_cents: i64,
    pub category_id: Option<i64>,
}

/// Rows that are clearly the same kind of payment.
#[derive(Debug, Clone)]
pub struct RowGroup {
    pub key: String,
    /// `in` or `out`.
    pub sign: &'static str,
    pub example: Example,
    pub rows: Vec<ImportRow>,
    pub existing: Vec<ExistingTx>,
    pub total_cents: i64,
}

/// Ready rows of the import, and uncategorised transactions already in Kasboek, in groups of similar transactions, the biggest
/// first.
pub fn row_groups(rows: &[ImportRow], existing: &[ExistingTx]) -> Vec<RowGroup> {
    let mut groups: Vec<RowGroup> = Vec::new();
    let mut at: HashMap<String, usize> = HashMap::new();
    let mut group = |key: String, amount: i64, example: Example| -> usize {
        let i = *at.entry(key.clone()).or_insert_with(|| {
            groups.push(RowGroup {
                key,
                sign: if amount < 0 { "out" } else { "in" },
                example,
                rows: Vec::new(),
                existing: Vec::new(),
                total_cents: 0,
            });
            groups.len() - 1
        });
        groups[i].total_cents += amount;
        i
    };
    let mut pushes: Vec<(usize, Option<ImportRow>, Option<ExistingTx>)> = Vec::new();
    for r in rows.iter().filter(|r| r.status == RowStatus::Ready) {
        let amount = r.amount_cents.unwrap_or(0);
        let key = group_key(
            r.counterparty_name.as_deref(),
            &r.description,
            r.amount_cents,
            r.communication.as_deref(),
            r.counterparty_iban.as_deref(),
        );
        let example = Example {
            counterparty_name: r.counterparty_name.clone(),
            description: r.description.clone(),
            communication: r.communication.clone(),
            amount_cents: amount,
            category_id: r.category_id,
        };
        pushes.push((group(key, amount, example), Some(r.clone()), None));
    }
    for t in existing {
        let key = group_key(
            t.counterparty_name.as_deref(),
            &t.description,
            Some(t.amount_cents),
            t.communication.as_deref(),
            t.counterparty_iban.as_deref(),
        );
        let example = Example {
            counterparty_name: t.counterparty_name.clone(),
            description: t.description.clone(),
            communication: t.communication.clone(),
            amount_cents: t.amount_cents,
            category_id: None,
        };
        pushes.push((group(key, t.amount_cents, example), None, Some(t.clone())));
    }
    for (i, row, tx) in pushes {
        if let Some(r) = row {
            groups[i].rows.push(r);
        }
        if let Some(t) = tx {
            groups[i].existing.push(t);
        }
    }
    groups.sort_by_key(|g| std::cmp::Reverse(g.rows.len() + g.existing.len()));
    groups
}

/// The key of a row's group, for rows matched by their text again after the columns changed.
pub fn row_group_key(r: &ImportRow) -> String {
    group_key(r.counterparty_name.as_deref(), &r.description, r.amount_cents, r.communication.as_deref(), r.counterparty_iban.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn parse(v: Value) -> AppResult<Plan> {
        parse_plan(&v.to_string(), "Claude")
    }

    #[test]
    fn a_whole_plan_is_read_strictly() {
        let plan = parse(json!({
            "mapping": null,
            "fixes": [{"index": 2, "action": "skip", "bookingDate": null, "amountCents": null, "description": null, "reason": "total"}],
            "groups": [{"group": 0, "categoryId": 3, "name": "Shop", "description": null}],
            "rules": [{"group": 0, "field": "counterparty", "match": "word", "pattern": "Shop", "categoryId": 3}],
            "notes": ["ok"],
            "extra": 1
        }))
        .unwrap();
        assert_eq!(plan.fixes[0].action, FixAction::Skip);
        assert_eq!(plan.groups[0].category_id, Some(3));
        assert_eq!(plan.rules[0].match_kind, "word");
        assert_eq!(plan.notes, ["ok"]);
    }

    #[test]
    fn a_slip_drops_one_entry_and_text_numbers_are_accepted() {
        let plan = parse(json!({
            "fixes": [{"index": "4", "action": "fix", "bookingDate": "2026-11-01", "amountCents": "-250", "description": null, "reason": "x"}, {"index": 1}],
            "groups": [{"group": "1", "name": "Bakker"}, {"name": "no group"}, 5],
            "rules": [{"group": 0, "field": "any", "pattern": "Bakker", "categoryId": "7"}],
            "notes": ["a", 5, "b"]
        }))
        .unwrap();
        assert_eq!(plan.fixes.len(), 1);
        assert_eq!((plan.fixes[0].index, plan.fixes[0].amount_cents), (4, Some(-250)));
        assert_eq!(plan.groups, [GroupPart { group: 1, category_id: None, name: Some("Bakker".into()), description: None }]);
        assert_eq!((plan.rules[0].match_kind.as_str(), plan.rules[0].category_id), ("contains", 7));
        assert_eq!(plan.notes, ["a", "b"]);
    }

    #[test]
    fn a_mapping_with_columns_left_out_counts_them_as_not_in_the_file() {
        let plan = parse(json!({
            "mapping": {"headerRow": "1", "dateOrder": "DMY", "decimal": ",", "invertSign": false, "columns": {"bookingDate": 0, "amount": "2"}},
            "fixes": [], "groups": [], "rules": []
        }))
        .unwrap();
        let columns = &plan.mapping.unwrap()["columns"];
        assert_eq!(columns["amount"], 2);
        assert_eq!(columns["debit"], Value::Null);
        assert_eq!(columns["description"], json!([]));
    }

    #[test]
    fn an_answer_with_nothing_usable_is_refused() {
        assert_eq!(parse(json!({"fixes": [5]})).unwrap_err().code, "assistant.bad_plan");
        assert_eq!(parse_plan("not json", "X").unwrap_err().message, "X’s answer couldn’t be read. Try again, or try another model.");
        assert_eq!(parse_plan("[1]", "X").unwrap_err().code, "assistant.bad_plan");
    }

    #[test]
    fn a_code_fence_is_ignored() {
        assert_eq!(strip_fence("  ```JSON\n{\"a\":1}\n```  "), "{\"a\":1}");
        assert_eq!(strip_fence("```{\"a\":1}```"), "{\"a\":1}");
        assert_eq!(strip_fence("{}"), "{}");
    }

    #[test]
    fn whole_floats_and_unsafe_integers_are_told_apart() {
        assert_eq!(int_of(&json!(5.0)), Some(5));
        assert_eq!(int_of(&json!(5.5)), None);
        assert_eq!(int_of(&json!(9_007_199_254_740_992_i64)), None);
        assert_eq!(int_of(&json!("5")), None);
    }
}
