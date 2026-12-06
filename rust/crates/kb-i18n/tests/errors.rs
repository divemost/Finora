//! The error texts: every code a person can see has a text in all 8 languages, with the "Code: …" line and the generic text, and none names the app.
use kb_i18n::{Catalog, LANGUAGES};

/// Keys (`errors.<code>`) whose text in a language other than English is still the English one, waiting for the translator.
/// Remove a key here when it is translated: the test below fails for a key that is listed but already translated.
const PENDING: &[&str] = &["update_signature_missing", "update_signature_invalid", "update_signature_mismatch"];

/// Whether a text names an app it may not. The texts of the move from Kasboek (`errors.move_*`) may name Kasboek as the source,
/// spelled exactly so; no text names Finora.
fn app_names(key: &str, text: &str) -> bool {
    let t = text.to_lowercase();
    if key.starts_with("errors.move_") {
        return t.contains("finora") || t.matches("kasboek").count() != text.matches("Kasboek").count();
    }
    t.contains("finora") || t.contains("kasboek")
}

fn keys() -> Vec<String> {
    let mut keys: Vec<String> = kb_core::error_codes::all()
        .map(|(code, _)| code)
        .filter(|c| !kb_core::error_codes::ai_only(c))
        .map(|c| format!("errors.{}", c.replace('.', "_")))
        .collect();
    keys.extend(["errors.unknown".to_owned(), "errors.codeLine".to_owned()]);
    keys.sort();
    keys
}

#[test]
fn every_code_has_a_text_in_every_language_without_the_app_name() {
    let keys = keys();
    assert!(keys.len() > 150, "only {} keys", keys.len());
    for lang in LANGUAGES {
        let cat = Catalog::new(lang);
        for key in &keys {
            let text = cat.tv(
                key,
                &[
                    ("ai", "A"),
                    ("name", "Touch ID"),
                    ("aiCompany", "C"),
                    ("code", "AUTH-013"),
                    ("detail", ""),
                    ("status", "500"),
                    ("limit", "50"),
                    ("max", "300"),
                    ("version", "0.2.0"),
                    ("exitCode", "1603"),
                ],
            );
            assert_ne!(&text, key, "{lang} {key} is missing");
            assert!(!text.trim().is_empty(), "{lang} {key} is empty");
            assert!(!app_names(key, &text), "{lang} {key} names the app: {text}");
            assert!(!text.contains("{{"), "{lang} {key} has a placeholder nobody fills: {text}");
        }
    }
}

#[test]
fn the_code_line_shows_the_code() {
    for lang in LANGUAGES {
        let line = Catalog::new(lang).tv("errors.codeLine", &[("code", "AUTH-013")]);
        assert!(line.contains("AUTH-013"), "{lang}: {line}");
    }
}

#[test]
fn untranslated_texts_are_exactly_the_pending_ones() {
    let en = Catalog::new("en");
    for lang in LANGUAGES.iter().filter(|l| **l != "en") {
        let cat = Catalog::new(lang);
        for key in keys().iter().filter(|k| *k != "errors.codeLine") {
            let same = cat.t(key) == en.t(key);
            let short = key.strip_prefix("errors.").unwrap();
            assert_eq!(
                same,
                PENDING.contains(&short),
                "{lang} {key}: {}",
                if same { "still English, add it to PENDING" } else { "translated, remove it from PENDING" }
            );
        }
    }
}
