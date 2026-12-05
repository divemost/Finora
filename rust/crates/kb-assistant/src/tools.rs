//! The tools of the assistant (the in-app chat and MCP): the operations the table offers it (`assistant: true`), with the
//! schemas of the contract, and the guard that keeps its results private (src/main/assistant/tools.ts).
//!
//! The tool table is made from `contract.json` and the operation table of `kb-core`, so a tool is never anything but an
//! operation the table marks as offered: the operations of the app itself (settings, keys, providers, permissions, the login) are
//! not in it and can not be reached by name either (`op_for_tool` only finds tools). Every result goes through
//! [`compact_result`] before the model sees it: all text in it has account and card numbers, e-mail addresses and international
//! phone numbers hidden, whatever the field is called and however deep it sits, and the app's own configuration is left out of the
//! settings it may read.
//!
//! The check of a tool call's input before the person is asked (`precheck`) is in [`crate::precheck`]; the confirmation card texts
//! (`describeChange`) and the PDF-import check (`isPdfCommit`) need the database and are in `kb-service` (`ops/assistant_describe.rs`).
use kb_core::contract::contract;
use kb_core::jsstr::slice_units;
use kb_core::table::OPS;
use kb_rules::iban::mask_account_value;
use kb_rules::mask::mask_private;
use kb_rules::utf16_len;
use serde_json::{json, Map, Value};
use std::sync::OnceLock;

/// A tool: the operation behind it, its name for the model, the text that describes it, the schema of its input.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolDef {
    pub op: &'static str,
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    pub mutates: bool,
}

/// `toolName`: dots are not allowed in a tool name.
pub fn tool_name(op: &str) -> String {
    op.replace('.', "_")
}

/// `assistantTools`: the operations marked as assistant tools, in contract order.
pub fn assistant_tools() -> &'static [ToolDef] {
    static TOOLS: OnceLock<Vec<ToolDef>> = OnceLock::new();
    TOOLS.get_or_init(|| {
        let entries = contract()["ops"].as_array().expect("the contract lists its operations");
        OPS.iter()
            .filter(|(_, _, offered)| *offered)
            .map(|(op, mutates, _)| {
                let entry = entries.iter().find(|e| e["name"] == *op).unwrap_or_else(|| panic!("{op} is not in the contract"));
                ToolDef {
                    op,
                    name: tool_name(op),
                    description: entry["description"].as_str().unwrap_or(op).to_owned(),
                    input_schema: entry["input"].clone(),
                    mutates: *mutates,
                }
            })
            .collect()
    })
}

/// `opForTool`.
pub fn op_for_tool(name: &str) -> Option<&'static ToolDef> {
    assistant_tools().iter().find(|t| t.name == name)
}

/// The in-app assistant's memory stays with the in-app assistant: Claude apps (MCP) don't get it.
const CHAT_ONLY: [&str; 2] = ["memory.remember", "memory.forget"];

pub fn is_memory_tool(def: &ToolDef) -> bool {
    CHAT_ONLY.contains(&def.op)
}

/// `mcpTools`.
pub fn mcp_tools() -> Vec<&'static ToolDef> {
    assistant_tools().iter().filter(|t| !CHAT_ONLY.contains(&t.op)).collect()
}

/// `compactResult`: keeps a tool result small enough for the model and private: the settings are cut down to what the assistant
/// may know, every text is masked, import previews are summarised, long lists are cut at a whole item.
pub fn compact_result(op: &str, data: &Value, input: Option<&Value>) -> String {
    let masked = if op == "settings.get" { mask_result(&assistant_settings(data), None, 0) } else { mask_result(data, None, 0) };
    compact(op, &masked, input)
}

/// What the assistant may not know of the settings: not where the person keeps backups, nor which servers are used, nor how it
/// is set up itself (whether it is on, which provider and models, what it may do, what it remembers and sees), nor how this
/// window shows warnings and which of them were seen.
const HIDDEN_SETTINGS: [&str; 24] = [
    "autoBackupFolder",
    "lastBackupFile",
    "aiBaseUrl",
    "baseUrl",
    "assistantEnabled",
    "aiProvider",
    "aiProviders",
    "aiChatModel",
    "aiCsvModel",
    "aiPdfModel",
    "aiReasoning",
    "aiCsvReasoning",
    "chatModel",
    "chatEffort",
    "csvModel",
    "csvEffort",
    "permissions",
    "memoryEnabled",
    "pageContextEnabled",
    "mcpEnabled",
    "aiInsightsConsent",
    "aiCheckConsent",
    "warningNotices",
    "seenWarnings",
];

/// `assistantSettings`: the settings without the keys the assistant may not see (at any depth).
pub fn assistant_settings(data: &Value) -> Value {
    match data {
        Value::Array(items) => Value::Array(items.iter().map(assistant_settings).collect()),
        Value::Object(o) => Value::Object(
            o.iter().filter(|(k, _)| !HIDDEN_SETTINGS.contains(&k.as_str())).map(|(k, v)| (k.clone(), assistant_settings(v))).collect(),
        ),
        other => other.clone(),
    }
}

const MAX_TEXT: usize = 2000;
const MAX_DEPTH: usize = 30;
/// Ids that are text but not private.
const KEEP_KEYS: [&str; 3] = ["uid", "sessionId", "fingerprint"];
const IBAN_KEYS: [&str; 2] = ["iban", "counterpartyIban"];

/// `maskResult`: everything the assistant gets goes through here. Every text in the result (also deep inside) has account and card
/// numbers, e-mail addresses and phone numbers hidden (`mask_private`) and is cut at a fixed length; an account number field shows
/// its country and last four characters only. Numbers, dates, ids and the like are not texts and stay as they are.
pub fn mask_result(data: &Value, key: Option<&str>, depth: usize) -> Value {
    match data {
        Value::String(text) => {
            if key.is_some_and(|k| KEEP_KEYS.contains(&k)) {
                return data.clone();
            }
            // Cut before masking: a huge text can't make the masking slow (and what is cut off is never shown).
            Value::String(if key.is_some_and(|k| IBAN_KEYS.contains(&k)) {
                mask_account_value(slice_units(text, MAX_TEXT))
            } else {
                mask_private(text, Some(MAX_TEXT))
            })
        }
        // Too deep to look through: nothing of it is passed on.
        Value::Array(_) | Value::Object(_) if depth > MAX_DEPTH => Value::String("…".to_owned()),
        Value::Array(items) => Value::Array(items.iter().map(|v| mask_result(v, key, depth + 1)).collect()),
        Value::Object(o) => Value::Object(
            o.iter()
                .map(|(k, v)| {
                    // A rule on an account number: its pattern is one.
                    let masked = match v {
                        Value::String(pattern) if k == "pattern" && o.get("field").and_then(Value::as_str) == Some("iban") => {
                            Value::String(mask_account_value(pattern))
                        }
                        _ => mask_result(v, Some(k), depth + 1),
                    };
                    (k.clone(), masked)
                })
                .collect(),
        ),
        other => other.clone(),
    }
}

/// The text of a result, within [`MAX_RESULT`]. As the TypeScript `compactResult`, except that `recurring.list` and `recurring.hide`
/// leave out the `transactionIds` of their items (a deliberate, Rust-only difference).
fn compact(op: &str, data: &Value, input: Option<&Value>) -> String {
    if op.starts_with("import.") && op != "import.raw" && data.as_object().is_some_and(|o| o.contains_key("rows")) {
        return import_summary(data);
    }
    if op == "transactions.list" && data.as_object().is_some_and(|o| o.contains_key("items")) {
        let mut page = data.as_object().cloned().unwrap_or_default();
        let items = page.get("items").and_then(Value::as_array).map(|a| a.iter().map(slim_item).collect()).unwrap_or_default();
        page.insert("items".into(), Value::Array(items));
        let offset = input.and_then(|i| i.get("offset")).filter(|o| o.is_number()).cloned().unwrap_or_else(|| json!(0));
        page.insert("offset".into(), offset);
        return fit_json(&Value::Object(page), MAX_RESULT);
    }
    // Deliberately not as in the TypeScript `compactResult` (the Electron app is frozen; this is Rust only): each item already says how many
    // payments it has (`count`), and their ids would only crowd the list out of the limit.
    if matches!(op, "recurring.list" | "recurring.hide") {
        return fit_json(&without_transaction_ids(data), MAX_RESULT);
    }
    fit_json(data, MAX_RESULT)
}

/// A recurring result without the `transactionIds` of its items (and of the hidden ones).
fn without_transaction_ids(data: &Value) -> Value {
    match data {
        Value::Object(o) => Value::Object(
            o.iter().filter(|(k, _)| k.as_str() != "transactionIds").map(|(k, v)| (k.clone(), without_transaction_ids(v))).collect(),
        ),
        Value::Array(a) => Value::Array(a.iter().map(without_transaction_ids).collect()),
        other => other.clone(),
    }
}

/// The most characters (UTF-16 units) of a tool result.
pub const MAX_RESULT: usize = 60_000;

/// An import preview in short: the flagged rows and a sample of the ready ones, in the shape the model gets.
fn import_summary(p: &Value) -> String {
    let rows: &[Value] = p.get("rows").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    let flagged: Vec<&Value> = rows.iter().filter(|r| r["status"] != "ready").collect();
    let ready: Vec<&Value> = rows.iter().filter(|r| r["status"] == "ready").collect();
    let slim = |r: &Value| {
        let mut o = Map::new();
        let mut put = |k: &str, v: Option<&Value>| {
            if let Some(v) = v {
                o.insert(k.into(), v.clone());
            }
        };
        put("index", r.get("index"));
        put("status", r.get("status"));
        put("date", r.get("bookingDate"));
        put("amountCents", r.get("amountCents"));
        put("counterparty", r.get("counterpartyName"));
        let description = r.get("description").and_then(Value::as_str).map(|d| Value::String(slice_units(d, 80).to_owned()));
        put("description", description.as_ref());
        put("categoryId", r.get("categoryId"));
        put("issues", r.get("issues").filter(|i| i.as_array().is_some_and(|a| !a.is_empty())));
        Value::Object(o)
    };
    let mut out = Map::new();
    let get = |k: &str| p.get(k);
    let put = |out: &mut Map<String, Value>, k: &str, v: Option<&Value>| {
        if let Some(v) = v {
            out.insert(k.into(), v.clone());
        }
    };
    put(&mut out, "fileName", get("fileName"));
    put(&mut out, "account", get("accountName"));
    put(&mut out, "layout", get("layout"));
    put(&mut out, "fileKind", get("fileKind"));
    if let Some(pdf) = get("pdf").filter(|v| !v.is_null()) {
        let mut o = Map::new();
        put(&mut o, "tableFound", pdf.get("tableFound"));
        put(&mut o, "readBy", pdf.get("readBy"));
        put(&mut o, "reconciliation", pdf.get("reconciliation"));
        out.insert("pdf".into(), Value::Object(o));
    }
    put(&mut out, "mappingSource", get("mappingSource"));
    let headers: Vec<Value> = get("headers").and_then(Value::as_array).map_or_else(Vec::new, |h| {
        h.iter()
            .enumerate()
            .map(|(i, h)| Value::String(format!("{i}: {}", h.as_str().map_or_else(|| h.to_string(), str::to_owned))))
            .collect()
    });
    out.insert("headers".into(), Value::Array(headers));
    put(&mut out, "mapping", get("mapping"));
    put(&mut out, "stats", get("stats"));
    put(&mut out, "notes", get("notes"));
    let check = match get("check") {
        Some(c) if c.is_object() => {
            let mut c = c.as_object().cloned().unwrap_or_default();
            for list in ["rules", "existing"] {
                let cut: Vec<Value> = c.get(list).and_then(Value::as_array).map_or_else(Vec::new, |a| a.iter().take(40).cloned().collect());
                c.insert(list.into(), Value::Array(cut));
            }
            Value::Object(c)
        }
        _ => Value::Null,
    };
    out.insert("check".into(), check);
    out.insert("rowsNotReady".into(), Value::Array(flagged.iter().take(120).map(|r| slim(r)).collect()));
    out.insert("readyRowsSample".into(), Value::Array(ready.iter().take(40).map(|r| slim(r)).collect()));
    out.insert("omitted".into(), json!(flagged.len().saturating_sub(120) + ready.len().saturating_sub(40)));
    Value::Object(out).to_string()
}

/// `slimItem`: long bank texts are shortened in lists (the model can ask for one transaction when it needs more); ids and times
/// that mean nothing to it, and empty fields, are left out.
pub fn slim_item(item: &Value) -> Value {
    let Value::Object(o) = item else { return item.clone() };
    let mut o = o.clone();
    for k in ["importBatchId", "valueDate", "createdAt", "updatedAt", "fingerprint", "uid"] {
        o.shift_remove(k);
    }
    if let Some(d) = o.get("description").and_then(Value::as_str).filter(|d| utf16_len(d) > 140) {
        let cut = format!("{}…", slice_units(d, 140));
        o.insert("description".into(), Value::String(cut));
    }
    o.retain(|_, v| !v.is_null());
    Value::Object(o)
}

/// `fitJson`: always valid JSON within `max` characters: lists keep as many whole items as fit and say where to continue,
/// instead of cutting the text in the middle of a value.
pub fn fit_json(data: &Value, max: usize) -> String {
    let text = data.to_string();
    if utf16_len(&text) <= max {
        return text;
    }
    // The key of the first list in the result (`None`: the result is a list itself); no list at all: nothing to keep.
    let list_key = match data {
        Value::Array(_) => Some(None),
        Value::Object(o) => o.iter().find(|(_, v)| v.is_array()).map(|(k, _)| Some(k.clone())),
        _ => None,
    };
    let Some(list_key) = list_key else {
        return json!({ "truncated": true, "note": "The result was too large. Ask for less (a narrower filter or a smaller limit)." })
            .to_string();
    };
    let source = match &list_key {
        None => data,
        Some(k) => &data[k.as_str()],
    };
    let items: Vec<Value> = source.as_array().map(|a| a.iter().map(slim_item).collect()).unwrap_or_default();
    let rest = if list_key.is_some() { data.as_object().cloned().unwrap_or_default() } else { Map::new() };
    let offset = rest.get("offset").and_then(Value::as_i64).unwrap_or(0);
    let build = |n: usize| -> String {
        let mut o = rest.clone();
        o.insert(list_key.clone().unwrap_or_else(|| "items".to_owned()), Value::Array(items[..n].to_vec()));
        if n < items.len() {
            o.insert("truncated".into(), json!(true));
            o.insert("shown".into(), json!(n));
            o.insert("of".into(), json!(items.len()));
            o.insert("nextOffset".into(), json!(offset + n as i64));
            o.insert("note".into(), json!("Not all items fit. Ask again with this offset, or a narrower filter."));
        }
        Value::Object(o).to_string()
    };
    // Binary search for the most whole items that fit.
    let (mut lo, mut hi) = (0, items.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if utf16_len(&build(mid)) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    build(lo)
}
