use super::*;
use serde_json::Value;

const FIXTURE: &str = include_str!("../../../../../src/shared/redaction-cases.json");

#[test]
fn every_case_of_the_shared_fixture_gives_the_expected_text() {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    assert!(cases.len() >= 40);
    let mut failures = vec![];
    for case in cases {
        let homes: Vec<&str> = case["homes"].as_array().map(|h| h.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
        let out = Redactor::new(&homes).redact(case["input"].as_str().unwrap(), 300);
        if out != case["expected"].as_str().unwrap() {
            failures.push(format!("{}: got {out:?}, expected {}", case["name"], case["expected"]));
        }
        for text in case["forbidden"].as_array().unwrap() {
            if out.contains(text.as_str().unwrap()) {
                failures.push(format!("{}: {out:?} still has {text}", case["name"]));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_text_is_cut_to_the_given_length_after_redacting_it() {
    let r = Redactor::new::<&str>(&[]);
    assert_eq!(r.redact(&"x".repeat(500), 300).chars().count(), 300);
    assert_eq!(r.redact(&"x".repeat(5000), 2048).chars().count(), 2048);
    assert!(!r.redact(&format!("{} NL91ABNA0417164300", "x".repeat(295)), 300).contains("NL91"));
}

#[test]
fn a_huge_text_does_not_slow_it_down() {
    let r = Redactor::new::<&str>(&[]);
    let texts = [
        "/a b c d e f/".repeat(20000),
        "1.1.1,1 ".repeat(20000),
        "a'".repeat(32768),
        "a\"".repeat(32768),
        "a`".repeat(32768),
        "xpassword:".repeat(6000),
        "1,2345 ".repeat(9000),
        "\u{FEFF}".repeat(60000),
    ];
    for text in &texts {
        let start = std::time::Instant::now();
        r.redact(text, 2048);
        // The TypeScript takes a few milliseconds; the bound is for a debug build on a slow machine.
        assert!(start.elapsed().as_millis() < 500, "{:?} took {:?}", &text[..8], start.elapsed());
    }
}

#[test]
fn a_letter_only_run_is_not_a_secret() {
    assert_eq!(Redactor::new::<&str>(&[]).redact("abcdefghijklmnopqrstuvwxyz", 300), "abcdefghijklmnopqrstuvwxyz");
}
