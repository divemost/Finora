//! The log and the problem report: Finora's own operations (`log.*`, `report.*`) against a real service in a temporary folder. All
//! data here is invented. The fixture is the shared redaction fixture (`src/shared/redaction-cases.json`).
use kb_core::Actor;
use kb_crypto::slot::Argon2Cost;
use kb_service::report::{ISSUES_NEW_URL, ISSUE_URL_MAX};
use kb_service::{block_on, AppError, AppService, CoreOptions, CoreService, DesktopCall, FakeDesktop};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const PASSWORD: &str = "Tulip-Harbour-Lantern-48";
const FIXTURE: &str = include_str!("../../../../src/shared/redaction-cases.json");
const OWN_OPS: [&str; 5] = ["log.openFolder", "log.save", "report.build", "report.save", "report.openIssue"];

/// The text of the "everything together" case and the values that must never appear in a report.
fn fixture() -> (String, Vec<String>) {
    let cases: Value = serde_json::from_str(FIXTURE).unwrap();
    let case = cases["cases"].as_array().unwrap().iter().find(|c| c["name"] == "everything together").unwrap();
    let mut forbidden: Vec<String> = case["forbidden"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_owned()).collect();
    forbidden.extend(["Heijn".to_owned(), "bank jan".to_owned()]);
    (case["input"].as_str().unwrap().to_owned(), forbidden)
}

struct Harness {
    service: CoreService,
    desktop: Arc<FakeDesktop>,
    dir: tempfile::TempDir,
}

fn harness(answers: Vec<Option<PathBuf>>) -> Harness {
    let dir = tempfile::tempdir().unwrap();
    let desktop = Arc::new(FakeDesktop::new(answers));
    let mut options = CoreOptions::new(dir.path().to_path_buf());
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(Arc::new(ManualClock::new(1_794_650_400_000)));
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.desktop = desktop.clone();
    let service = CoreService::open(options).unwrap();
    block_on(service.invoke("auth.setup", json!({ "mode": "password", "password": PASSWORD }))).unwrap();
    Harness { service, desktop, dir }
}

impl Harness {
    fn data(&self) -> &Path {
        self.dir.path()
    }

    fn call(&self, op: &str, input: Value) -> Result<Value, AppError> {
        block_on(self.service.invoke(op, input))
    }

    /// A log written before redaction existed or by a bug: the report must still not show it. Plus an install.log that is never read.
    fn seed(&self) {
        let (input, _) = fixture();
        std::fs::create_dir_all(self.data().join("logs")).unwrap();
        std::fs::create_dir_all(self.data().join("updates")).unwrap();
        let entries = [
            json!({ "t": "2026-11-29T10:00:00.000Z", "lvl": "info", "ev": "start", "v": "9.9.9", "commit": "abc1234", "os": "linux", "arch": "x64", "lang": "nl" }),
            json!({ "t": "2026-11-29T10:01:00.000Z", "lvl": "warn", "area": "ipc", "code": "AUTH-003", "id": "auth.failed", "op": "auth.unlock", "msg": input, "stack": input, "extra": input }),
        ];
        let lines: Vec<String> = entries.iter().map(Value::to_string).collect();
        std::fs::write(self.data().join("logs").join("app.log"), lines.join("\n") + "\n").unwrap();
        std::fs::write(self.data().join("logs").join("startup.log"), format!("     12 ms  {input}\n")).unwrap();
        std::fs::write(self.data().join("updates").join("helper.log"), format!("2026-11-29T10:02:00Z {input}\n")).unwrap();
        std::fs::write(self.data().join("updates").join("install.log"), "INSTALL-LOG-MARKER\n").unwrap();
    }
}

fn text_of(answer: &Value) -> String {
    answer["text"].as_str().unwrap().to_owned()
}

fn assert_clean(text: &str) {
    for value in fixture().1 {
        assert!(!text.contains(&value), "{value:?} is in the text");
    }
    assert!(!text.contains("INSTALL-LOG-MARKER"));
}

#[test]
fn a_report_has_the_code_and_the_version_and_none_of_the_fixture_values() {
    let h = harness(vec![]);
    h.seed();
    let (input, _) = fixture();
    let text = text_of(&h.call("report.build", json!({ "errorCode": "AUTH-003", "what": input })).unwrap());
    assert!(text.contains("Code: AUTH-003"), "{text}");
    assert!(text.contains("Language: ") && !text.contains("Language: unknown"), "{text}");
    assert!(text.contains("Internal code: auth.failed"));
    assert!(text.contains(&format!("Finora {} (native)", env!("CARGO_PKG_VERSION"))));
    assert!(text.contains("Operation: auth.unlock"));
    assert!(text.contains("Assistant: on") && text.contains("Sync: off") && text.contains("Two-step sign-in: off"));
    assert_clean(&text);
    assert!(text.contains("What happened (written by the person):\n  Failed for [text]"));
}

#[test]
fn the_report_works_while_the_app_is_locked_and_then_knows_less() {
    let h = harness(vec![]);
    h.seed();
    h.call("auth.lock", json!({})).unwrap();
    let text = text_of(&h.call("report.build", json!({ "errorCode": "AUTH-003" })).unwrap());
    assert!(text.contains("Assistant: unknown") && text.contains("Assistant provider: unknown"), "{text}");
    assert!(text.contains("Code: AUTH-003"));
    assert_clean(&text);
}

#[test]
fn the_kept_helper_log_of_the_last_update_is_read_when_the_updates_folder_has_none() {
    let h = harness(vec![]);
    h.seed();
    let kept = h.data().join("updates-last");
    std::fs::create_dir_all(&kept).unwrap();
    std::fs::rename(h.data().join("updates").join("helper.log"), kept.join("helper.log")).unwrap();
    let text = text_of(&h.call("report.build", json!({ "errorCode": "AUTH-003" })).unwrap());
    assert!(text.contains("2026-11-29T10:02:00Z"), "{text}");
    assert_clean(&text);
}

#[test]
fn the_folder_listing_names_only_files_the_app_made_itself() {
    let h = harness(vec![]);
    let safety = h.data().join("safety-backups");
    std::fs::create_dir_all(&safety).unwrap();
    std::fs::write(safety.join("bank jan.csv"), "").unwrap();
    std::fs::write(safety.join("before-import-2026-05-01_080000.finora"), "").unwrap();
    let text = text_of(&h.call("report.build", json!({})).unwrap());
    assert!(text.contains("[other file]"));
    assert!(!text.contains("bank jan"));
    assert!(text.contains("before-import-2026-05-01_080000.finora"));
    assert!(text.contains("Code: none"));
}

#[test]
fn a_log_line_shows_its_fixed_fields_only_when_they_are_plain() {
    let h = harness(vec![]);
    std::fs::create_dir_all(h.data().join("logs")).unwrap();
    let line = json!({ "t": "2026-11-29T10:01:00.000Z", "lvl": "warn", "code": "AUTH-003", "id": "auth.failed", "op": "Jan Jansen NL91ABNA0417164300" });
    std::fs::write(h.data().join("logs").join("app.log"), line.to_string() + "\n").unwrap();
    let text = text_of(&h.call("report.build", json!({ "errorCode": "AUTH-003" })).unwrap());
    assert!(text.contains("Operation: unknown"));
    assert!(!text.contains("NL91") && !text.contains("Jansen"));
}

#[test]
fn only_the_last_200_app_log_lines_are_in_a_report_and_all_of_them_in_the_saved_log() {
    let target = tempfile::tempdir().unwrap();
    let file = target.path().join("log.txt");
    let h = harness(vec![Some(file.clone())]);
    std::fs::create_dir_all(h.data().join("logs")).unwrap();
    let lines: Vec<String> = (0..300)
        .map(|i| json!({ "t": "2026-11-29T10:00:00.000Z", "lvl": "warn", "area": "ipc", "op": format!("op.n{i}") }).to_string())
        .collect();
    std::fs::write(h.data().join("logs").join("app.log"), lines.join("\n") + "\n").unwrap();
    let text = text_of(&h.call("report.build", json!({})).unwrap());
    assert!(text.contains("op.n299") && !text.contains("op.n99\""));
    assert_eq!(h.call("log.save", json!({})).unwrap(), json!({ "saved": true }));
    let saved = std::fs::read_to_string(file).unwrap();
    assert!(saved.contains("op.n299") && saved.contains("op.n0\""));
}

#[test]
fn the_saved_log_is_redacted_and_the_answers_carry_no_path() {
    let target = tempfile::tempdir().unwrap();
    let file = target.path().join("log.txt");
    let h = harness(vec![Some(file.clone()), None]);
    h.seed();
    assert_eq!(h.call("log.save", json!({})).unwrap(), json!({ "saved": true }));
    let saved = std::fs::read_to_string(&file).unwrap();
    assert!(saved.contains("auth.failed"));
    assert_clean(&saved);
    assert_eq!(h.call("log.save", json!({})).unwrap(), json!({ "saved": false }));
    assert!(matches!(&h.desktop.calls()[0], DesktopCall::SaveFile { default_name, .. } if default_name.starts_with("log-")));
}

#[test]
fn the_report_is_saved_where_the_person_chose_and_the_answer_is_only_saved() {
    let target = tempfile::tempdir().unwrap();
    let file = target.path().join("problem.txt");
    let h = harness(vec![Some(file.clone())]);
    h.seed();
    let answer = h.call("report.save", json!({ "errorCode": "AUTH-003", "what": "It went wrong." })).unwrap();
    assert_eq!(answer, json!({ "saved": true }));
    let saved = std::fs::read_to_string(file).unwrap();
    assert!(saved.contains("Code: AUTH-003") && saved.contains("It went wrong."));
    assert_clean(&saved);
}

#[test]
fn the_issue_address_has_the_code_and_version_and_nothing_the_person_wrote() {
    let h = harness(vec![]);
    h.seed();
    let (input, forbidden) = fixture();
    for what in [input, "x".repeat(2000), "word ".repeat(400)] {
        let answer = h.call("report.openIssue", json!({ "errorCode": "AUTH-003", "what": what })).unwrap();
        assert_eq!(answer, json!({ "ok": true }));
        let Some(DesktopCall::OpenUrl(url)) = h.desktop.calls().into_iter().last() else { panic!("no address was opened") };
        assert!(url.len() <= ISSUE_URL_MAX, "{} characters", url.len());
        assert!(url.starts_with(&format!("{ISSUES_NEW_URL}?template=problem-report.yml&")), "{url}");
        assert!(url.contains("title=AUTH-003%20%C2%B7%20"), "{url}");
        assert!(url.contains("&code=AUTH-003&") && url.contains(&format!("&version={}&", env!("CARGO_PKG_VERSION"))));
        let decoded = url.replace("%20", " ");
        for value in forbidden.iter().map(String::as_str).chain(["auth.unlock", "INSTALL-LOG-MARKER", "xxxx", "word word", "what="]) {
            assert!(!decoded.contains(value), "{value:?} is in {url}");
        }
    }
}

#[test]
fn the_issue_address_without_a_code_says_none() {
    let h = harness(vec![]);
    h.call("report.openIssue", json!({})).unwrap();
    let Some(DesktopCall::OpenUrl(url)) = h.desktop.calls().into_iter().last() else { panic!("no address was opened") };
    assert!(url.contains("code=none") && url.contains("title=Problem%20"), "{url}");
}

#[test]
fn the_log_folder_is_opened_without_any_path_in_the_answer() {
    let h = harness(vec![]);
    assert_eq!(h.call("log.openFolder", json!({})).unwrap(), json!({ "ok": true }));
    assert_eq!(h.desktop.calls(), vec![DesktopCall::OpenPath(h.data().join("logs"))]);
}

#[test]
fn a_code_that_is_not_a_code_and_other_bad_input_are_refused() {
    let h = harness(vec![]);
    for input in [
        json!({ "errorCode": "x\"; drop" }),
        json!({ "errorCode": "auth-003" }),
        json!({ "what": "x".repeat(2001) }),
        json!({ "path": "/etc/passwd" }),
        json!({ "errorCode": null }),
    ] {
        for op in ["report.build", "report.save", "report.openIssue"] {
            assert_eq!(h.call(op, input.clone()).unwrap_err().code, "op.invalid_input", "{op} {input}");
        }
    }
    assert_eq!(h.call("log.save", json!({ "path": "/tmp/x" })).unwrap_err().code, "op.invalid_input");
    assert_eq!(h.call("log.openFolder", json!({ "path": "/tmp/x" })).unwrap_err().code, "op.invalid_input");
    assert!(h.desktop.calls().is_empty());
}

#[test]
fn the_operations_are_never_offered_to_the_assistant_or_the_tools() {
    let h = harness(vec![]);
    for op in OWN_OPS {
        for actor in [Actor::Assistant, Actor::System] {
            let refused = block_on(h.service.invoke_as(actor, op, json!({}))).unwrap_err();
            assert_eq!(refused.code, "op.denied", "{op} for {actor:?}");
        }
        assert!(!kb_core::table::OPS.iter().any(|(name, ..)| *name == op), "{op} is in the contract table");
        assert!(!kb_service::SERVICE_OPS.contains(&op), "{op} is counted as a contract operation");
    }
    assert!(h.desktop.calls().is_empty());
    assert!(kb_service::service_table().names().any(|n| n == "report.build"));
}
