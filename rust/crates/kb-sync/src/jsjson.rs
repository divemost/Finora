//! What the TypeScript sync code gets from JavaScript for free: `JSON.stringify` (keys that look like array indices come first,
//! `1.0` is `1`), `JSON.parse` of numbers (a whole number is an integer), `String(value)`, and the UTF-16 order of text
//! comparisons. The sync tables store JSON text (`sync_rows`, `sync_pending`, `sync_meta`), and the dump of the parity tests
//! compares that text, so it must be the text the TypeScript app writes.
use serde_json::{Number, Value};
use std::cmp::Ordering;

/// An array index in the sense of JavaScript: a canonical unsigned integer below 2^32 - 1.
fn array_index(key: &str) -> Option<u32> {
    let n: u32 = key.parse().ok()?;
    (n != u32::MAX && n.to_string() == key).then_some(n)
}

/// `JSON.stringify(value)` when `indent` is `None`, `JSON.stringify(value, null, indent)` otherwise.
pub fn stringify(value: &Value, indent: Option<usize>) -> String {
    let mut out = String::new();
    write(value, indent, 0, &mut out);
    out
}

fn write(value: &Value, indent: Option<usize>, depth: usize, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&number(n)),
        Value::String(s) => string(s, out),
        Value::Array(items) => {
            if items.is_empty() {
                return out.push_str("[]");
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(indent, depth + 1, out);
                write(item, indent, depth + 1, out);
            }
            newline(indent, depth, out);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                return out.push_str("{}");
            }
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            // Stable: the other keys stay in the order they were added.
            entries.sort_by_key(|(k, _)| array_index(k).map_or((1, 0), |n| (0, n)));
            out.push('{');
            for (i, (key, item)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(indent, depth + 1, out);
                string(key, out);
                out.push(':');
                if indent.is_some() {
                    out.push(' ');
                }
                write(item, indent, depth + 1, out);
            }
            newline(indent, depth, out);
            out.push('}');
        }
    }
}

fn newline(indent: Option<usize>, depth: usize, out: &mut String) {
    if let Some(width) = indent {
        out.push('\n');
        out.extend(std::iter::repeat_n(' ', width * depth));
    }
}

fn string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

/// `Number::toString` of ECMAScript for what `JSON.parse` makes of the number.
pub fn number(n: &Number) -> String {
    if let Some(i) = n.as_i64().filter(|i| i.unsigned_abs() <= 1 << 53) {
        return i.to_string();
    }
    let x = n.as_f64().unwrap_or(0.0);
    if x == 0.0 {
        return "0".to_owned();
    }
    // Shortest digits that read back as `x`, as `d.ddde<exp>`.
    let sci = format!("{:e}", x.abs());
    let (mantissa, exp) = sci.split_once('e').unwrap_or((&sci, "0"));
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let k = digits.len() as i32;
    let n10 = exp.parse::<i32>().unwrap_or(0) + 1;
    let body = if k <= n10 && n10 <= 21 {
        format!("{digits}{}", "0".repeat((n10 - k) as usize))
    } else if 0 < n10 && n10 <= 21 {
        format!("{}.{}", &digits[..n10 as usize], &digits[n10 as usize..])
    } else if -6 < n10 && n10 <= 0 {
        format!("0.{}{digits}", "0".repeat((-n10) as usize))
    } else {
        let e = n10 - 1;
        let sign = if e < 0 { '-' } else { '+' };
        let head = if k == 1 { digits.clone() } else { format!("{}.{}", &digits[..1], &digits[1..]) };
        format!("{head}e{sign}{}", e.abs())
    };
    if x < 0.0 {
        format!("-{body}")
    } else {
        body
    }
}

/// A number as `JSON.parse(JSON.stringify(x))` gives it: a whole number is an integer (so SQLite's `1.0` and `1` are the same
/// value, as they are for JavaScript).
pub fn js_number(x: f64) -> Value {
    if x.is_finite() && x.fract() == 0.0 && x.abs() < 9.0e15 {
        Value::from(x as i64)
    } else {
        Number::from_f64(x).map_or(Value::Null, Value::Number)
    }
}

/// Makes every whole floating-point number inside `value` an integer.
pub fn normalize(value: &mut Value) {
    match value {
        Value::Number(n) if n.is_f64() => *value = js_number(n.as_f64().unwrap_or(f64::NAN)),
        Value::Array(items) => items.iter_mut().for_each(normalize),
        Value::Object(map) => map.values_mut().for_each(normalize),
        _ => {}
    }
}

/// `JSON.parse` of a text, with whole numbers as integers.
pub fn parse(text: &str) -> Result<Value, serde_json::Error> {
    let mut value: Value = serde_json::from_str(text)?;
    normalize(&mut value);
    Ok(value)
}

/// `String(value)` for what travels in a change: null, a number or a text.
pub fn js_string(value: &Value) -> String {
    match value {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => number(n),
        Value::String(s) => s.clone(),
        other => stringify(other, None),
    }
}

/// `a < b` and friends for JavaScript strings: by UTF-16 code unit.
pub fn cmp16(a: &str, b: &str) -> Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `text.slice(from, to)` in UTF-16 code units (`to` of `None` is the end).
pub fn slice16(text: &str, from: usize, to: Option<usize>) -> String {
    if text.is_ascii() {
        let end = to.unwrap_or(text.len()).min(text.len());
        return text.get(from.min(end)..end).unwrap_or_default().to_owned();
    }
    let units: Vec<u16> = text.encode_utf16().collect();
    let end = to.unwrap_or(units.len()).min(units.len());
    String::from_utf16_lossy(&units[from.min(end)..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_and_key_order_are_javascript_s() {
        let v = parse(r#"{"b":1.0,"10":2,"a":2.50,"2":[1e21,0.000001,-0]}"#).unwrap();
        assert_eq!(stringify(&v, None), r#"{"2":[1e+21,0.000001,0],"10":2,"b":1,"a":2.5}"#);
        assert_eq!(stringify(&v, Some(2)).lines().nth(1).unwrap(), "  \"2\": [");
    }

    #[test]
    fn utf16_helpers() {
        assert_eq!(slice16("héllo wörld", 6, Some(9)), "wör");
        assert_eq!(slice16("abc", 5, None), "");
        assert_eq!(cmp16("\u{ffee}", "\u{10000}"), Ordering::Greater);
        assert_eq!(js_string(&Value::from(5.0)), "5");
    }
}
