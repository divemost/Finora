//! `precheck` of src/main/assistant/tools.ts: a tool call's input is checked against the schema of its tool before the person is
//! asked to approve it, so nobody is asked about a call that would fail anyway. The TypeScript checks the zod schema of the
//! operation; here the JSON schema the tool is offered with (made from the same zod schema) is walked. The texts follow zod's
//! `prettifyError` for the common mistakes (a missing or unknown field, a wrong type, a value out of range, an unknown option, a text
//! that does not fit its pattern). The operation validates its own input again when it runs, which is the real guard.
use crate::tools::op_for_tool;
use regex::Regex;
use serde_json::Value;

/// Null if the input is valid for the tool, otherwise a message for the model.
pub fn precheck(name: &str, input: &Value) -> Option<String> {
    let Some(def) = op_for_tool(name) else { return Some(format!("Unknown tool {name}.")) };
    let empty = serde_json::json!({});
    let given = if input.is_null() { &empty } else { input };
    let mut issues = Vec::new();
    check(&def.input_schema, given, "", &mut issues);
    if issues.is_empty() {
        return None;
    }
    let pretty: Vec<String> =
        issues.iter().map(|(msg, path)| if path.is_empty() { format!("✖ {msg}") } else { format!("✖ {msg}\n  → at {path}") }).collect();
    Some(format!("Invalid input: {}", pretty.join("\n")))
}

fn kind(v: Option<&Value>) -> &'static str {
    match v {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

fn type_matches(want: &str, v: &Value) -> bool {
    match want {
        "object" => v.is_object(),
        "array" => v.is_array(),
        "string" => v.is_string(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        "number" => v.is_number(),
        "integer" => v.is_number(),
        _ => true,
    }
}

fn number(schema: &Value, key: &str) -> Option<f64> {
    schema.get(key).and_then(Value::as_f64)
}

fn shown(x: f64) -> String {
    if x.fract() == 0.0 && x.abs() < 1e15 {
        format!("{}", x as i64)
    } else {
        x.to_string()
    }
}

fn add(issues: &mut Vec<(String, String)>, path: &str, msg: String) {
    issues.push((msg, path.to_owned()));
}

/// Walks `value` against `schema`, adding what is wrong as `(message, path)`.
fn check(schema: &Value, value: &Value, path: &str, issues: &mut Vec<(String, String)>) {
    if let Some(alternatives) = schema.get("anyOf").and_then(Value::as_array) {
        // `.nullable()`: null is fine, anything else must fit the other alternative.
        if let [a, b] = alternatives.as_slice() {
            let other = match (a.get("type").and_then(Value::as_str), b.get("type").and_then(Value::as_str)) {
                (_, Some("null")) => Some(a),
                (Some("null"), _) => Some(b),
                _ => None,
            };
            if let Some(other) = other {
                if !value.is_null() {
                    check(other, value, path, issues);
                }
                return;
            }
        }
        let fits = alternatives.iter().any(|alt| {
            let mut found = Vec::new();
            check(alt, value, path, &mut found);
            found.is_empty()
        });
        if !fits {
            add(issues, path, "Invalid input".to_owned());
        }
        return;
    }
    if let Some(constant) = schema.get("const") {
        if constant != value {
            add(issues, path, format!("Invalid input: expected {constant}"));
        }
        return;
    }
    if let Some(options) = schema.get("enum").and_then(Value::as_array) {
        if !options.contains(value) {
            let list: Vec<String> = options.iter().map(Value::to_string).collect();
            add(issues, path, format!("Invalid option: expected one of {}", list.join("|")));
        }
        return;
    }
    let want = match schema.get("type") {
        Some(Value::String(t)) => vec![t.as_str()],
        Some(Value::Array(ts)) => ts.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    if !want.is_empty() && !want.iter().any(|t| type_matches(t, value)) {
        let expected = if want[0] == "integer" { "number" } else { want[0] };
        add(issues, path, format!("Invalid input: expected {expected}, received {}", kind(Some(value))));
        return;
    }
    match value {
        Value::Object(map) => {
            let props = schema.get("properties").and_then(Value::as_object);
            if schema.get("additionalProperties") == Some(&Value::Bool(false)) {
                let unknown: Vec<String> =
                    map.keys().filter(|k| props.is_none_or(|p| !p.contains_key(k.as_str()))).map(|k| format!("{k:?}")).collect();
                match unknown.len() {
                    0 => {}
                    1 => add(issues, path, format!("Unrecognized key: {}", unknown[0])),
                    _ => add(issues, path, format!("Unrecognized keys: {}", unknown.join(", "))),
                }
            }
            let required: Vec<&str> =
                schema.get("required").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
            if let Some(props) = props {
                for (key, sub) in props {
                    let at = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
                    match map.get(key) {
                        Some(v) => check(sub, v, &at, issues),
                        None if required.contains(&key.as_str()) => {
                            let declared = sub.get("type").or_else(|| sub.pointer("/anyOf/0/type")).and_then(Value::as_str);
                            let t = declared.map_or("input", |t| if t == "integer" { "number" } else { t });
                            issues.push((format!("Invalid input: expected {t}, received undefined"), at));
                        }
                        None => {}
                    }
                }
            }
            if let Some(extra) = schema.get("additionalProperties").filter(|a| a.is_object()) {
                for (key, v) in map.iter().filter(|(k, _)| props.is_none_or(|p| !p.contains_key(k.as_str()))) {
                    let at = if path.is_empty() { key.clone() } else { format!("{path}.{key}") };
                    check(extra, v, &at, issues);
                }
            }
        }
        Value::Array(items) => {
            if let Some(min) = number(schema, "minItems").filter(|m| (items.len() as f64) < *m) {
                add(issues, path, format!("Too small: expected array to have >={} items", shown(min)));
            }
            if let Some(max) = number(schema, "maxItems").filter(|m| (items.len() as f64) > *m) {
                add(issues, path, format!("Too big: expected array to have <={} items", shown(max)));
            }
            if let Some(item) = schema.get("items").filter(|i| i.is_object()) {
                for (i, v) in items.iter().enumerate() {
                    check(item, v, &format!("{path}[{i}]"), issues);
                }
            }
        }
        Value::String(text) => {
            let len = text.chars().count() as f64;
            if let Some(min) = number(schema, "minLength").filter(|m| len < *m) {
                add(issues, path, format!("Too small: expected string to have >={} characters", shown(min)));
            }
            if let Some(max) = number(schema, "maxLength").filter(|m| len > *m) {
                add(issues, path, format!("Too big: expected string to have <={} characters", shown(max)));
            }
            if let Some(pattern) = schema.get("pattern").and_then(Value::as_str) {
                if Regex::new(pattern).is_ok_and(|re| !re.is_match(text)) {
                    // The month and the date of the contract carry a message of their own.
                    let message = match pattern {
                        r"^\d{4}-(0[1-9]|1[0-2])$" => "Use YYYY-MM.".to_owned(),
                        r"^\d{4}-\d{2}-\d{2}$" => "Use YYYY-MM-DD.".to_owned(),
                        other => format!("Invalid string: must match pattern /{other}/"),
                    };
                    add(issues, path, message);
                }
            }
        }
        Value::Number(n) => {
            let x = n.as_f64().unwrap_or(f64::NAN);
            if want.contains(&"integer") && x.fract() != 0.0 {
                add(issues, path, "Invalid input: expected int, received number".to_owned());
            }
            let bounds =
                [("minimum", true, false), ("exclusiveMinimum", true, true), ("maximum", false, false), ("exclusiveMaximum", false, true)];
            for (key, lower, exclusive) in bounds {
                let Some(limit) = number(schema, key) else { continue };
                let fails = match (lower, exclusive) {
                    (true, false) => x < limit,
                    (true, true) => x <= limit,
                    (false, false) => x > limit,
                    (false, true) => x >= limit,
                };
                if fails {
                    let op = match (lower, exclusive) {
                        (true, false) => ">=",
                        (true, true) => ">",
                        (false, false) => "<=",
                        (false, true) => "<",
                    };
                    add(issues, path, format!("Too {}: expected number to be {op}{}", if lower { "small" } else { "big" }, shown(limit)));
                }
            }
        }
        _ => {}
    }
}
