//! The engine on two databases: what one computer changes reaches the other, field by field, and both end up equal.
use kb_db::{DbKey, OpenOptions, SqliteStore, Store};
use kb_sync::engine::{self, Change};
use serde_json::json;
use std::path::Path;

const KEY: &str = "a1a1a1a1a1a1a1a100ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff";
const T0: i64 = 1_794_650_400_000;

fn open(file: &Path) -> SqliteStore {
    SqliteStore::open(file, &DbKey::from_hex(KEY).unwrap(), OpenOptions::default()).unwrap()
}

/// Two computers: the first with sync on, the second a copy of it (as a join makes one) under another id.
fn pair() -> (tempfile::TempDir, SqliteStore, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let a = open(&dir.path().join("a.db"));
    a.execute_script("INSERT INTO accounts (name, currency, kind, opening_balance_cents) VALUES ('Everyday', 'EUR', 'current', 100)")
        .unwrap();
    engine::enable(&a, "aaaaaaaa", T0).unwrap();
    a.snapshot_encrypted(&dir.path().join("b.db")).unwrap();
    let b = open(&dir.path().join("b.db"));
    engine::set_meta(&b, "deviceId", Some("bbbbbbbb")).unwrap();
    (dir, a, b)
}

fn one(db: &SqliteStore, sql: &str) -> String {
    use rusqlite::types::Value;
    match db.connection().query_row(sql, [], |r| r.get::<_, Value>(0)).unwrap() {
        Value::Integer(i) => i.to_string(),
        Value::Real(r) => r.to_string(),
        Value::Text(t) => t,
        Value::Null => "NULL".into(),
        Value::Blob(_) => "blob".into(),
    }
}

#[test]
fn a_new_row_travels_with_its_references_and_the_clock_stays_in_order() {
    let (_dir, a, b) = pair();
    a.execute_script(
        "INSERT INTO transactions (account_id, booking_date, amount_cents, currency, description, counterparty_name, category_id, fingerprint)
         VALUES (1, '2026-11-01', -1250, 'EUR', 'Lunch', 'Cafe', 1, 'fp-1')",
    )
    .unwrap();
    let changes = engine::flush(&a, "aaaaaaaa", T0).unwrap();
    assert_eq!(changes.len(), 1);
    let v = changes[0].to_value();
    assert_eq!((v["t"].as_str(), v["op"].as_str()), (Some("transactions"), Some("upsert")));
    // References travel as uids; the first stamp is the first tick after the starting point.
    assert_eq!(v["f"]["amount_cents"][0], json!(-1250));
    assert!(v["f"]["account_id"][0].as_str().unwrap().len() == 32);
    assert_eq!(v["f"]["description"][2], json!(null));
    let stamp = v["f"]["account_id"][1].as_str().unwrap();
    assert!(stamp.starts_with("001794650400000-0001-aaaaaaaa"), "{stamp}");
    let applied = engine::apply(&b, "bbbbbbbb", "aaaaaaaa", changes).unwrap();
    assert_eq!((applied.applied, applied.conflicts, applied.deferred), (1, 0, 0));
    assert_eq!(one(&b, "SELECT description || '/' || amount_cents FROM transactions"), "Lunch/-1250");
    // What B applied is not a local change of B.
    assert_eq!(one(&b, "SELECT count(*) FROM sync_outbox"), "0");
}

#[test]
fn whole_reals_are_integers_in_the_state_text_like_javascript() {
    let (_dir, a, _b) = pair();
    a.execute_script("UPDATE accounts SET fx_cost_pct = 2.0, opening_balance_cents = 3000000000").unwrap();
    let changes = engine::flush(&a, "aaaaaaaa", T0).unwrap();
    let v = changes[0].to_value();
    assert_eq!(v["f"]["fx_cost_pct"][0].to_string(), "2");
    assert_eq!(v["f"]["opening_balance_cents"][0].to_string(), "3000000000");
    let state = one(&a, "SELECT data FROM sync_rows WHERE tbl = 'accounts'");
    assert!(state.contains(r#""fx_cost_pct":2,"#) || state.contains(r#""fx_cost_pct":2}"#), "{state}");
    a.execute_script("UPDATE accounts SET fx_cost_pct = 2.5").unwrap();
    let v = engine::flush(&a, "aaaaaaaa", T0).unwrap()[0].to_value();
    assert_eq!(v["f"]["fx_cost_pct"][0].to_string(), "2.5");
}

#[test]
fn the_clock_counts_up_within_a_millisecond_and_moves_past_what_it_saw() {
    let (_dir, a, _b) = pair();
    let first = engine::tick(&a, "aaaaaaaa", T0 + 5).unwrap();
    let second = engine::tick(&a, "aaaaaaaa", T0 + 5).unwrap();
    assert_eq!(first, "001794650400005-0000-aaaaaaaa");
    assert_eq!(second, "001794650400005-0001-aaaaaaaa");
    // The wall clock going back does not make time go back.
    assert_eq!(engine::tick(&a, "aaaaaaaa", T0).unwrap(), "001794650400005-0002-aaaaaaaa");
    a.execute_script("UPDATE sync_meta SET value = '001794650400005-9999-aaaaaaaa' WHERE key = 'clock'").unwrap();
    assert_eq!(engine::tick(&a, "aaaaaaaa", T0).unwrap(), "001794650400006-0000-aaaaaaaa");
}

#[test]
fn a_clash_keeps_the_later_change_and_a_note_and_both_end_equal() {
    let (_dir, a, b) = pair();
    // Both change the name, A first; B has not seen A's change.
    a.execute_script("UPDATE accounts SET name = 'From A'").unwrap();
    b.execute_script("UPDATE accounts SET name = 'From B'").unwrap();
    let from_a = engine::flush(&a, "aaaaaaaa", T0 + 10).unwrap();
    let from_b = engine::flush(&b, "bbbbbbbb", T0 + 20).unwrap();
    let on_b = engine::apply(&b, "bbbbbbbb", "aaaaaaaa", from_a).unwrap();
    let on_a = engine::apply(&a, "aaaaaaaa", "bbbbbbbb", from_b).unwrap();
    assert_eq!((on_a.conflicts, on_b.conflicts), (1, 1));
    for db in [&a, &b] {
        assert_eq!(one(db, "SELECT name FROM accounts"), "From B");
    }
    let notes = engine::list_conflicts(&b).unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(
        notes[0].summary,
        "Account “From B”: name was changed on two computers. Kept the later change (“From B”); the other was “From A”."
    );
    assert_eq!(
        engine::list_conflicts(&a).unwrap()[0].summary,
        "Account “From A”: name was changed on two computers. Kept the later change (“From B”); the other was “From A”."
    );
    engine::dismiss_conflicts(&a).unwrap();
    assert!(engine::list_conflicts(&a).unwrap().is_empty());
}

#[test]
fn a_deletion_wins_over_edits_and_the_edit_is_noted() {
    let (_dir, a, b) = pair();
    a.execute_script("DELETE FROM accounts").unwrap();
    b.execute_script("UPDATE accounts SET bank = 'Edited later'").unwrap();
    let deleted = engine::flush(&a, "aaaaaaaa", T0 + 10).unwrap();
    let edited = engine::flush(&b, "bbbbbbbb", T0 + 20).unwrap();
    assert_eq!(deleted[0].to_value()["op"], "delete");
    let on_b = engine::apply(&b, "bbbbbbbb", "aaaaaaaa", deleted).unwrap();
    assert_eq!(on_b.conflicts, 1);
    assert_eq!(one(&b, "SELECT count(*) FROM accounts"), "0");
    // The late edit of a deleted row changes nothing on A.
    engine::apply(&a, "aaaaaaaa", "bbbbbbbb", edited).unwrap();
    assert_eq!(one(&a, "SELECT count(*) FROM accounts"), "0");
    assert!(engine::list_conflicts(&b).unwrap()[0]
        .summary
        .ends_with("was deleted on another computer, after it was changed here. It has been deleted."));
}

#[test]
fn a_change_whose_reference_is_missing_waits_and_applies_later() {
    let (_dir, a, b) = pair();
    a.execute_script("INSERT INTO categories (name, kind) VALUES ('Invented new', 'expense')").unwrap();
    let first = engine::flush(&a, "aaaaaaaa", T0 + 10).unwrap();
    a.execute_script("INSERT INTO rules (field, pattern, match, category_id) VALUES ('counterparty', 'shop', 'contains', (SELECT id FROM categories WHERE name = 'Invented new'))").unwrap();
    let second = engine::flush(&a, "aaaaaaaa", T0 + 20).unwrap();
    // The rule arrives before its category.
    let r = engine::apply(&b, "bbbbbbbb", "aaaaaaaa", second).unwrap();
    assert_eq!((r.applied, r.deferred), (0, 1));
    assert_eq!(one(&b, "SELECT count(*) FROM sync_pending"), "1");
    let r = engine::apply(&b, "bbbbbbbb", "aaaaaaaa", first).unwrap();
    assert_eq!((r.applied, r.deferred), (2, 0));
    assert_eq!(one(&b, "SELECT count(*) FROM rules WHERE pattern = 'shop'"), "1");
    assert_eq!(one(&b, "SELECT count(*) FROM sync_pending"), "0");
}

#[test]
fn the_same_category_made_twice_gets_another_name_and_changes_for_unknown_tables_wait() {
    let (_dir, a, b) = pair();
    a.execute_script("INSERT INTO categories (name, kind) VALUES ('Twice', 'expense')").unwrap();
    b.execute_script("INSERT INTO categories (name, kind) VALUES ('Twice', 'expense')").unwrap();
    let from_a = engine::flush(&a, "aaaaaaaa", T0 + 10).unwrap();
    engine::flush(&b, "bbbbbbbb", T0 + 10).unwrap();
    engine::apply(&b, "bbbbbbbb", "aaaaaaaa", from_a).unwrap();
    assert_eq!(
        one(&b, "SELECT group_concat(name, '|') FROM (SELECT name FROM categories WHERE name LIKE 'Twice%' ORDER BY name)"),
        "Twice|Twice (2)"
    );
    let newer = Change::from_value(json!({"t": "tomorrow", "u": "x", "op": "delete", "ts": "001794650500000-0000-cccccccc"})).unwrap();
    let r = engine::apply(&b, "bbbbbbbb", "cccccccc", vec![newer]).unwrap();
    assert_eq!((r.applied, r.deferred), (0, 0));
    assert!(one(&b, "SELECT change FROM sync_pending").starts_with(r#"{"t":"tomorrow","u":"x","op":"delete""#));
}

#[test]
fn damaged_changes_are_refused() {
    for bad in [
        json!(5),
        json!({"t": "accounts"}),
        json!({"t": "a", "u": "b", "op": "upsert", "f": {"x": [1, 2, null]}}),
        json!({"t": "a", "u": "b", "op": "nope"}),
    ] {
        assert_eq!(Change::from_value(bad).unwrap_err().code, "sync.bad_change");
    }
    assert!(Change::from_value(json!({"t": "a", "u": "b", "op": "upsert", "f": {"x": [1.0, "ts", null]}})).is_ok());
}
