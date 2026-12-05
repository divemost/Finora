use super::*;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

fn en() -> Catalog {
    Catalog::new("en")
}

#[test]
fn a_registered_error_gets_its_text_and_code() {
    let v = error_view(&en(), None, &AppError::new("auth.device_failed", "The device check failed."));
    assert_eq!(v.code, "AUTH-005");
    assert!(!v.text.contains("The device check failed."), "{}", v.text);
    let shown = v.shown(&en());
    assert_eq!(shown, format!("{}\nError code: AUTH-005", v.text));
}

#[test]
fn a_wrong_password_or_code_has_no_code_line_and_so_no_report_button() {
    let v = error_view(&en(), None, &AppError::new("auth.failed", "Wrong password."));
    assert_eq!(v.code, "AUTH-013");
    assert!(v.text.contains("password, code or recovery key"), "{}", v.text);
    assert_eq!(v.shown(&en()), v.text);
}

#[test]
fn unknown_and_failed_operations_get_the_generic_text_and_never_the_message() {
    let generic = en().t("errors.unknown");
    let secret = "no such table: transactions (NL91ABNA0417164300)";
    let unknown = error_view(&en(), None, &AppError::new("made.up", secret));
    assert_eq!((unknown.text.as_str(), unknown.code.as_str()), (generic.as_str(), "GEN-000"));
    let failed = error_view(&en(), None, &AppError::new("op.failed", secret));
    assert_eq!((failed.text.as_str(), failed.code.as_str()), (generic.as_str(), "GEN-001"));
    assert!(!failed.shown(&en()).contains("transactions"));
}

#[test]
fn an_operation_that_is_not_ported_names_the_operation() {
    let core = error_view(&en(), None, &AppError::new("op.not_ported", "The operation export.pdf is not ported to the native app yet."));
    let service = error_view(&en(), None, &AppError::new("op.not_ported", "update.check is not ported to the native app yet."));
    assert_eq!(core.text, en().tv("native.opNotPorted", &[("op", "export.pdf")]));
    assert_eq!(service.text, en().tv("native.opNotPorted", &[("op", "update.check")]));
    assert_eq!(core.code, "GEN-006");
}

#[test]
fn the_assistant_failure_has_a_text_per_kind_and_the_names_of_the_assistant() {
    let mut e = AppError::new("assistant.failed", "401 from the provider");
    e.details = Some(json!({ "kind": "auth", "status": 401, "message": "bad key" }));
    let v = error_view(&en(), Some(("Mistral", "")), &e);
    assert!(v.text.starts_with("Mistral did not accept the API key (bad key)"), "{}", v.text);
    assert_eq!(v.code, "AI-007");
    let plain = error_view(&en(), Some(("Mistral", "")), &AppError::new("assistant.failed", "x"));
    assert_eq!(plain.text, en().tv("errors.assistant_failed", &[("ai", "Mistral")]));
}

#[test]
fn texts_with_a_limit_get_the_constants_of_the_memory() {
    let v = error_view(&en(), None, &AppError::new("memory.full", "full"));
    assert!(v.text.contains("(50 items)"), "{}", v.text);
    let v = error_view(&en(), None, &AppError::new("memory.too_long", "long"));
    assert!(v.text.contains("300 characters"), "{}", v.text);
}

#[test]
fn every_language_shows_a_code_line() {
    for lang in kb_i18n::LANGUAGES {
        let cat = Catalog::new(lang);
        let shown = error_view(&cat, None, &AppError::new("auth.device_failed", "")).shown(&cat);
        assert!(shown.contains("AUTH-005") && !shown.contains("errors."), "{lang}: {shown}");
    }
}

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            sources(&path, out);
        } else if name.ends_with(".rs") && !name.starts_with("test") && name != "flow.rs" {
            out.push(path);
        }
    }
}

/// A screen never shows the English message of the core: the text comes from `error_view`, the one place that reads it.
#[test]
fn no_screen_shows_the_message_of_an_error_directly() {
    let direct = ["e", "err", "error"];
    let mut files = Vec::new();
    sources(&Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut files);
    assert!(files.len() > 20);
    for file in files.iter().filter(|f| !f.ends_with("errors.rs") && !f.to_string_lossy().contains("/tests")) {
        for (n, line) in fs::read_to_string(file).unwrap().lines().enumerate() {
            let hit = direct.iter().any(|name| {
                line.contains(&format!(" {name}.message"))
                    || line.contains(&format!("({name}.message"))
                    || line.contains(&format!("&{name}.message"))
            });
            assert!(!hit || line.trim_start().starts_with("//"), "{}:{} shows an error message directly: {line}", file.display(), n + 1);
        }
    }
}

fn view_in(ctx: Ctx, code: &str) -> ErrorView {
    error_view_in(&en(), None, "Touch ID", Some(ctx), &AppError::new(code, "x"))
}

#[test]
fn a_wrong_credential_gets_the_words_of_the_screen_it_happened_on() {
    let text = |ctx, code| view_in(ctx, code).text;
    let cat = en();
    let unlock = |two_factor, device| Ctx::Unlock { two_factor, device, backup: false };
    assert_eq!(text(unlock(true, false), "auth.failed"), cat.t("auth.wrongPasswordOrCode"));
    assert_eq!(text(unlock(false, false), "auth.failed"), cat.t("auth.wrongPassword"));
    assert_eq!(text(unlock(true, true), "auth.failed"), cat.t("auth.wrongCode"));
    assert_eq!(text(Ctx::Recovery, "auth.failed"), cat.t("auth.wrongRecoveryKey"));
    assert_eq!(text(Ctx::Reauth { backup: false }, "auth.failed"), cat.t("auth.wrongPassword"));
    assert_eq!(text(Ctx::TotpOff, "auth.failed"), cat.t("auth.wrongCode"));
    assert_eq!(text(Ctx::TotpSetup, "auth.failed"), cat.t("auth.wrongCodeSetup"));
    let file = |recovery| Ctx::Import { two_factor: true, recovery };
    assert_eq!(text(file(true), "transfer.wrong_credentials"), cat.t("auth.wrongRecoveryKeyFile"));
    assert_eq!(text(file(false), "transfer.wrong_credentials"), cat.t("errors.transfer_wrong_credentials"));
    // The code stays the registered one, and what the screen does not know keeps the general text.
    assert_eq!(view_in(unlock(true, false), "auth.failed").code, "AUTH-013");
    assert_eq!(text(unlock(true, false), "auth.throttled"), cat.t("errors.auth_throttled"));
}

#[test]
fn the_device_errors_name_the_device_in_use() {
    for (code, public) in
        [("auth.device_failed", "AUTH-005"), ("auth.device_unavailable", "AUTH-009"), ("auth.device_cancelled", "AUTH-029")]
    {
        let v = error_view_in(&en(), None, "Touch ID", None, &AppError::new(code, "x"));
        assert_eq!(v.code, public);
        assert!(v.text.contains("Touch ID") && !v.text.contains("Windows Hello"), "{code}: {}", v.text);
    }
}

#[test]
fn a_failed_device_check_offers_the_password_only_when_there_is_one() {
    let with = view_in(Ctx::Unlock { two_factor: false, device: true, backup: true }, "auth.device_failed");
    assert_eq!(with.text, en().tv("auth.deviceFailedPassword", &[("name", "Touch ID")]));
    assert!(with.text.contains("use your password") && !with.text.contains("recovery key"), "{}", with.text);
    assert_eq!(with.code, "AUTH-005");
    let without = view_in(Ctx::Unlock { two_factor: false, device: true, backup: false }, "auth.device_failed");
    assert!(without.text.contains("recovery key"), "{}", without.text);
}

#[test]
fn a_device_check_that_did_not_confirm_points_to_the_backup_field_of_the_page() {
    let with = view_in(Ctx::Reauth { backup: true }, "auth.device_failed");
    assert_eq!(with.text, en().tv("auth.deviceFailedReauth", &[("name", "Touch ID")]));
    assert!(with.text.contains("above") && with.text.contains("Touch ID"), "{}", with.text);
    assert_eq!(with.code, "AUTH-005");
    let without = view_in(Ctx::Reauth { backup: false }, "auth.device_failed");
    assert_ne!(without.text, with.text);
}

#[test]
fn an_update_failure_is_told_in_words_with_its_values_and_its_code() {
    let msi = update_error_view(&en(), "update.msi_failed", &json!({ "version": "0.31.0", "exitCode": "1603" }));
    assert_eq!(msi.code, "UPD-024");
    assert!(msi.text.contains("0.31.0") && msi.text.contains("1603") && !msi.text.contains("{{"), "{}", msi.text);
    assert!(msi.shown(&en()).ends_with("Error code: UPD-024"));
    let http = update_error_view(&en(), "update.download_status", &json!({ "status": "404" }));
    assert_eq!(http.code, "UPD-030");
    assert!(http.text.contains("404"), "{}", http.text);
    // Without values, nothing is invented; a code without a text, or an unregistered one, is the generic text.
    assert!(update_error_view(&en(), "update.download_stopped", &json!({})).text.contains("download stopped"));
    let generic = en().t("errors.unknown");
    assert_eq!(update_error_view(&en(), "update.made_up", &json!(null)).text, generic);
    assert_eq!(update_error_view(&en(), "op.failed", &json!({})).code, "GEN-001");
}

#[test]
fn every_update_code_has_a_text_in_every_language() {
    let codes = kb_core::error_codes::all().map(|(c, _)| c).filter(|c| c.starts_with("update.")).collect::<Vec<_>>();
    assert!(codes.len() >= 30, "{codes:?}");
    for lang in kb_i18n::LANGUAGES {
        let cat = Catalog::new(lang);
        let generic = cat.t("errors.unknown");
        for code in &codes {
            let v = update_error_view(&cat, code, &json!({ "version": "0.31.0", "exitCode": "1603", "status": "503" }));
            assert_ne!(v.text, generic, "{lang} {code}");
            assert!(v.code.starts_with("UPD-"), "{lang} {code}: {}", v.code);
        }
    }
}
