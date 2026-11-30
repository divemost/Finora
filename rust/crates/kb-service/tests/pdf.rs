//! `import.analyzePdf` and `import.pdfCancel` through the service with the real reader process (the dev driver `kb-pdf-cli`, which
//! is `--pdf-reader` of the app without the window): the statement, its progress events, the session it opens and commits, the
//! refusals before the read, the error codes of a bad file, one read at a time, Cancel, the lock, and a reader that cannot start.
//! Everything here is invented; no PDF text is printed. The app's own binary is tested in apps/finora/tests/pdf_reader.rs.
use kb_crypto::slot::Argon2Cost;
use kb_service::{block_on, AppError, AppEvent, AppService, CoreOptions, CoreService};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

#[path = "../../kb-pdf/tests/support/mod.rs"]
mod support;
use support::*;

const PASSWORD: &str = "Tulip-Harbour-Lantern-48";

/// `kb-pdf-cli`, built with the dev driver feature next to the test binaries (once).
fn reader() -> &'static Path {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        // The test binary is in `<profile>/deps/` or deeper (`<profile>/build/<package>/<hash>/`): the profile folder is the
        // first folder inside the target folder (the first one above with a `CACHEDIR.TAG`).
        let test_exe = std::env::current_exe().unwrap();
        let target = test_exe.ancestors().skip(1).find(|dir| dir.join("CACHEDIR.TAG").is_file());
        let target = target.unwrap_or_else(|| panic!("no cargo target folder (CACHEDIR.TAG) above {}", test_exe.display()));
        let profile = test_exe.strip_prefix(target).unwrap().components().next().unwrap();
        let profile_dir = target.join(profile);
        let exe = profile_dir.join(format!("kb-pdf-cli{}", std::env::consts::EXE_SUFFIX));
        let mut build = Command::new(env!("CARGO"));
        build.args(["build", "--quiet", "-p", "kb-pdf", "--features", "parity", "--bin", "kb-pdf-cli"]);
        if profile_dir.file_name().is_some_and(|n| n == "release") {
            build.arg("--release");
        }
        // Bounded: a build that never ends must fail the tests, not hold the run until the CI step limit. CI builds the reader
        // in an earlier step, so this is a no-op there; the limit is for a cold build on a slow machine.
        let mut child = build.spawn().expect("cargo");
        let deadline = Instant::now() + Duration::from_secs(20 * 60);
        let status = loop {
            if let Some(status) = child.try_wait().expect("cargo") {
                break status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("building kb-pdf-cli took more than 20 minutes");
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        assert!(status.success(), "building kb-pdf-cli failed");
        assert!(exe.exists(), "{} was not built", exe.display());
        exe
    })
}

struct Rig {
    service: CoreService,
    _dir: tempfile::TempDir,
    events: Arc<Mutex<Vec<AppEvent>>>,
}

fn rig(reader: Option<PathBuf>) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let mut options = CoreOptions::new(dir.path().to_path_buf());
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(Arc::new(ManualClock::new(1_794_650_400_000)));
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.pdf_reader = reader;
    let service = CoreService::open(options).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    service.subscribe(Arc::new(move |e| sink.lock().unwrap().push(e)));
    call(&service, "auth.setup", json!({ "mode": "password", "password": PASSWORD })).unwrap();
    let account = json!({ "name": "Checking", "bank": "Invented Bank", "iban": "BE68 5390 0754 7034", "currency": "EUR" });
    call(&service, "accounts.create", account).unwrap();
    Rig { service, _dir: dir, events }
}

fn call(service: &CoreService, op: &str, input: Value) -> Result<Value, AppError> {
    block_on(service.invoke(op, input))
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

fn analyze(rig: &Rig, bytes: &[u8]) -> Result<Value, AppError> {
    call(&rig.service, "import.analyzePdf", json!({ "fileName": "statement.pdf", "contentBase64": base64(bytes), "accountId": 1 }))
}

fn statement() -> Vec<u8> {
    make_pdf(&statement_pages(), &Opts::default())
}

fn progress(rig: &Rig) -> Vec<(u64, u64)> {
    rig.events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            AppEvent::Other(v) if v["type"] == "import.pdfProgress" => Some((v["page"].as_u64()?, v["pages"].as_u64()?)),
            _ => None,
        })
        .collect()
}

/// A reader that is a shell script (Linux and macOS): says one page, then waits for the file to be gone.
#[cfg(unix)]
fn slow_reader(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join("slow-reader");
    std::fs::write(&path, "#!/bin/sh\nprintf '{\"progress\":{\"page\":1,\"pages\":3}}\\n'\nexec sleep 30\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[cfg(unix)]
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_statement_is_read_in_the_reader_process_and_opens_a_session_that_commits() {
    let rig = rig(Some(reader().to_path_buf()));
    let preview = analyze(&rig, &statement()).unwrap();
    assert_eq!(progress(&rig), vec![(1, 3), (2, 3), (3, 3)]);
    assert_eq!(preview["fileKind"], "pdf");
    assert_eq!(preview["encoding"], "pdf");
    assert_eq!(preview["pdf"]["pages"], 3);
    assert_eq!(preview["pdf"]["readBy"], "finora");
    assert_eq!(preview["pdf"]["tableFound"], true);
    assert_eq!(preview["pdf"]["reconciliation"]["differenceCents"], 0.0);
    assert_eq!(preview["stats"]["ready"], 4);
    assert_eq!(preview["pdf"]["notes"], json!([]));
    // The session is the open import, and committing it writes the rows and the printed closing balance.
    assert_eq!(call(&rig.service, "import.current", json!({})).unwrap()["sessionId"], preview["sessionId"]);
    let done = call(&rig.service, "import.commit", json!({ "sessionId": preview["sessionId"] })).unwrap();
    assert_eq!(done["imported"], 4);
    assert_eq!(done["bankBalance"]["balanceCents"], 291_200);
    let list = call(&rig.service, "transactions.list", json!({})).unwrap();
    assert_eq!(list["total"], 4);
}

#[test]
fn what_is_wrong_is_refused_before_the_reader_starts() {
    // The reader cannot start here: an answer other than the refusal would say so.
    let rig = rig(Some(PathBuf::from("/nonexistent/kb-reader")));
    let input = |name: &str, bytes: &[u8], account: i64| json!({ "fileName": name, "contentBase64": base64(bytes), "accountId": account });
    let refused = |input: Value| call(&rig.service, "import.analyzePdf", input).unwrap_err().code;
    assert_eq!(refused(input("a.pdf", b"a,b\n1,2\n", 1)), "import.not_pdf");
    assert_eq!(refused(input("a.pdf", b"%PDF-1.4 x", 99)), "accounts.not_found");
    assert_eq!(refused(json!({ "fileName": "", "contentBase64": "QQ==", "accountId": 1 })), "op.invalid_input");
    assert_eq!(refused(json!({ "fileName": "a.pdf", "contentBase64": "QQ==", "accountId": 1, "extra": 1 })), "op.invalid_input");
    assert_eq!(refused(json!({ "fileName": "a.pdf", "contentBase64": "QQ==", "accountId": "1" })), "op.invalid_input");
    // A CSV file's analyze says it is a PDF.
    let csv = call(&rig.service, "import.analyze", input("a.csv", b"%PDF-1.4 x", 1)).unwrap_err();
    assert_eq!(csv.code, "import.is_pdf");
    assert!(progress(&rig).is_empty());
}

#[test]
fn a_reader_that_cannot_start_is_not_blamed_on_the_file() {
    let rig = rig(Some(PathBuf::from("/nonexistent/kb-reader")));
    let e = analyze(&rig, &statement()).unwrap_err();
    assert_eq!(e.code, "import.pdf_reader_unavailable");
    assert_eq!(e.message, "The PDF reader could not be started. This is not a problem with the file.");
    // Nothing is held after it: the slot is free again.
    assert_eq!(analyze(&rig, &statement()).unwrap_err().code, "import.pdf_reader_unavailable");
    assert!(call(&rig.service, "import.current", json!({})).unwrap().is_null());
}

#[test]
fn a_bad_file_gets_the_code_and_the_text_of_the_protocol() {
    let rig = rig(Some(reader().to_path_buf()));
    let encrypted = make_pdf(&statement_pages(), &Opts { encrypted: true, ..Opts::default() });
    let scanned = make_pdf(&[PageSpec::default()], &Opts::default());
    let truncated = statement()[..300].to_vec();
    let mut mutated = statement();
    for i in (200..mutated.len()).step_by(37) {
        mutated[i] ^= 0x5a;
    }
    let code = |bytes: &[u8]| analyze(&rig, bytes).map(|_| "ok".to_owned()).unwrap_or_else(|e| e.code);
    assert_eq!(code(&encrypted), "import.pdf_password");
    assert_eq!(code(&scanned), "import.pdf_scanned");
    assert_eq!(code(b"%PDF-1.4\nthis is not a PDF"), "import.pdf_broken");
    // Cut off before the first page: nothing to read, which the reader calls a scan.
    assert_eq!(code(&truncated), "import.pdf_scanned");
    assert_ne!(code(&mutated), "import.pdf_cancelled");
    let e = analyze(&rig, b"%PDF-1.4\nthis is not a PDF").unwrap_err();
    assert_eq!(e.message, "This PDF could not be read. The file may be damaged or not a PDF.");
    // A bad file opens no session and leaves the reader free for the next.
    assert!(call(&rig.service, "import.current", json!({})).unwrap().is_null());
    assert_eq!(analyze(&rig, &statement()).unwrap()["stats"]["ready"], 4);
}

#[test]
fn a_pdf_without_a_table_still_opens_with_an_empty_grid_and_says_so() {
    let rig = rig(Some(reader().to_path_buf()));
    let page =
        PageSpec { texts: vec![t(40.0, 700.0, "Dear customer, this letter has no table of transactions in it.")], ..PageSpec::default() };
    let preview = analyze(&rig, &make_pdf(&[page], &Opts::default())).unwrap();
    assert_eq!(preview["pdf"]["tableFound"], false);
    assert!(preview["pdf"]["reconciliation"].is_null());
    assert_eq!(preview["rows"], json!([]));
    assert_eq!(preview["pdf"]["notes"][0]["code"], "no_table");
    assert_eq!(preview["pdf"]["notes"][0]["pages"], 1);
}

#[cfg(unix)]
#[test]
fn one_read_at_a_time_and_cancel_stops_it_without_blocking_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Arc::new(rig(Some(slow_reader(dir.path()))));
    let first = {
        let rig = rig.clone();
        std::thread::spawn(move || analyze(&rig, &statement()))
    };
    wait_until("the first page", || !progress(&rig).is_empty());
    assert_eq!(progress(&rig), vec![(1, 3)]);
    // The second is refused at once and does not touch the first.
    let busy = analyze(&rig, &statement()).unwrap_err();
    assert_eq!(
        (busy.code.as_str(), busy.message.as_str()),
        ("import.pdf_busy", "Another PDF is still being read. Wait a moment and try again.")
    );
    assert!(!first.is_finished());
    assert_eq!(call(&rig.service, "import.pdfCancel", json!({})).unwrap(), json!({ "ok": true }));
    let cancelled = first.join().unwrap().unwrap_err();
    assert_eq!((cancelled.code.as_str(), cancelled.message.as_str()), ("import.pdf_cancelled", "Reading the PDF was cancelled."));
    // Cancel with nothing to cancel is fine, and the slot is free: the next read starts (and is busy again only while it runs).
    assert_eq!(call(&rig.service, "import.pdfCancel", json!({})).unwrap(), json!({ "ok": true }));
    let again = {
        let rig = rig.clone();
        std::thread::spawn(move || analyze(&rig, &statement()))
    };
    wait_until("the second read", || progress(&rig).len() == 2);
    call(&rig.service, "import.pdfCancel", json!({})).unwrap();
    assert_eq!(again.join().unwrap().unwrap_err().code, "import.pdf_cancelled");
}

#[cfg(unix)]
#[test]
fn locking_the_app_cancels_the_read() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Arc::new(rig(Some(slow_reader(dir.path()))));
    let read = {
        let rig = rig.clone();
        std::thread::spawn(move || analyze(&rig, &statement()))
    };
    wait_until("the first page", || !progress(&rig).is_empty());
    let started = Instant::now();
    call(&rig.service, "auth.lock", json!({})).unwrap();
    assert_eq!(read.join().unwrap().unwrap_err().code, "import.pdf_cancelled");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}

#[test]
fn the_progress_of_a_longer_statement_is_reported_page_by_page() {
    let rig = rig(Some(reader().to_path_buf()));
    let mut pages = statement_pages();
    let page = pages[2].clone();
    pages.extend(std::iter::repeat_n(page, 5));
    let _ = analyze(&rig, &make_pdf(&pages, &Opts::default()));
    assert_eq!(progress(&rig), (1..=8).map(|n| (n, 8)).collect::<Vec<_>>());
}
