//! `transactions.list` on a big household: what one page costs, and that the fast paths answer what the plain query answers.
//! `KB_SCALE_DIR=<folder> cargo test --release -p kb-core --test transactions_scale -- --nocapture --ignored` seeds 500,000
//! transactions (the folder holds the database; default: the system's temporary folder).
use kb_core::{Actor, Core, CoreConfig, FixedClock, SeededRng};
use kb_db::{DbKey, OpenOptions, SqliteStore, Store};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

const ROWS: u32 = 500_000;

/// `rows` transactions over two accounts, newest first by date, a category on three of four (as the Transactions page batch seeds).
fn seed(core: &Core<SqliteStore>, rows: u32) {
    for name in ["Current", "Savings"] {
        core.dispatch("accounts.create", json!({ "name": name }), Actor::User).expect("account");
    }
    let script = format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows})
         INSERT INTO transactions (account_id, booking_date, amount_cents, currency, description, counterparty_name, category_id, fingerprint)
         SELECT 1 + i % 2, date('2026-11-15', '-' || (i / 700) || ' days'),
                CASE WHEN i % 5 = 2 THEN (i * 7919) % 250000 + 1 ELSE -((i * 7919) % 250000 + 1) END,
                'EUR', 'Payment no. ' || i, CASE i % 4 WHEN 0 THEN 'Supermarket' WHEN 1 THEN 'Landlord' WHEN 2 THEN 'Employer' ELSE 'Bakery' END,
                CASE WHEN i % 4 = 3 THEN NULL ELSE 1 + i % 10 END, 'seed-' || i
         FROM n"
    );
    core.db().expect("unlocked").execute_script(&script).expect("seed");
}

fn list(core: &Core<SqliteStore>, input: Value) -> (Value, Duration) {
    let t = Instant::now();
    let page = core.dispatch("transactions.list", input, Actor::User).expect("list");
    (page, t.elapsed())
}

/// The plain query of the TypeScript core (one WHERE, one ORDER BY, the totals by a second query), for the filters this test uses.
fn reference(core: &Core<SqliteStore>, w: &str, arg: Option<&str>, limit: i64, offset: i64) -> (Vec<i64>, i64) {
    let conn = core.db().unwrap().connection();
    let args: Vec<&dyn rusqlite::ToSql> = arg.iter().map(|a| a as &dyn rusqlite::ToSql).collect();
    let ids = conn
        .prepare(&format!("SELECT t.id FROM transactions t {w} ORDER BY t.booking_date DESC, t.id DESC LIMIT {limit} OFFSET {offset}"))
        .unwrap()
        .query_map(args.as_slice(), |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let total = conn.query_row(&format!("SELECT count(*) FROM transactions t {w}"), args.as_slice(), |r| r.get(0)).unwrap();
    (ids, total)
}

fn ids(page: &Value) -> Vec<i64> {
    page["items"].as_array().unwrap().iter().map(|i| i["id"].as_i64().unwrap()).collect()
}

#[test]
#[ignore = "seeds 500,000 transactions; run in release"]
fn list_on_500k() {
    let dir = match std::env::var("KB_SCALE_DIR") {
        Ok(d) => tempfile::tempdir_in(d).unwrap(),
        Err(_) => tempfile::tempdir().unwrap(),
    };
    let key = DbKey::from_hex(&"a1".repeat(32)).unwrap();
    let store = SqliteStore::open(&dir.path().join("kasboek.db"), &key, OpenOptions::default()).unwrap();
    let core = Core::new(
        Some(store),
        Box::new(FixedClock { ms: 1_794_650_400_000, utc_offset_minutes: 0 }),
        Box::new(SeededRng::new(1)),
        CoreConfig { prefs_file: None, system_languages: vec!["en".into()] },
    );
    let t = Instant::now();
    seed(&core, ROWS);
    println!("seeded in {:.2?}", t.elapsed());

    // (name, input, the plain query's WHERE and argument, budget in ms)
    let cases: [(&str, Value, &str, Option<&str>, u64); 4] = [
        ("first page", json!({ "limit": 200, "offset": 0 }), "", None, 150),
        ("deep page", json!({ "limit": 200, "offset": 400_000 }), "", None, 400),
        ("account filter", json!({ "limit": 200, "offset": 100_000, "accountId": 1 }), "WHERE t.account_id = 1", None, 400),
        (
            "search",
            json!({ "limit": 200, "offset": 0, "search": "no. 4999" }),
            "WHERE (t.description LIKE ?1 ESCAPE '\\' OR t.counterparty_name LIKE ?1 ESCAPE '\\' OR t.communication LIKE ?1 ESCAPE '\\' OR t.notes LIKE ?1 ESCAPE '\\' OR t.bank_counterparty LIKE ?1 ESCAPE '\\' OR t.bank_description LIKE ?1 ESCAPE '\\')",
            Some("%no. 4999%"),
            600,
        ),
    ];
    let mut over = Vec::new();
    for (name, input, w, arg, budget) in cases {
        let (page, took) = list(&core, input.clone());
        println!("{name:<16} {took:>9.2?} total {} items {}", page["total"], page["items"].as_array().unwrap().len());
        let (want_ids, want_total) = reference(&core, w, arg, input["limit"].as_i64().unwrap(), input["offset"].as_i64().unwrap());
        assert_eq!(ids(&page), want_ids, "{name}: the same rows in the same order");
        assert_eq!(page["total"].as_i64().unwrap(), want_total, "{name}: the same total");
        if took.as_millis() > u128::from(budget) {
            over.push(format!("{name}: {took:?} is over {budget} ms"));
        }
    }

    // The same filter again with another offset: the totals are not worked out again.
    let (first, _) = list(&core, json!({ "limit": 200, "offset": 0 }));
    let (again, took) = list(&core, json!({ "limit": 200, "offset": 200 }));
    println!("{:<16} {took:>9.2?}", "next page");
    assert_eq!(again["total"], first["total"]);
    assert_eq!(again["inCents"], first["inCents"]);
    assert_eq!(again["outCents"], first["outCents"]);

    // A change shows at once, also in the totals.
    core.dispatch(
        "transactions.create",
        json!({ "accountId": 1, "bookingDate": "2026-12-31", "amountCents": 12345, "description": "new" }),
        Actor::User,
    )
    .unwrap();
    let (after, _) = list(&core, json!({ "limit": 200, "offset": 0 }));
    assert_eq!(after["total"].as_i64().unwrap(), first["total"].as_i64().unwrap() + 1);
    assert_eq!(after["inCents"].as_i64().unwrap(), first["inCents"].as_i64().unwrap() + 12345);
    assert_eq!(after["items"][0]["description"], "new");

    // Budgets are for release builds.
    assert!(cfg!(debug_assertions) || over.is_empty(), "{over:?}");
}
