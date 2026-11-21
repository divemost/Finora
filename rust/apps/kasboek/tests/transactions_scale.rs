//! The Transactions page on the real core with a big household: what one page of the list costs on the database side.
//! `cargo test --release -p kasboek --test transactions_scale -- --nocapture --ignored` seeds 500,000 transactions.
use kb_db::Store;
use kb_service::{block_on, AppService, CoreService};
use serde_json::json;
use std::time::Instant;

/// `rows` transactions over two accounts, newest first by date, a category on three of four.
fn seed(service: &CoreService, rows: u32) {
    let script = format!(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {rows})
         INSERT INTO transactions (account_id, booking_date, amount_cents, currency, description, counterparty_name, category_id, fingerprint)
         SELECT 1 + i % 2, date('2026-11-15', '-' || (i / 700) || ' days'),
                CASE WHEN i % 5 = 2 THEN (i * 7919) % 250000 + 1 ELSE -((i * 7919) % 250000 + 1) END,
                'EUR', 'Payment no. ' || i, CASE i % 4 WHEN 0 THEN 'Supermarket' WHEN 1 THEN 'Landlord' WHEN 2 THEN 'Employer' ELSE 'Bakery' END,
                CASE WHEN i % 4 = 3 THEN NULL ELSE 1 + i % 10 END, 'seed-' || i
         FROM n"
    );
    service.with_core(move |w| w.core().db().expect("unlocked").execute_script(&script).expect("seed")).expect("worker");
}

#[test]
#[ignore = "seeds 500,000 transactions; run in release"]
fn page_reads_on_500k() {
    let service = CoreService::temporary(true).expect("service");
    let t = Instant::now();
    seed(&service, 500_000);
    println!("seeded in {:.2?}", t.elapsed());
    for (name, offset, extra) in [
        ("first page", 0, json!({})),
        ("deep page", 400_000, json!({})),
        ("account filter", 100_000, json!({ "accountId": 1 })),
        ("search", 0, json!({ "search": "no. 4999" })),
    ] {
        let mut input = json!({ "limit": 200, "offset": offset });
        input.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let t = Instant::now();
        let page = block_on(service.invoke("transactions.list", input)).expect("list");
        println!("{name:<16} {:>9.2?} total {} items {}", t.elapsed(), page["total"], page["items"].as_array().unwrap().len());
    }
}
