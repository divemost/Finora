use super::*;
use kb_service::{block_on, AppService, CoreOptions, CoreService, FakeHttp};
use serde_json::json;
use std::sync::Arc;

const FIXTURE: &str = include_str!("../../../../../src/shared/redaction-cases.json");

fn fixed_now() -> i64 {
    1_764_460_800_000
}

fn start(dir: &Path) -> AppLog {
    AppLog::start(Options {
        dir: dir.to_path_buf(),
        version: "1.2.3".into(),
        commit: "native".into(),
        os: "linux".into(),
        arch: "x86_64".into(),
        lang: "nl".into(),
        homes: vec![],
        now_ms: Some(fixed_now),
    })
}

fn lines(file: &Path) -> Vec<Value> {
    std::fs::read_to_string(file).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

/// Every input and every forbidden text of the shared fixture, as one message.
fn fixture_texts() -> (Vec<String>, Vec<String>) {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    // The cases that need the home folders of the test machine are left out: here no home is injected.
    let used: Vec<&Value> = cases.iter().filter(|c| c.get("homes").is_none()).collect();
    let inputs = used.iter().map(|c| c["input"].as_str().unwrap().to_owned()).collect();
    let forbidden = used
        .iter()
        .flat_map(|c| c["forbidden"].as_array().unwrap().iter().map(|f| f.as_str().unwrap().to_owned()))
        // Short pieces ("56", "jan") occur in the fixed text of a line; the long ones are the data.
        .filter(|f| f.len() >= 6)
        .collect();
    (inputs, forbidden)
}

#[test]
fn the_session_start_line_has_the_version_and_the_system() {
    let dir = tempfile::tempdir().unwrap();
    start(dir.path());
    let all = lines(&dir.path().join("app.log"));
    assert_eq!(all.len(), 1);
    assert_eq!(
        all[0],
        json!({"t": "2025-11-30T00:00:00.000Z", "lvl": "info", "ev": "start", "v": "1.2.3", "commit": "native", "os": "linux", "arch": "x86_64", "lang": "nl"})
    );
}

#[test]
fn op_failed_with_the_fixture_data_writes_none_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let log = start(dir.path());
    let (inputs, forbidden) = fixture_texts();
    assert!(forbidden.len() > 10);
    for input in &inputs {
        log.failed("transactions.list", &AppError::new("op.failed", input.as_str()));
    }
    let text = std::fs::read_to_string(dir.path().join("app.log")).unwrap();
    for f in &forbidden {
        assert!(!text.contains(f.as_str()), "the log has {f}");
    }
    let all = lines(&dir.path().join("app.log"));
    assert_eq!(all.len(), inputs.len() + 1);
    assert_eq!(all[1]["lvl"], "error");
    assert_eq!(all[1]["code"], "GEN-001");
    assert_eq!(all[1]["id"], "op.failed");
    assert_eq!(all[1]["op"], "transactions.list");
    assert_eq!(all[1]["area"], "ipc");
}

#[test]
fn a_registered_code_is_a_warning_and_an_unregistered_one_an_error() {
    let dir = tempfile::tempdir().unwrap();
    let log = start(dir.path());
    log.failed("auth.unlock", &AppError::new("auth.failed", "Wrong password."));
    log.failed("auth.unlock", &AppError::new("nobody.registered.this", "x"));
    let all = lines(&dir.path().join("app.log"));
    assert_eq!((all[1]["lvl"].as_str(), all[1]["code"].as_str()), (Some("warn"), Some(error_codes::public("auth.failed"))));
    assert_eq!(
        (all[2]["lvl"].as_str(), all[2]["code"].as_str(), all[2]["id"].as_str()),
        (Some("error"), Some("GEN-000"), Some("nobody.registered.this"))
    );
}

#[test]
fn only_the_name_of_a_known_operation_is_logged() {
    let dir = tempfile::tempdir().unwrap();
    let log = start(dir.path());
    log.failed("Albert Heijn", &AppError::new("op.failed", "x"));
    log.failed("accounts.list", &AppError::new("op.failed", "x"));
    let all = lines(&dir.path().join("app.log"));
    assert!(all[1].get("op").is_none());
    assert_eq!(all[2]["op"], "accounts.list");
}

#[test]
fn the_home_folder_given_is_taken_out() {
    let dir = tempfile::tempdir().unwrap();
    let log = AppLog::start(Options { homes: vec!["/srv/Jan Jansen".into()], ..options(dir.path()) });
    log.event(Event { lvl: Level::Warn, area: "sync", code: None, op: None, err: Some("cannot read /srv/Jan Jansen/x/y") });
    let text = std::fs::read_to_string(dir.path().join("app.log")).unwrap();
    assert!(!text.contains("Jansen"), "{text}");
}

fn options(dir: &Path) -> Options {
    Options {
        dir: dir.to_path_buf(),
        version: "1".into(),
        commit: "c".into(),
        os: "linux".into(),
        arch: "x".into(),
        lang: "en".into(),
        homes: vec![],
        now_ms: Some(fixed_now),
    }
}

#[test]
fn an_entry_is_cut_to_one_kilobyte_and_a_message_to_300_characters() {
    let dir = tempfile::tempdir().unwrap();
    let log = start(dir.path());
    log.event(Event { lvl: Level::Error, area: "ipc", code: Some(&"x".repeat(500)), op: None, err: Some(&"é".repeat(5000)) });
    let text = std::fs::read_to_string(dir.path().join("app.log")).unwrap();
    for line in text.lines() {
        assert!(line.len() < ENTRY_BYTES);
    }
    let all = lines(&dir.path().join("app.log"));
    assert!(all[1]["msg"].as_str().unwrap().chars().count() <= 300);
    assert_eq!(all[1]["id"].as_str().unwrap().len(), 64);
}

#[test]
fn the_log_is_moved_to_app_1_at_512_kb_and_the_two_files_stay_under_1_mb() {
    let dir = tempfile::tempdir().unwrap();
    let log = start(dir.path());
    let message = "x".repeat(300);
    for _ in 0..2000 {
        log.event(Event { lvl: Level::Warn, area: "ipc", code: Some("auth.failed"), op: Some("auth.unlock"), err: Some(&message) });
    }
    let size = |name: &str| std::fs::metadata(dir.path().join(name)).unwrap().len();
    assert!(size("app.1.log") >= ROTATE_BYTES, "the old log was kept");
    assert!(size("app.log") < ROTATE_BYTES + ENTRY_BYTES as u64);
    assert!(size("app.log") + size("app.1.log") < 1024 * 1024 + 2 * ENTRY_BYTES as u64);
    // The second rotation replaces app.1.log.
    for _ in 0..2000 {
        log.event(Event { lvl: Level::Warn, area: "ipc", code: Some("auth.failed"), op: None, err: Some(&message) });
    }
    assert!(size("app.log") + size("app.1.log") < 1024 * 1024 + 2 * ENTRY_BYTES as u64);
}

#[cfg(unix)]
#[test]
fn files_are_0600_and_the_folder_0700_and_an_old_file_is_restricted() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let logs = dir.path().join("logs");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    std::fs::create_dir(&logs).unwrap();
    std::fs::write(logs.join("app.log"), "old\n").unwrap();
    std::fs::set_permissions(logs.join("app.log"), std::fs::Permissions::from_mode(0o644)).unwrap();
    let log = start(&logs);
    assert_eq!(mode(&logs.join("app.log")), 0o600);
    let fresh = dir.path().join("fresh").join("logs");
    let log2 = start(&fresh);
    assert_eq!(mode(&fresh), 0o700);
    assert_eq!(mode(&fresh.join("app.log")), 0o600);
    for _ in 0..2000 {
        log2.event(Event { lvl: Level::Warn, area: "ipc", code: None, op: None, err: Some(&"x".repeat(300)) });
    }
    assert_eq!(mode(&fresh.join("app.log")), 0o600);
    assert_eq!(mode(&fresh.join("app.1.log")), 0o600);
    drop(log);
}

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_moved_or_emptied_stops_the_log_for_the_session() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let log = start(dir.path());
    std::fs::write(dir.path().join("app.log"), vec![b'x'; ROTATE_BYTES as usize + 10]).unwrap();
    log.state.lock().unwrap().size = ROTATE_BYTES + 10;
    // app.1.log is a folder that has something in it (a file can't replace it) and app.log can't be written.
    std::fs::create_dir_all(dir.path().join("app.1.log/in")).unwrap();
    std::fs::set_permissions(dir.path().join("app.log"), std::fs::Permissions::from_mode(0o444)).unwrap();
    let before = std::fs::metadata(dir.path().join("app.log")).unwrap().len();
    log.event(Event { lvl: Level::Warn, area: "ipc", code: None, op: None, err: Some("a") });
    std::fs::set_permissions(dir.path().join("app.log"), std::fs::Permissions::from_mode(0o600)).unwrap();
    log.event(Event { lvl: Level::Warn, area: "ipc", code: None, op: None, err: Some("b") });
    assert_eq!(std::fs::metadata(dir.path().join("app.log")).unwrap().len(), before);
}

#[test]
fn a_failed_operation_of_the_service_is_logged_and_nothing_is_sent() {
    let dir = tempfile::tempdir().unwrap();
    let log = Arc::new(start(&dir.path().join("logs")));
    let http = Arc::new(FakeHttp::new(vec![]));
    let mut options = CoreOptions::new(dir.path().to_path_buf());
    options.op_log = log;
    options.http = http.clone();
    let service = CoreService::open(options).unwrap();
    let answer = block_on(service.invoke("accounts.list", json!({"name": "Albert Heijn NL91ABNA0417164300"})));
    let error = answer.unwrap_err();
    let answer2 = block_on(service.invoke("auth.unlock", json!({"password": "hunter2 hunter2"})));
    assert!(answer2.is_err());
    service.shutdown(std::time::Duration::from_secs(5));
    let text = std::fs::read_to_string(dir.path().join("logs/app.log")).unwrap();
    let all = lines(&dir.path().join("logs/app.log"));
    assert!(all.len() >= 3, "{text}");
    assert_eq!(all[1]["id"], error.code.as_str());
    assert_eq!(all[1]["code"], error_codes::public(&error.code));
    assert_eq!(all[1]["op"], "accounts.list");
    for secret in ["Albert", "NL91", "hunter2"] {
        assert!(!text.contains(secret), "{text}");
    }
    assert!(http.requests().is_empty());
}
