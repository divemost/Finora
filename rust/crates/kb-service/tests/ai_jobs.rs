//! `import.assist*`, `import.pdfAssist*` and `insights.*` through the service: what the parity scenarios (420-440) cannot do because
//! their steps run one after the other: stopping a job that runs (the Stop button, the lock, switching the assistant off), the
//! events the screens hear (`import.checkProgress`, `import.checkDone`, `insights.updated`), parts of a big file, applying and undoing
//! what a check proposes, and the privacy promises (consent first, nothing from above the header, account and card numbers, e-mail
//! and phone numbers masked, the key only in its header). Providers answer from recorded streams; every name, number and key
//! here is invented.
use kb_crypto::slot::Argon2Cost;
use kb_service::{block_on, AppError, AppEvent, AppService, CoreOptions, CoreService, FakeHttp, Recorded};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PASSWORD: &str = "Tulip-Harbour-Lantern-48";
const KEY: &str = "sk-ant-api03-Zq3FnT0wXk8LmV5RcYb2";
const MESSAGES: &str = "https://api.anthropic.com/v1/messages";

struct Rig {
    service: CoreService,
    http: Arc<FakeHttp>,
    events: Arc<Mutex<Vec<AppEvent>>>,
    _dir: tempfile::TempDir,
}

fn rig(answers: Vec<Recorded>) -> Rig {
    let dir = tempfile::tempdir().unwrap();
    let http = Arc::new(FakeHttp::new(answers));
    let mut options = CoreOptions::new(dir.path().to_path_buf());
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(Arc::new(ManualClock::new(1_794_650_400_000)));
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.http = http.clone();
    let service = CoreService::open(options).unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    service.subscribe(Arc::new(move |e| sink.lock().unwrap().push(e)));
    block_on(service.invoke("auth.setup", json!({ "mode": "password", "password": PASSWORD }))).unwrap();
    let rig = Rig { service, http, events, _dir: dir };
    rig.service
        .with_core(|w| kb_db::queries::assistant::AssistantQueries::secret_set(w.core().db().unwrap(), "anthropicApiKey", KEY))
        .unwrap()
        .unwrap();
    rig.call("accounts.create", json!({ "name": "Checking", "bank": "Invented Bank", "currency": "EUR", "iban": "BE68539007547034" }))
        .unwrap();
    rig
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

fn event(kind: &str, rest: Value) -> String {
    let mut body = json!({ "type": kind });
    for (k, v) in rest.as_object().unwrap() {
        body[k] = v.clone();
    }
    format!("event: {kind}\ndata: {body}\n\n")
}

/// A recorded Claude answer with this text; with `hang` the stream stays open after its first event until the call is stopped.
fn answer(text: &str, hang: bool) -> Recorded {
    let mut out = event("message_start", json!({ "message": { "role": "assistant", "content": [], "stop_reason": null } }));
    if !hang {
        out += &event("content_block_start", json!({ "index": 0, "content_block": { "type": "text", "text": "" } }));
        out += &event("content_block_delta", json!({ "index": 0, "delta": { "type": "text_delta", "text": text } }));
        out += &event("content_block_stop", json!({ "index": 0 }));
        out += &event("message_delta", json!({ "delta": { "stop_reason": "end_turn" } }));
        out += &event("message_stop", json!({}));
    }
    Recorded::from_json(&json!({ "url": MESSAGES, "body": out, "hang": hang })).unwrap()
}

fn plan(value: Value) -> Recorded {
    answer(&value.to_string(), false)
}

fn empty_plan() -> Value {
    json!({ "mapping": null, "fixes": [], "groups": [], "rules": [], "notes": ["Looked at it."] })
}

fn error_answer(status: u16) -> Recorded {
    Recorded::from_json(&json!({ "url": MESSAGES, "status": status, "body": r#"{"type":"error","error":{"message":"no"}}"# })).unwrap()
}

impl Rig {
    fn call(&self, op: &str, input: Value) -> Result<Value, AppError> {
        block_on(self.service.invoke(op, input))
    }

    fn open_csv(&self, text: &str) -> String {
        let preview = self
            .call("import.analyze", json!({ "fileName": "bank.csv", "contentBase64": base64(text.as_bytes()), "accountId": 1 }))
            .unwrap();
        preview["sessionId"].as_str().unwrap().to_owned()
    }

    fn wait(&self, what: &str, mut ready: impl FnMut() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !ready() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Waits until the job of this import has sent its request (and so waits for the answer).
    fn wait_for_request(&self, count: usize) {
        self.wait("the request", || self.http.requests().len() >= count);
    }

    fn others(&self, kind: &str) -> Vec<Value> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                AppEvent::Other(v) if v["type"] == kind => Some(v.clone()),
                _ => None,
            })
            .collect()
    }

    fn bodies(&self) -> Vec<String> {
        self.http.requests().iter().map(|r| String::from_utf8(r.body.clone().unwrap_or_default()).unwrap()).collect()
    }
}

const CSV: &str = "Date;Description;Counterparty;Amount\n03/11/2026;Card payment DELHAIZE LEUVEN;Delhaize;-45,10\n05/11/2026;Salary November;Invented Employer;2000,00\n";

/// A file with what must never leave: the holder's name and address and own account above the header, and an account number, a
/// card number, an e-mail address and a phone number in the rows.
const PRIVATE_CSV: &str =
    "Holder: Jan Jansen\nKerkstraat 1, 8000 Brugge\nAccount BE68 5390 0754 7034\nDate;Description;Counterparty;Amount\n\
03/11/2026;Card 4539 1488 0343 6467 shop;Shop;-45,10\n04/11/2026;Back to jan.jansen@example.org or +32 470 12 34 56;Jan;12,00\n\
05/11/2026;Transfer to NL91ABNA0417164300;Savings;-100,00\n";

#[test]
fn nothing_is_sent_without_the_agreement_and_what_is_sent_is_masked_and_starts_at_the_header() {
    let rig = rig(vec![plan(empty_plan())]);
    let id = rig.open_csv(PRIVATE_CSV);
    assert_eq!(rig.call("import.assist", json!({ "sessionId": id })).unwrap_err().code, "import.consent_needed");
    assert!(rig.http.requests().is_empty());
    let shown = rig.call("import.assistPreview", json!({ "sessionId": id })).unwrap();
    let text = shown["text"].as_str().unwrap().to_owned();
    rig.call("import.assist", json!({ "sessionId": id, "consent": true })).unwrap();
    let sent = rig.http.requests();
    assert_eq!(sent.len(), 1);
    // The key is in one header, to Anthropic, and nowhere else.
    assert!(sent[0].headers.contains(&("authorization".to_owned(), format!("Bearer {KEY}"))));
    let body = rig.bodies().remove(0);
    assert!(!body.contains(KEY));
    for private in ["Jansen", "Kerkstraat", "5390 0754", "5390", "4539 1488", "0343 6467", "example.org", "470 12", "NL91ABNA0417164300"] {
        assert!(!text.contains(private), "{private} is in the preview");
        assert!(!body.contains(private), "{private} is in the request");
    }
    // The preview is what the request carries: the same text, byte for byte.
    let request: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(request["messages"][0]["content"].as_str().unwrap(), text);
    // Only the number of the header line, never what is above it.
    assert!(text.contains("\"headerRow\": 3"));
    // The agreement is recorded, and holds for the next check of the same provider, address and model.
    let settings = rig.call("settings.get", json!({})).unwrap();
    assert_eq!(settings["aiCheckConsent"]["provider"], "anthropic");
    assert_eq!(settings["aiCheckConsent"]["version"], 2);
}

#[test]
fn the_assistant_cannot_move_the_header_above_the_one_found() {
    let up = json!({ "mapping": { "headerRow": 0, "dateOrder": "DMY", "decimal": ",", "invertSign": false, "columns": { "bookingDate": 0, "valueDate": null, "amount": 3,
        "debit": null, "credit": null, "direction": null, "currency": null, "counterpartyName": 2, "counterpartyIban": null, "communication": null,
        "bankReference": null, "status": null, "balance": null, "description": [1] } }, "fixes": [], "groups": [], "rules": [], "notes": [] });
    let rig = rig(vec![plan(up)]);
    let id = rig.open_csv(PRIVATE_CSV);
    let done = rig.call("import.assist", json!({ "sessionId": id, "consent": true })).unwrap();
    assert_eq!(done["mapping"]["headerRow"], 3);
    assert_eq!(done["mappingSource"], "detected");
    let notes = done["notes"].to_string();
    assert!(notes.contains("column suggestion didn’t fit this file"), "{notes}");
}

#[test]
fn stop_ends_a_running_check_and_the_screen_is_told() {
    let rig = rig(vec![answer("", true)]);
    let id = rig.open_csv(CSV);
    std::thread::scope(|s| {
        let job = s.spawn(|| rig.call("import.assist", json!({ "sessionId": id, "consent": true })));
        rig.wait_for_request(1);
        let status = rig.call("import.assistStatus", json!({ "sessionId": id })).unwrap();
        assert_eq!(
            (status["kind"].clone(), status["running"].clone(), status["partsTotal"].clone()),
            (json!("check"), json!(true), json!(1))
        );
        assert_eq!(rig.call("import.assistCancel", json!({ "sessionId": id })).unwrap(), json!({ "ok": true }));
        assert_eq!(job.join().unwrap().unwrap_err().code, "assistant.cancelled");
    });
    let status = rig.call("import.assistStatus", json!({ "sessionId": id })).unwrap();
    assert_eq!((status["running"].clone(), status["error"].clone()), (json!(false), json!("Check stopped.")));
    let progress = rig.others("import.checkProgress");
    assert_eq!(progress[0]["groupsTotal"], 2);
    assert_eq!((progress[0]["sessionId"].clone(), progress[0]["partsTotal"].clone()), (json!(id), json!(1)));
    let done = rig.others("import.checkDone");
    assert_eq!(done.len(), 1);
    assert_eq!(done[0]["error"]["code"], "assistant.cancelled");
    // Nothing was changed.
    let current = rig.call("import.current", json!({})).unwrap();
    assert!(current["check"].is_null());
}

#[test]
fn locking_stops_the_job_and_forgets_what_it_knew() {
    let rig = rig(vec![answer("", true)]);
    let id = rig.open_csv(CSV);
    std::thread::scope(|s| {
        let job = s.spawn(|| rig.call("import.assist", json!({ "sessionId": id, "consent": true })));
        rig.wait_for_request(1);
        rig.call("auth.lock", json!({})).unwrap();
        assert_eq!(job.join().unwrap().unwrap_err().code, "assistant.cancelled");
    });
    // Locked: nothing is answered; unlocked again: the job's state is gone with the login.
    assert_eq!(rig.call("import.assistStatus", json!({ "sessionId": id })).unwrap_err().code, "auth.locked");
    rig.call("auth.unlock", json!({ "password": PASSWORD })).unwrap();
    assert_eq!(rig.call("import.assistStatus", json!({ "sessionId": id })).unwrap(), Value::Null);
    assert_eq!(rig.call("import.assistPreview", json!({ "sessionId": id })).unwrap_err().code, "import.expired");
}

#[test]
fn switching_the_assistant_off_stops_the_job_and_the_screen_still_hears_how_it_ended() {
    let rig = rig(vec![answer("", true)]);
    let id = rig.open_csv(CSV);
    std::thread::scope(|s| {
        let job = s.spawn(|| rig.call("import.assist", json!({ "sessionId": id, "consent": true })));
        rig.wait_for_request(1);
        rig.call("settings.update", json!({ "assistantEnabled": false })).unwrap();
        assert_eq!(job.join().unwrap().unwrap_err().code, "assistant.cancelled");
    });
    assert_eq!(rig.others("import.checkDone")[0]["error"]["code"], "assistant.cancelled");
    assert_eq!(rig.call("import.assistStatus", json!({ "sessionId": id })).unwrap_err().code, "assistant.disabled");
    assert_eq!(rig.call("import.assist", json!({ "sessionId": id, "consent": true })).unwrap_err().code, "assistant.disabled");
    assert_eq!(rig.http.requests().len(), 1);
}

#[test]
fn a_newer_check_for_the_same_import_replaces_the_old_one_silently() {
    let rig = rig(vec![answer("", true), plan(empty_plan())]);
    let id = rig.open_csv(CSV);
    std::thread::scope(|s| {
        let first = s.spawn(|| rig.call("import.assist", json!({ "sessionId": id, "consent": true })));
        rig.wait_for_request(1);
        rig.call("import.assist", json!({ "sessionId": id })).unwrap();
        assert_eq!(first.join().unwrap().unwrap_err().code, "assistant.cancelled");
    });
    // The old job ended without telling the screen: the one `checkDone` is the newer job's, without an error.
    let done = rig.others("import.checkDone");
    assert_eq!(done.len(), 1);
    assert!(done[0]["error"].is_null());
    assert_eq!(rig.call("import.assistStatus", json!({ "sessionId": id })).unwrap()["running"], false);
}

/// A file with `n` payees that each come once, so that every payee is a group of its own.
fn big_csv(n: usize) -> String {
    let mut csv = String::from("Date;Description;Counterparty;Amount\n");
    for i in 0..n {
        let letters: String = (0..4).map(|k| char::from(b'a' + ((i >> (4 * k)) & 15) as u8)).collect();
        csv += &format!("03/11/2026;Card payment shop {letters};Shop {letters};-{},00\n", 10 + i);
    }
    csv
}

#[test]
fn a_big_file_is_checked_in_parts_and_a_part_that_fails_is_left_out() {
    let rig = rig(vec![plan(empty_plan()), plan(empty_plan()), error_answer(401)]);
    let id = rig.open_csv(&big_csv(170));
    let done = rig.call("import.assist", json!({ "sessionId": id, "consent": true })).unwrap();
    assert_eq!(rig.http.requests().len(), 3);
    let notes = done["notes"].to_string();
    assert!(notes.contains("1 of 3 parts couldn’t be checked"), "{notes}");
    assert!(notes.contains("Run Check again to try them."));
    // The requests are numbered parts of the one file; the columns are checked in the first part only.
    let bodies = rig.bodies();
    for part in 1..=3 {
        assert!(bodies.iter().any(|b| b.contains(&format!("Part {part} of 3"))), "part {part}");
    }
    assert_eq!(rig.others("import.checkProgress").iter().map(|p| p["partsTotal"].clone()).max_by_key(Value::to_string), Some(json!(3)));
    let status = rig.call("import.assistStatus", json!({ "sessionId": id })).unwrap();
    assert_eq!(
        (status["groupsTotal"].clone(), status["running"].clone(), status["error"].clone()),
        (json!(170), json!(false), Value::Null)
    );
    assert!(status["groupsDone"].as_u64().unwrap() >= 80 && status["groupsDone"].as_u64().unwrap() < 170);
}

#[test]
fn what_a_check_proposes_is_applied_when_the_person_says_so_and_undone_in_parts() {
    let proposal = json!({
        "mapping": null,
        "fixes": [],
        "groups": [{ "group": 0, "categoryId": 3, "name": "Delhaize", "description": null }],
        "rules": [{ "group": 0, "field": "counterparty", "match": "contains", "pattern": "Delhaize", "categoryId": 3 }],
        "notes": ["Checked."]
    });
    let rig = rig(vec![plan(proposal)]);
    // Two payments already in Kasboek without a category, the same payee as the row of the file.
    for (date, cents) in [("2026-10-03", -2500), ("2026-10-10", -1500)] {
        rig.call("transactions.create", json!({ "accountId": 1, "bookingDate": date, "amountCents": cents, "description": "Card payment Delhaize Brugge", "counterpartyName": "Delhaize" })).unwrap();
    }
    let id = rig.open_csv(CSV);
    let done = rig.call("import.assist", json!({ "sessionId": id, "consent": true })).unwrap();
    let check = &done["check"];
    assert_eq!((check["categorised"].clone(), check["renamed"].clone()), (json!(1), json!(0)));
    assert_eq!(check["existing"][0]["count"], 2);
    assert_eq!(check["rules"][0]["pattern"], "Delhaize");
    // Nothing outside the import changed yet.
    assert_eq!(rig.call("transactions.list", json!({ "categoryId": "none" })).unwrap()["total"], 2);
    let applied = rig.call("import.checkApply", json!({ "sessionId": id, "rules": [1], "existing": [1] })).unwrap();
    assert_eq!(applied["rules"], 1);
    assert_eq!(applied["categorised"], 2);
    assert_eq!(applied["preview"]["check"]["applied"], json!({ "rules": 1, "categorised": 2 }));
    assert!(applied["preview"]["check"]["rules"].as_array().unwrap().is_empty());
    assert_eq!(rig.call("transactions.list", json!({ "categoryId": "none" })).unwrap()["total"], 0);
    assert_eq!(rig.call("rules.list", json!({})).unwrap().as_array().unwrap().len(), 1);
    // The category the check gave the row is undone on its own; the rest stays.
    let undone = rig.call("import.checkUndo", json!({ "sessionId": id, "part": "categories" })).unwrap();
    assert_eq!(undone["check"]["categorised"], 0);
    let row = &undone["rows"][0];
    assert_eq!(row["categorySource"], "rule");
    let all = rig.call("import.checkUndo", json!({ "sessionId": id, "part": "all" })).unwrap();
    assert!(all["check"].is_null() && all["notes"].as_array().unwrap().is_empty());
}

/// A month with one fact: eating out over its budget.
fn with_a_fact(rig: &Rig) {
    rig.call("transactions.create", json!({ "accountId": 1, "bookingDate": "2026-11-05", "amountCents": -20000, "description": "Dinner", "counterpartyName": "Bistro", "categoryId": 7 })).unwrap();
    rig.call("budgets.set", json!({ "categoryId": 7, "month": "2026-11", "amountCents": 10000 })).unwrap();
}

#[test]
fn tips_can_be_stopped_while_they_are_written_and_nothing_is_kept() {
    let rig = rig(vec![answer("", true)]);
    with_a_fact(&rig);
    std::thread::scope(|s| {
        let job = s.spawn(|| rig.call("insights.run", json!({ "month": "2026-11", "consent": true })));
        rig.wait_for_request(1);
        let status = rig.call("insights.status", json!({})).unwrap();
        assert_eq!((status["running"].clone(), status["month"].clone()), (json!(true), json!("2026-11")));
        assert!(status["startedAt"].as_str().unwrap().starts_with("2026-11-14T10:00:00"));
        assert_eq!(rig.call("insights.run", json!({ "month": "2026-10", "consent": true })).unwrap_err().code, "insights.busy");
        rig.call("insights.cancel", json!({})).unwrap();
        assert_eq!(job.join().unwrap().unwrap_err().code, "insights.cancelled");
    });
    assert_eq!(rig.call("insights.status", json!({})).unwrap()["running"], false);
    assert!(rig.call("insights.get", json!({ "month": "2026-11" })).unwrap()["ai"].is_null());
    // However it ended, the card hears of it.
    let updated: Vec<String> = rig
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| if let AppEvent::InsightsUpdated { month } = e { Some(month.clone()) } else { None })
        .collect();
    assert_eq!(updated, ["2026-11"]);
}

#[test]
fn locking_stops_the_tips_too() {
    let rig = rig(vec![answer("", true)]);
    with_a_fact(&rig);
    std::thread::scope(|s| {
        let job = s.spawn(|| rig.call("insights.run", json!({ "month": "2026-11", "consent": true })));
        rig.wait_for_request(1);
        rig.call("auth.lock", json!({})).unwrap();
        assert_eq!(job.join().unwrap().unwrap_err().code, "insights.cancelled");
    });
    rig.call("auth.unlock", json!({ "password": PASSWORD })).unwrap();
    assert_eq!(rig.call("insights.status", json!({})).unwrap()["running"], false);
    assert!(rig.call("insights.get", json!({ "month": "2026-11" })).unwrap()["ai"].is_null());
}

#[test]
fn tips_ask_for_the_agreement_first_and_send_no_income_balances_or_ids() {
    let tips = json!({ "suggestions": [{ "facts": ["f1"], "severity": "warning", "title": "Over budget", "body": "You spent {f1.spent} of {f1.budget}." }] });
    let rig = rig(vec![plan(tips)]);
    with_a_fact(&rig);
    rig.call("transactions.create", json!({ "accountId": 1, "bookingDate": "2026-11-01", "amountCents": 250000, "description": "Salary", "counterpartyName": "Employer", "categoryId": 1 })).unwrap();
    assert_eq!(rig.call("insights.run", json!({ "month": "2026-11" })).unwrap_err().code, "insights.consent_needed");
    assert!(rig.http.requests().is_empty());
    let view = rig.call("insights.run", json!({ "month": "2026-11", "consent": true })).unwrap();
    assert_eq!(view["ai"]["suggestions"][0]["title"], "Over budget");
    let body = rig.bodies().remove(0);
    let sent = serde_json::from_str::<Value>(&body).unwrap()["messages"][0]["content"].as_str().unwrap().to_owned();
    assert!(sent.contains("f1 over_budget"));
    for never in ["Salary", "Employer", "250000", "2500", "transactionIds", "Checking", "BE68"] {
        assert!(!sent.contains(never), "{never} is in what is sent: {sent}");
    }
    assert!(!body.contains(KEY));
}
