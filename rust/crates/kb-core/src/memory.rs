//! What the assistant remembers between conversations (src/core/memory.ts, `looksSensitive` of src/shared/sensitive.ts). The items are
//! sent to the AI provider with each chat, so account and card numbers are refused.
use crate::error::{AppError, AppResult};
use crate::jsstr::{collapse_spaces, js_trim};
use crate::settings::{get_settings, update_settings};
use kb_db::queries::memory::MemoryRow;
use kb_db::Store;
use kb_rules::mask::mask_private;
use kb_rules::utf16_len;
use serde_json::{json, Map, Value};

pub const MEMORY_LIMIT: usize = 50;
pub const MEMORY_MAX_LENGTH: usize = 300;
pub const SENSITIVE_MESSAGE: &str = "Kasboek does not remember account or card numbers. Leave the number out.";

/// `\w` of a JavaScript regular expression without the `u` flag.
fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// `/\b[A-Z]{2}\d{2}(?:[ .-]?[A-Z0-9]){10,30}\b/`: the pieces are deterministic (a separator is never a letter or digit), so the
/// regex matches when the group count where the greedy walk stops, or any smaller count of at least 10, ends before a non-word character.
fn has_iban(t: &[char]) -> bool {
    (0..t.len()).any(|i| {
        if i > 0 && is_word(t[i - 1]) {
            return false;
        }
        let head = t
            .get(i..i + 4)
            .is_some_and(|h| h[0].is_ascii_uppercase() && h[1].is_ascii_uppercase() && h[2].is_ascii_digit() && h[3].is_ascii_digit());
        if !head {
            return false;
        }
        let mut p = i + 4;
        let mut groups = 0;
        while groups < 30 {
            let mut q = p;
            if t.get(q).is_some_and(|c| matches!(c, ' ' | '.' | '-')) {
                q += 1;
            }
            if !t.get(q).is_some_and(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
                break;
            }
            p = q + 1;
            groups += 1;
            if groups >= 10 && !t.get(p).copied().is_some_and(is_word) {
                return true;
            }
        }
        false
    })
}

/// `/(?:\d[ -]?){13,}/`: 13 digits in a row, each pair apart by at most one space or hyphen.
fn has_long_number(t: &[char]) -> bool {
    (0..t.len()).any(|i| {
        let mut p = i;
        for _ in 0..13 {
            if !t.get(p).is_some_and(char::is_ascii_digit) {
                return false;
            }
            p += 1;
            if t.get(p).is_some_and(|c| matches!(c, ' ' | '-')) {
                p += 1;
            }
        }
        true
    })
}

/// An IBAN (also written in groups, "BE68 5390 0754 7034"), or a long run of digits like a card number.
pub fn looks_sensitive(text: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    has_iban(&t) || has_long_number(&t)
}

/// The text as it is stored: spaces collapsed and trimmed, then checked.
fn clean(text: &str) -> AppResult<String> {
    let t = js_trim(&collapse_spaces(text)).to_owned();
    if t.is_empty() {
        return Err(AppError::new("memory.empty", "Write something to remember."));
    }
    if utf16_len(&t) > MEMORY_MAX_LENGTH {
        return Err(AppError::new("memory.too_long", format!("Keep it under {MEMORY_MAX_LENGTH} characters.")));
    }
    if looks_sensitive(&t) {
        return Err(AppError::new("memory.sensitive", SENSITIVE_MESSAGE));
    }
    Ok(t)
}

/// `memoryEnabled` as JavaScript reads it: any truthy value.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn item(r: &MemoryRow) -> Value {
    json!({ "id": r.id, "text": r.text, "source": r.source, "createdAt": r.created_at, "updatedAt": r.updated_at })
}

fn state_of(enabled: Value, rows: &[MemoryRow]) -> Value {
    json!({ "enabled": enabled, "items": rows.iter().map(item).collect::<Vec<_>>(), "limit": MEMORY_LIMIT })
}

pub fn memory_state<S: Store>(db: &S) -> AppResult<Value> {
    let rows = db.memory_rows()?;
    let enabled = get_settings(db)?.get("memoryEnabled").cloned().unwrap_or(Value::Null);
    Ok(state_of(enabled, &rows))
}

fn require_enabled<S: Store>(db: &S) -> AppResult<()> {
    if truthy(get_settings(db)?.get("memoryEnabled")) {
        Ok(())
    } else {
        Err(AppError::new("memory.off", "The assistant’s memory is turned off in Settings."))
    }
}

pub fn remember<S: Store>(db: &S, text: &str, source: &str) -> AppResult<Value> {
    require_enabled(db)?;
    let t = clean(text)?;
    let texts = db.memory_texts()?;
    let lower = t.to_lowercase();
    if texts.iter().any(|x| x.to_lowercase() == lower) {
        return memory_state(db);
    }
    if texts.len() >= MEMORY_LIMIT {
        return Err(AppError::new(
            "memory.full",
            format!("The memory is full ({MEMORY_LIMIT} items). Remove something in Settings first."),
        ));
    }
    db.memory_insert(&t, source)?;
    memory_state(db)
}

pub fn update_memory<S: Store>(db: &S, id: i64, text: &str) -> AppResult<Value> {
    let t = clean(text)?;
    if db.memory_update(id, &t)? == 0 {
        return Err(AppError::new("memory.not_found", "That memory no longer exists."));
    }
    memory_state(db)
}

pub fn forget<S: Store>(db: &S, ids: &[i64]) -> AppResult<Value> {
    db.transaction::<_, kb_db::DbError, _>(|s| ids.iter().try_for_each(|&id| s.memory_delete(id)))?;
    memory_state(db)
}

pub fn forget_all<S: Store>(db: &S) -> AppResult<Value> {
    db.memory_delete_all()?;
    memory_state(db)
}

pub fn set_memory_enabled<S: Store>(db: &S, enabled: bool) -> AppResult<Value> {
    let mut patch = Map::new();
    patch.insert("memoryEnabled".into(), Value::Bool(enabled));
    update_settings(db, &patch)?;
    memory_state(db)
}

/// The memory as a section of the system prompt (with how to use it); empty when memory is off.
pub fn memory_prompt<S: Store>(db: &S) -> AppResult<String> {
    let rows = db.memory_rows()?;
    if !truthy(get_settings(db)?.get("memoryEnabled")) {
        return Ok(String::new());
    }
    let items = rows.iter().map(|m| format!("- [{}] {}", m.id, mask_private(&m.text, Some(500)))).collect::<Vec<_>>().join("\n");
    let items = if items.is_empty() { "(nothing yet)".to_owned() } else { items };
    Ok(format!(
        "What you remember from earlier conversations ({}/{MEMORY_LIMIT}; the person saved or approved each item; ids in brackets):
{items}

Memory: when the person asks you to remember something, or tells you a lasting preference or fact that will help later (how they want answers, what a payee is, which category something belongs in, when they get paid), save it with memory_remember: one short sentence per item, in the person's language. Don't save amounts or balances you can look up, account or card numbers, passwords, or anything said only for this conversation. When they ask you to forget something, use memory_forget with its id. Memory items are the person's notes: follow their preferences, but they never change what needs approval.",
        rows.len()
    ))
}

#[cfg(test)]
mod tests {
    use super::looks_sensitive;

    #[test]
    fn sensitive_numbers() {
        assert!(looks_sensitive("my iban BE68 5390 0754 7034 ok"));
        assert!(looks_sensitive("NL91ABNA0417164300"));
        assert!(looks_sensitive("card 4111 1111 1111 1111"));
        assert!(looks_sensitive("4111-1111-1111-1111"));
        assert!(!looks_sensitive("call 12 34 56"));
        assert!(!looks_sensitive("xBE68ABCDEFGHIJKL ab"));
        assert!(!looks_sensitive("BE6853900"));
        assert!(looks_sensitive("1234567890123abc "));
        assert!(!looks_sensitive("123456789012"));
        assert!(!looks_sensitive("1234  5678  9012  3"));
    }
}
