//! A PDF statement as an import session (`kb_core::import_pdf`): the checks before the read, the session `analyzeGrid` opens from the
//! text of a statement, and what preview and commit make of it. The reader itself is tested in kb-pdf and, through the service, in
//! kb-service. All data is invented.
use kb_core::import_pdf::{analyze_grid, check_request, parse_request};
use kb_pdf::{analyze_pdf, Item, Page, PdfText};
use serde_json::json;

mod common;

const IBAN: &str = "BE68539007547034";
const XS: [f64; 5] = [40.0, 110.0, 300.0, 380.0, 460.0];

/// One page of text as the reader gives it: each row is a line of cells at the column positions, top down from y = 780.
fn text(rows: &[&[&str]]) -> PdfText {
    let items = rows
        .iter()
        .enumerate()
        .flat_map(|(r, row)| {
            row.iter().enumerate().filter(|(_, c)| !c.is_empty()).map(move |(i, c)| Item {
                str: (*c).to_owned(),
                x: XS[i],
                y: 780.0 - r as f64 * 14.0,
                w: c.len() as f64 * 4.2,
                h: 9.0,
            })
        })
        .collect();
    PdfText { pages: vec![Page { n: 1, width: 595.0, height: 842.0, items }], page_count: 1 }
}

fn statement() -> PdfText {
    text(&[
        &["Account BE68539007547034"],
        &["Period 01/11/2026 to 30/11/2026"],
        &["Opening balance", "1,000.00"],
        &["Closing balance", "2,912.00"],
        &["Date", "Description", "Debit", "Credit", "Balance"],
        &["03/11/2026", "Albert Heijn Brussel", "12.50", "", "987.50"],
        &["05/11/2026", "Salary November", "", "2000.00", "2987.50"],
        &["07/11/2026", "Proximus", "30.00", "", "2957.50"],
        &["09/11/2026", "Delhaize", "45.50", "", "2912.00"],
    ])
}

fn account(f: &common::Fixture, iban: Option<&str>) -> i64 {
    let input = json!({ "name": "Checking", "bank": "Invented Bank", "currency": "EUR", "iban": iban });
    f.ok("accounts.create", if iban.is_some() { input } else { json!({ "name": "Checking", "bank": "Invented Bank", "currency": "EUR" }) })
        ["id"]
        .as_i64()
        .unwrap()
}

#[test]
fn the_request_is_checked_like_the_contract_and_decoded() {
    let ok = parse_request(json!({ "fileName": "a.pdf", "contentBase64": "JVBERi0x", "accountId": 1 })).unwrap();
    assert_eq!((ok.file_name.as_str(), ok.bytes.as_slice(), ok.account_id), ("a.pdf", &b"%PDF-1"[..], 1));
    for bad in [
        json!({ "fileName": "", "contentBase64": "QQ==", "accountId": 1 }),
        json!({ "fileName": "a.pdf", "contentBase64": "", "accountId": 1 }),
        json!({ "fileName": "a.pdf", "contentBase64": "QQ==", "accountId": 0 }),
        json!({ "fileName": "a.pdf", "contentBase64": "QQ==", "accountId": 1, "extra": 1 }),
        json!({ "fileName": "a".repeat(261), "contentBase64": "QQ==", "accountId": 1 }),
        json!({ "fileName": "a.pdf", "contentBase64": "A".repeat(14_000_001), "accountId": 1 }),
        json!(null),
    ] {
        assert_eq!(parse_request(bad).err().map(|e| e.code), Some("op.invalid_input".to_owned()));
    }
}

#[test]
fn the_file_and_the_account_are_checked_before_the_read() {
    let f = common::fresh();
    let id = account(&f, Some(IBAN));
    let request =
        |bytes: &[u8], account_id: i64| kb_core::import_pdf::PdfRequest { file_name: "a.pdf".into(), bytes: bytes.to_vec(), account_id };
    assert_eq!(check_request(&f.core, &request(b"%PDF-1.4", id)).unwrap().as_deref(), Some(IBAN));
    assert_eq!(check_request(&f.core, &request(b"a,b\n", id)).unwrap_err().code, "import.not_pdf");
    assert_eq!(check_request(&f.core, &request(b"%PDF-1.4", id + 1)).unwrap_err().code, "accounts.not_found");
    // The file is looked at first.
    assert_eq!(check_request(&f.core, &request(b"a,b\n", id + 1)).unwrap_err().code, "import.not_pdf");
}

#[test]
fn a_statement_opens_a_session_that_previews_and_commits_with_its_closing_balance() {
    let f = common::fresh();
    let id = account(&f, Some(IBAN));
    let preview = serde_json::to_value(analyze_grid(&f.core, "statement.pdf", id, analyze_pdf(&statement(), Some(IBAN))).unwrap()).unwrap();
    assert_eq!((preview["fileKind"].as_str(), preview["encoding"].as_str()), (Some("pdf"), Some("pdf")));
    assert_eq!(preview["stats"]["ready"], 4);
    assert_eq!(preview["pdf"]["pages"], 1);
    assert_eq!(preview["pdf"]["tableFound"], true);
    assert_eq!(preview["pdf"]["reconciliation"]["differenceCents"], 0.0);
    assert_eq!(preview["pdf"]["notes"], json!([]));
    // The open import is the same one the other operations find.
    assert_eq!(f.ok("import.current", json!({}))["sessionId"], preview["sessionId"]);
    let done = f.ok("import.commit", json!({ "saveProfile": true }));
    assert_eq!(done["imported"], 4);
    assert_eq!(done["bankBalance"]["balanceCents"], 291_200);
    assert_eq!(f.ok("balances.list", json!({ "accountId": id }))[0]["note"], "From the PDF");
    // The layout is kept under the PDF kind: the same table again is "saved".
    let again = serde_json::to_value(analyze_grid(&f.core, "again.pdf", id, analyze_pdf(&statement(), Some(IBAN))).unwrap()).unwrap();
    assert_eq!(again["mappingSource"], "saved");
    assert_eq!(again["stats"]["duplicates"], 4);
}

#[test]
fn a_running_balance_that_does_not_follow_and_another_account_are_told() {
    let f = common::fresh();
    let id = account(&f, Some(IBAN));
    let mut wrong = statement();
    wrong.pages[0].items.iter_mut().filter(|i| i.str == "2987.50").for_each(|i| i.str = "2900.00".into());
    let preview = serde_json::to_value(analyze_grid(&f.core, "w.pdf", id, analyze_pdf(&wrong, Some(IBAN))).unwrap()).unwrap();
    let flagged: Vec<_> = preview["rows"].as_array().unwrap().iter().filter(|r| r["issues"] == json!(["balance_mismatch"])).collect();
    assert_eq!(flagged.len(), 2);
    assert_eq!(preview["pdf"]["reconciliation"]["runningMismatches"], 2);
    let other =
        serde_json::to_value(analyze_grid(&f.core, "o.pdf", id, analyze_pdf(&statement(), Some("BE71096123456769"))).unwrap()).unwrap();
    // The number of the other account is shown shortened, like every account number.
    assert_eq!(other["pdf"]["notes"][0], json!({ "code": "other_account", "iban": "BE…7034" }));
}

#[test]
fn a_page_without_a_table_still_opens_a_session_with_an_empty_grid() {
    let f = common::fresh();
    let id = account(&f, None);
    let letter = text(&[&["Dear customer, this letter has no table of transactions in it."]]);
    let preview = serde_json::to_value(analyze_grid(&f.core, "l.pdf", id, analyze_pdf(&letter, None)).unwrap()).unwrap();
    assert_eq!(preview["rows"], json!([]));
    assert_eq!(preview["pdf"]["tableFound"], false);
    assert!(preview["pdf"]["reconciliation"].is_null());
    assert_eq!(preview["pdf"]["notes"][0], json!({ "code": "no_table", "pages": 1, "lines": 1 }));
    assert_eq!(f.code("import.commit", json!({})), "import.no_mapping");
    // No lines and no table is `import.empty`; a missing account is refused first.
    let blank = PdfText { pages: vec![Page { n: 1, width: 595.0, height: 842.0, items: vec![] }], page_count: 1 };
    assert_eq!(analyze_grid(&f.core, "b.pdf", id, analyze_pdf(&blank, None)).err().map(|e| e.code), Some("import.empty".to_owned()));
    assert_eq!(
        analyze_grid(&f.core, "b.pdf", id + 1, analyze_pdf(&blank, None)).err().map(|e| e.code),
        Some("accounts.not_found".to_owned())
    );
}
