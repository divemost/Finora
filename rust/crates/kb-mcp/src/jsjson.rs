//! `JSON.stringify` of JavaScript, for the config file of Claude Desktop: the text Kasboek writes must be the text the
//! TypeScript app writes. The differences to `serde_json` that matter are the order of keys (integer-like keys come first,
//! ascending, as in a JavaScript object) and the form of numbers (`1.0` is `1`, `1e21` is `1e+21`). Strings escape the same
//! characters in both.
use serde_json::{Number, Value};

/// `JSON.stringify(value)` when `indent` is `None`, `JSON.stringify(value, null, indent)` otherwise.
pub fn stringify(value: &Value, indent: Option<usize>) -> String {
    let mut out = String::new();
    write(value, indent, 0, &mut out);
    out
}

/// An array index in the sense of JavaScript: a canonical unsigned integer below 2^32 - 1.
fn array_index(key: &str) -> Option<u32> {
    let n: u32 = key.parse().ok()?;
    (n != u32::MAX && n.to_string() == key).then_some(n)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn pretty_text_is_what_javascript_writes() {
        let v = parse(r#"{"b":[],"a":{},"c":[1,{"d":null}],"e":"x\u0001\u007fé\n"}"#);
        assert_eq!(
            stringify(&v, Some(2)),
            "{\n  \"b\": [],\n  \"a\": {},\n  \"c\": [\n    1,\n    {\n      \"d\": null\n    }\n  ],\n  \"e\": \"x\\u0001\u{7f}\u{e9}\\n\"\n}"
        );
        assert_eq!(stringify(&v, None), "{\"b\":[],\"a\":{},\"c\":[1,{\"d\":null}],\"e\":\"x\\u0001\u{7f}\u{e9}\\n\"}");
    }

    #[test]
    fn integer_like_keys_come_first_in_ascending_order() {
        let v = parse(r#"{"b":1,"10":2,"a":3,"2":4,"01":5,"4294967295":6}"#);
        assert_eq!(stringify(&v, None), r#"{"2":4,"10":2,"b":1,"a":3,"01":5,"4294967295":6}"#);
    }

    #[test]
    fn numbers_read_like_javascript_prints_them() {
        let text: Vec<String> =
            ["1.0", "-0", "0.5", "1e21", "1e-7", "1234567890123456789012", "1.5e300", "0.000001", "9007199254740993", "-2.50"]
                .iter()
                .map(|t| number(parse(t).as_number().unwrap()))
                .collect();
        assert_eq!(text, ["1", "0", "0.5", "1e+21", "1e-7", "1.2345678901234568e+21", "1.5e+300", "0.000001", "9007199254740992", "-2.5"]);
    }
}
