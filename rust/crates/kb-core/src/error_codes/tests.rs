use super::*;
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

fn crates_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates dir").to_path_buf()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).expect("readable source folder") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn well_formed_unique_and_the_general_codes() {
    let shape = Regex::new(r"^[A-Z]+-[0-9]{3}$").unwrap();
    let mut seen = HashSet::new();
    for (code, number) in all() {
        assert!(shape.is_match(number), "{code}: {number} is not AREA-NNN");
        assert!(seen.insert(number), "{number} is assigned twice");
        assert_ne!(number, UNREGISTERED, "{code}: GEN-000 is for codes that are not registered");
    }
    assert_eq!(public("op.failed"), "GEN-001");
    assert_eq!(public("no.such_code"), "GEN-000");
    assert_eq!(public(""), "GEN-000");
    for code in &registry().ai_only {
        assert!(registry().codes.contains_key(code), "aiOnly code {code} is not registered");
    }
    assert!(ai_only("op.unknown") && !ai_only("auth.failed"));
}

#[test]
fn registry_holds_every_code_of_the_shared_copy_with_the_same_number() {
    let path = crates_dir().join("../../src/shared/error-codes.json");
    let shared: Value = serde_json::from_str(&fs::read_to_string(&path).expect("src/shared/error-codes.json")).unwrap();
    let mut count = 0;
    for (code, number) in shared.as_object().unwrap() {
        if code == "aiOnly" {
            for ai in number.as_array().unwrap() {
                assert!(ai_only(ai.as_str().unwrap()), "{ai} is aiOnly in src/shared but not here");
            }
            continue;
        }
        count += 1;
        assert_eq!(public(code), number.as_str().unwrap(), "{code} has another number than in src/shared/error-codes.json");
    }
    assert!(count > 150, "only {count} shared codes");
}

/// The codes the Rust sources raise: `…Error::new("code", …)`, the `error("code", …)` / `failed("code", …)` helpers, `code: "code"` and
/// the `code()` tables of the storage, crypto and transfer errors.
#[test]
fn every_raised_code_is_registered() {
    let raise = Regex::new(r#"(?:Error::new|\berror|\bfailed|\bfail)\(\s*"([a-z_]+\.[a-z_0-9]+)""#).unwrap();
    let field = Regex::new(r#"code:\s*"([a-z_]+\.[a-z_0-9]+)""#).unwrap();
    let table = Regex::new(r#"=>\s*"([a-z_]+\.[a-z_0-9]+)""#).unwrap();
    let mut files = Vec::new();
    for krate in fs::read_dir(crates_dir()).unwrap() {
        let src = krate.unwrap().path().join("src");
        if src.is_dir() {
            rust_files(&src, &mut files);
        }
    }
    let tables: Vec<PathBuf> =
        ["kb-db/src/error.rs", "kb-crypto/src/error.rs", "kb-crypto/src/transfer.rs"].iter().map(|p| crates_dir().join(p)).collect();
    let mut found = BTreeSet::new();
    for file in &files {
        let text = fs::read_to_string(file).unwrap();
        for re in [&raise, &field] {
            found.extend(re.captures_iter(&text).map(|c| c[1].to_owned()));
        }
        if tables.iter().any(|t| t == file) {
            found.extend(table.captures_iter(&text).map(|c| c[1].to_owned()));
        }
    }
    for code in ["auth.failed", "db.engine", "crypto.kdf", "transfer.not_finora", "update.helper_failed", "job.cancelled"] {
        assert!(found.contains(code), "the scan does not find {code}: it is broken");
    }
    let missing: Vec<&String> = found.iter().filter(|c| public(c) == UNREGISTERED).collect();
    assert!(missing.is_empty(), "raised codes without a number in error_codes.json: {missing:?}");
}

#[test]
fn a_public_code_is_found_in_an_error_text() {
    assert!(is_public("AUTH-013") && is_public("GEN-000") && !is_public("AUTH-999"));
    assert_eq!(code_in("Something went wrong.\nCode: AUTH-013"), Some("AUTH-013"));
    assert_eq!(code_in("(GEN-001)"), Some("GEN-001"));
    // Not registered, not a code, or part of a longer word.
    assert_eq!(code_in("UTF-800 and nothing else"), None);
    assert_eq!(code_in("XAUTH-013 AUTH-0133 AUTH-01"), None);
    assert_eq!(code_in("AUTH-999 then AUTH-013"), Some("AUTH-013"));
    assert_eq!(code_in(""), None);
}
