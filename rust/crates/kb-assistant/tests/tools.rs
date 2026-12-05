//! The tool table and the privacy guard on every tool result, with invented data only (the numbers below belong to nobody).
use kb_assistant::tools::*;
use serde_json::{json, Value};

const CARD: &str = "4539 1488 0343 6467";
const IBAN: &str = "NL91ABNA0417164300";
const IBAN_SPACED: &str = "NL91 ABNA 0417 1643 00";
const MAIL: &str = "jan.jansen@example.org";
const PHONE: &str = "+31 6 12345678";

fn shows_nothing_private(text: &str) {
    for secret in ["4539", "1488 0343", "ABNA0417164300", "ABNA 0417", "0417164300", "jan.jansen", "example.org", "6 12345678", "612345678"]
    {
        assert!(!text.contains(secret), "{secret} is still in: {text}");
    }
}

#[test]
fn every_text_in_a_result_is_masked_wherever_it_sits() {
    let result = json!({
        "items": [
            { "id": 1, "description": format!("Payment {CARD} thanks"), "counterpartyName": format!("Jan ({MAIL})"), "notes": format!("call {PHONE} or pay {IBAN_SPACED}") },
            { "id": 2, "nested": { "deeper": [{ "text": format!("{IBAN} and {MAIL}") }] } }
        ],
        "title": format!("Card {CARD}")
    });
    let out = mask_result(&result, None, 0).to_string();
    shows_nothing_private(&out);
    // The rest is still there: ids, and the words around what was hidden.
    let v = mask_result(&result, None, 0);
    assert_eq!(v["items"][0]["id"], 1);
    assert!(v["items"][0]["description"].as_str().unwrap().starts_with("Payment "));
    assert!(v["items"][0]["description"].as_str().unwrap().ends_with(" thanks"));
}

#[test]
fn account_fields_show_the_country_and_the_last_four_only() {
    let v = mask_result(
        &json!({ "iban": IBAN, "counterpartyIban": IBAN_SPACED, "other": { "iban": "123-4567890-12" }, "list": [{ "iban": "DE89370400440532013000" }], "short": { "iban": "123" } }),
        None,
        0,
    );
    assert_eq!(v["iban"], "NL…4300");
    assert_eq!(v["counterpartyIban"], "NL…4300");
    assert_eq!(v["other"]["iban"], "…9012");
    assert_eq!(v["list"][0]["iban"], "DE…3000");
    assert_eq!(v["short"]["iban"], "…");
    // An account number inside a rule's pattern is one too.
    let rule = mask_result(&json!({ "field": "iban", "pattern": IBAN, "match": "contains" }), None, 0);
    assert_eq!(rule["pattern"], "NL…4300");
    let other = mask_result(&json!({ "field": "counterparty", "pattern": "Bakkerij" }), None, 0);
    assert_eq!(other["pattern"], "Bakkerij");
}

#[test]
fn ids_numbers_and_dates_are_not_texts() {
    let v = mask_result(
        &json!({ "uid": "0123456789abcdef0123456789abcdef", "fingerprint": "f-1234567890123", "sessionId": "5e7c2a7e-0000-4000-8000-000000000000", "amountCents": -123456, "balanceCents": 98765432, "bookingDate": "2026-11-14", "ok": true, "none": null }),
        None,
        0,
    );
    assert_eq!(v["uid"], "0123456789abcdef0123456789abcdef");
    assert_eq!(v["fingerprint"], "f-1234567890123");
    assert_eq!(v["amountCents"], -123456);
    assert_eq!(v["balanceCents"], 98765432);
    assert_eq!(v["bookingDate"], "2026-11-14");
    assert_eq!(v["none"], Value::Null);
}

#[test]
fn long_texts_are_cut_and_what_is_too_deep_is_dropped() {
    let long = format!("{} {CARD} {}", "a".repeat(1990), "b".repeat(500));
    let masked = mask_result(&json!({ "text": long }), None, 0);
    let text = masked["text"].as_str().unwrap();
    // Cut at 2000 characters and marked with an ellipsis.
    assert_eq!(text.chars().count(), 2001);
    assert!(text.ends_with('…') && !text.contains("4539") && text.matches('b').count() < 20, "{text}");
    let mut deep = json!(MAIL);
    for _ in 0..40 {
        deep = json!({ "x": deep });
    }
    let out = mask_result(&deep, None, 0).to_string();
    assert!(!out.contains("jan.jansen"));
    assert!(out.contains('…'));
}

#[test]
fn a_compacted_result_is_masked_and_never_holds_what_the_assistant_must_not_know_of_its_own_setup() {
    let settings = json!({
        "currency": "EUR", "hideAccountNumbers": true, "autoBackupFolder": "/home/jan/backups", "lastBackupFile": "/home/jan/backups/x.kbk",
        "aiBaseUrl": "http://192.168.1.9:1234/v1", "aiProvider": "custom-abc", "aiProviders": { "custom-abc": { "name": "Home", "baseUrl": "http://192.168.1.9:1234/v1" } },
        "aiChatModel": "m", "permissions": { "mode": "trust", "rules": {}, "mcpAlwaysAsk": false }, "assistantEnabled": true, "mcpEnabled": true,
        "memoryEnabled": true, "pageContextEnabled": true, "aiInsightsConsent": null, "chatModel": "claude-sonnet-5-5", "note": format!("mail {MAIL}"),
        "warningNotices": false, "seenWarnings": ["budget:2026-11:3:over"]
    });
    let text = compact_result("settings.get", &settings, None);
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v.as_object().unwrap().keys().collect::<Vec<_>>(), ["currency", "hideAccountNumbers", "note"]);
    shows_nothing_private(&text);
    for hidden in ["192.168", "custom-abc", "backups", "trust", "assistantEnabled", "warningNotices", "seenWarnings", "budget:2026"] {
        assert!(!text.contains(hidden), "{hidden}");
    }
    // Other results are masked as well.
    let txs = compact_result("accounts.list", &json!([{ "id": 1, "name": format!("Main {IBAN}"), "iban": IBAN, "balanceCents": 5 }]), None);
    shows_nothing_private(&txs);
}

#[test]
fn a_long_list_keeps_whole_items_and_says_where_to_continue() {
    let items: Vec<Value> =
        (0..400).map(|i| json!({ "id": i, "description": "d".repeat(300), "valueDate": "2026-01-01", "notes": null })).collect();
    let page = json!({ "items": items, "total": 400 });
    let text = compact_result("transactions.list", &page, Some(&json!({ "offset": 50 })));
    assert!(text.chars().count() <= MAX_RESULT);
    let v: Value = serde_json::from_str(&text).unwrap();
    let shown = v["items"].as_array().unwrap().len();
    assert!(shown > 100 && shown < 400, "{shown}");
    assert_eq!(v["truncated"], true);
    assert_eq!(v["shown"], shown);
    assert_eq!(v["of"], 400);
    assert_eq!(v["nextOffset"], 50 + shown);
    // The list is slimmed: no value date, no nulls, a long description cut.
    assert!(v["items"][0].get("valueDate").is_none() && v["items"][0].get("notes").is_none());
    assert_eq!(v["items"][0]["description"].as_str().unwrap().chars().count(), 141);
    // A result with no list that is too large says so instead of being cut in the middle.
    let huge = json!({ "text": "x".repeat(70_000) });
    let v: Value = serde_json::from_str(&fit_json(&huge, 1000)).unwrap();
    assert_eq!(v["truncated"], true);
    // What fits is returned as it is.
    assert_eq!(fit_json(&json!({ "a": [1, 2] }), 1000), r#"{"a":[1,2]}"#);
}

#[test]
fn an_import_preview_is_summarised() {
    let rows: Vec<Value> = (0..300)
        .map(|i| json!({ "index": i, "status": if i < 130 { "duplicate" } else { "ready" }, "bookingDate": "2026-11-01", "amountCents": -100, "counterpartyName": format!("Shop {MAIL}"), "description": "z".repeat(200), "categoryId": null, "issues": [] }))
        .collect();
    let preview = json!({ "fileName": "x.csv", "accountName": "Main", "headers": ["Date", "Amount"], "rows": rows, "stats": { "ready": 170 }, "notes": [], "check": null });
    let text = compact_result("import.preview", &preview, None);
    shows_nothing_private(&text);
    let v: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(v["rowsNotReady"].as_array().unwrap().len(), 120);
    assert_eq!(v["readyRowsSample"].as_array().unwrap().len(), 40);
    assert_eq!(v["omitted"], 10 + 130);
    assert_eq!(v["headers"], json!(["0: Date", "1: Amount"]));
    assert_eq!(v["rowsNotReady"][0]["description"].as_str().unwrap().len(), 80);
    assert!(v["rowsNotReady"][0].get("issues").is_none());
    assert_eq!(v["account"], "Main");
}

#[test]
fn the_tools_are_the_operations_offered_to_the_assistant_and_nothing_else() {
    let tools = assistant_tools();
    assert!(tools.len() > 20);
    for t in tools {
        let offered = kb_core::table::OPS.iter().find(|(n, _, _)| *n == t.op).unwrap();
        assert!(offered.2, "{} is not offered", t.op);
        assert_eq!(t.name, t.op.replace('.', "_"));
        assert_eq!(t.mutates, offered.1);
        assert_eq!(t.input_schema["type"], "object", "{}", t.op);
        assert!(t.input_schema.get("$schema").is_none());
        assert!(!t.description.is_empty());
    }
    // The settings, the keys, the providers, the permissions, the login and the sync are not tools, and cannot be reached by name.
    for banned in [
        "settings_update",
        "assistant_setKey",
        "assistant_configure",
        "assistant_clearKey",
        "assistant_addProvider",
        "assistant_models",
        "assistant_send",
        "prefs_update",
        "auth_unlock",
        "auth_changePassword",
        "backup_configure",
        "transfer_export",
        "sync_start",
        "mcp_respond",
        "import_assist",
        "insights_run",
        "memory_add",
        "memory_forgetAll",
        "memory_setEnabled",
    ] {
        assert!(op_for_tool(banned).is_none(), "{banned}");
    }
    assert!(tools.iter().all(|t| !t.op.starts_with("assistant.") && !t.op.starts_with("auth.") && !t.op.starts_with("prefs.")));
    // Tools can read the settings (cut down) but not write them.
    assert!(op_for_tool("settings_get").is_some_and(|t| !t.mutates));
    // So `warningNotices` stays the person's own switch: nothing the assistant can call writes a setting.
    assert!(tools.iter().all(|t| t.op != "settings.update"));
    assert_eq!(op_for_tool("rules_create").unwrap().op, "rules.create");
    assert!(op_for_tool("rules.create").is_none());
}

#[test]
fn memory_tools_stay_with_the_in_app_assistant() {
    let all: Vec<&str> = assistant_tools().iter().map(|t| t.op).collect();
    let mcp: Vec<&str> = mcp_tools().iter().map(|t| t.op).collect();
    for op in ["memory.remember", "memory.forget"] {
        assert!(all.contains(&op) && !mcp.contains(&op), "{op}");
        assert!(is_memory_tool(op_for_tool(&op.replace('.', "_")).unwrap()));
    }
    assert_eq!(mcp.len(), all.len() - 2);
}

#[test]
fn a_recurring_list_drops_the_payment_ids_and_is_not_cut() {
    let items: Vec<Value> = (0..100)
        .map(|i| {
            let ids: Vec<i64> = (0..400).map(|n| i * 1000 + n).collect();
            json!({ "key": format!("k{i}"), "name": format!("Gym {i}"), "frequency": "weekly", "typicalCents": -1500, "count": 400, "transactionIds": ids })
        })
        .collect();
    let list = json!({ "items": items, "hidden": [], "monthlyOutCents": 1 });
    let text = compact_result("recurring.list", &list, Some(&json!({})));
    assert!(text.chars().count() <= MAX_RESULT);
    let v: Value = serde_json::from_str(&text).unwrap();
    assert!(v.get("truncated").is_none(), "{text}");
    assert_eq!(v["items"].as_array().unwrap().len(), 100);
    assert!(!text.contains("transactionIds") && !text.contains("offset"));
    assert_eq!(v["items"][99]["count"], 400);
}

#[test]
fn a_hide_result_drops_the_ids_of_the_hidden_items_too_and_keeps_the_totals() {
    let item = |k: &str| json!({ "key": k, "name": k, "count": 3, "transactionIds": [1, 2, 3] });
    let result = json!({ "items": [item("a")], "hidden": [item("b"), item("c")], "monthlyOutCents": 1599 });
    let v: Value = serde_json::from_str(&compact_result("recurring.hide", &result, None)).unwrap();
    assert!(!v.to_string().contains("transactionIds"), "{v}");
    assert_eq!(v["hidden"].as_array().unwrap().len(), 2);
    assert_eq!(v["hidden"][1]["count"], 3);
    assert_eq!(v["monthlyOutCents"], 1599);
}

#[test]
fn other_results_keep_their_transaction_ids() {
    let result = json!({ "items": [{ "id": 1, "transactionIds": [4, 5] }], "total": 1 });
    for op in ["transactions.list", "insights.list"] {
        let text = compact_result(op, &result, Some(&json!({})));
        assert!(text.contains("\"transactionIds\":[4,5]"), "{op}: {text}");
    }
}
