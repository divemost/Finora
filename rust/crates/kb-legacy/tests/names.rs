//! Kasboek's names stay in one place: the sources of the crates and of the app (Rust and Slint) don't spell them, except
//! this crate and two places that have a reason (below). Everything else goes through `kb-legacy`. Comment lines may name the
//! old app (they explain); code and strings may not.
use std::path::{Path, PathBuf};

/// Not scanned: a list of file extensions the log redaction recognises, and a test that no text names an app.
const ALLOWED: [&str; 2] = ["crates/kb-core/src/redact.rs", "apps/finora/src/report/tests.rs"];

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, out);
        } else if matches!(path.extension().and_then(|e| e.to_str()), Some("rs" | "slint")) {
            out.push(path);
        }
    }
}

/// Whether a line other than a comment line has the name.
fn names_the_old_app(source: &str) -> bool {
    source.lines().any(|line| !line.trim_start().starts_with("//") && line.to_lowercase().contains("kasboek"))
}

#[test]
fn the_old_names_are_spelled_in_kb_legacy_only() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root.join("crates")).unwrap() {
        let src = entry.unwrap().path().join("src");
        if src.is_dir() {
            sources(&src, &mut files);
        }
    }
    for dir in ["apps/finora/src", "apps/finora/ui"] {
        sources(&root.join(dir), &mut files);
    }
    assert!(files.len() > 100, "the scan found only {} files", files.len());
    let mut found = Vec::new();
    for file in files {
        let relative = file.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        let allowed = relative.starts_with("crates/kb-legacy/src/") || ALLOWED.contains(&relative.as_str());
        if !allowed && names_the_old_app(&std::fs::read_to_string(&file).unwrap()) {
            found.push(file.display().to_string());
        }
    }
    assert!(found.is_empty(), "the old name appears in: {found:?}");
}
