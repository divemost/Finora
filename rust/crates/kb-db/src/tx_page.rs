//! `tx_page`: one page of a transactions list and the count and totals of the whole filter. The answer is what the plain query of the
//! TypeScript core gives (`listTransactions`: a WHERE, `ORDER BY booking_date DESC, id DESC`, a second query for the totals); the work is
//! cut down without changing the schema:
//!
//! - The totals of a filter are kept until the data changes (see [`Version`]), so the next page of the same filter does not count again.
//! - The amounts already in the main currency are added without calling `fx()`.
//! - A page is read in order from `idx_tx_account_date` (account, date, rowid: the order of the list), one cursor per account, merged
//!   in memory, instead of sorting the whole filter. A filter with few rows is left to the plain query, a search (which has to read
//!   every row anyway) collects the matching rows while it adds up the totals and keeps them in order for the next pages.
//! - A page behind the last row is empty without reading anything.
use crate::error::DbResult;
use crate::rows::{TxFilterRow, TxRow, TxTotals};
use crate::sqlite::SqliteStore;
use crate::sqlite_queries::{tx, tx_where, TX_SELECT};
use rusqlite::types::Value;
use rusqlite::{params_from_iter, Rows};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

/// Up to this many matching rows the plain query (a sort of the matches) is as good as anything.
const SMALL: i64 = 10_000;
/// Past this many rows of an account a scan of the table is quicker than a lookup per row.
const LOOKUPS: i64 = 20_000;
/// A search keeps its matching rows for the next pages up to this many; beyond it the pages are read from the index.
const KEPT: usize = 100_000;
/// Filters whose totals are remembered.
const ENTRIES: usize = 8;

/// `(booking_date, id)`: the sort key of a row. Larger is earlier in the list.
type Key = (String, i64);

/// What tells that the data of the connection has not changed since a cached total was worked out: the rows this connection wrote (also
/// by triggers), the commits of any other connection, and the reloads of the exchange rates the totals were converted with.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Version {
    changes: u64,
    data: i64,
    rates: u64,
}

struct Entry {
    filter: TxFilterRow,
    main: String,
    totals: TxTotals,
    /// All matching keys, newest first, when they were collected (a search) and not too many.
    keys: Option<Arc<Vec<Key>>>,
}

#[derive(Default)]
pub(crate) struct TxCache {
    version: Option<Version>,
    entries: Vec<Entry>,
}

impl SqliteStore {
    fn data_version(&self) -> DbResult<Version> {
        let data = self.conn.pragma_query_value(None, "data_version", |r| r.get::<_, i64>(0))?;
        Ok(Version { changes: self.conn.total_changes(), data, rates: self.rates.generation() })
    }
}

/// `amount_cents` in the main currency (`?1`): as it is when it already is, else `fx()` (NULL without a rate).
const CONVERTED: &str =
    "CASE WHEN t.currency = ?1 THEN CAST(t.amount_cents AS REAL) ELSE fx(t.amount_cents, t.currency, t.booking_date, ?1) END";

pub(crate) fn page(store: &SqliteStore, filter: &TxFilterRow, limit: i64, offset: i64, main: &str) -> DbResult<(Vec<TxRow>, TxTotals)> {
    let version = store.data_version()?;
    let cached = {
        let mut cache = store.tx_cache.borrow_mut();
        if cache.version != Some(version) {
            cache.version = Some(version);
            cache.entries.clear();
        }
        cache.entries.iter().find(|e| e.main == main && e.filter == *filter).map(|e| (e.totals.clone(), e.keys.clone()))
    };
    let (totals, keys) = match cached {
        Some(found) => found,
        None => {
            let (totals, keys) =
                if filter.search.is_some() { collect(store, filter, main)? } else { (aggregate(store, filter, main)?, None) };
            let mut cache = store.tx_cache.borrow_mut();
            if cache.entries.len() >= ENTRIES {
                cache.entries.remove(0);
            }
            cache.entries.push(Entry { filter: filter.clone(), main: main.to_owned(), totals: totals.clone(), keys: keys.clone() });
            (totals, keys)
        }
    };
    if offset >= totals.count {
        return Ok((Vec::new(), totals));
    }
    let items = match keys {
        Some(keys) => {
            let from = usize::try_from(offset).unwrap_or(usize::MAX).min(keys.len());
            let to = from.saturating_add(usize::try_from(limit).unwrap_or(usize::MAX)).min(keys.len());
            rows_by_id(store, keys[from..to].iter().map(|k| k.1))?
        }
        None if totals.count <= SMALL => plain(store, filter, limit, offset)?,
        None => {
            let ids = merged_ids(store, filter, limit, offset)?;
            rows_by_id(store, ids.into_iter())?
        }
    };
    Ok((items, totals))
}

/// Count and totals by one query (the filters a search does not use). A filter of an account (and dates) that holds many rows is read
/// by a scan of the table: following the index, every row would be a lookup of the amount and the currency.
fn aggregate(store: &SqliteStore, filter: &TxFilterRow, main: &str) -> DbResult<TxTotals> {
    let (w, args) = tx_where(filter);
    let by_index_only = filter.account_id.is_some() && filter.category.is_none() && filter.direction.is_none();
    let source = if by_index_only && count_by_index(store, &w, &args)? > LOOKUPS { "transactions t NOT INDEXED" } else { "transactions t" };
    let mut all = vec![Value::Text(main.to_owned())];
    all.extend(args);
    Ok(store.conn.prepare_cached(&format!(
        "SELECT count(*), coalesce(sum(CASE WHEN t.amount_cents > 0 THEN {CONVERTED} END), 0), coalesce(sum(CASE WHEN t.amount_cents < 0 THEN {CONVERTED} END), 0)
         FROM {source} {w}"
    ))?
    .query_row(params_from_iter(all), |r| Ok(TxTotals { count: r.get(0)?, income: r.get(1)?, outgoing: r.get(2)? }))?)
}

/// How many rows the covering index of the account and date has for the filter.
fn count_by_index(store: &SqliteStore, w: &str, args: &[Value]) -> DbResult<i64> {
    Ok(store.conn.prepare_cached(&format!("SELECT count(*) FROM transactions t {w}"))?.query_row(params_from_iter(args), |r| r.get(0))?)
}

/// One pass over the matching rows: the totals, and their keys in list order unless there are more than `KEPT`.
fn collect(store: &SqliteStore, filter: &TxFilterRow, main: &str) -> DbResult<(TxTotals, Option<Arc<Vec<Key>>>)> {
    let (w, args) = tx_where(filter);
    let mut all = vec![Value::Text(main.to_owned())];
    all.extend(args);
    let mut stmt = store.conn.prepare_cached(&format!(
        "SELECT t.id, t.booking_date, CASE WHEN t.amount_cents > 0 THEN {CONVERTED} END, CASE WHEN t.amount_cents < 0 THEN {CONVERTED} END
         FROM transactions t {w}"
    ))?;
    let mut rows = stmt.query(params_from_iter(all))?;
    let mut totals = TxTotals { count: 0, income: 0.0, outgoing: 0.0 };
    let mut keys = Some(Vec::new());
    while let Some(r) = rows.next()? {
        totals.count += 1;
        totals.income += r.get::<_, Option<f64>>(2)?.unwrap_or(0.0);
        totals.outgoing += r.get::<_, Option<f64>>(3)?.unwrap_or(0.0);
        if let Some(list) = keys.as_mut() {
            if list.len() < KEPT {
                list.push((r.get(1)?, r.get(0)?));
            } else {
                keys = None;
            }
        }
    }
    let keys = keys.map(|mut list| {
        list.sort_unstable_by(|a, b| b.cmp(a));
        Arc::new(list)
    });
    Ok((totals, keys))
}

/// The page by the original query: the planner picks the index of a selective filter and sorts the few matches.
fn plain(store: &SqliteStore, filter: &TxFilterRow, limit: i64, offset: i64) -> DbResult<Vec<TxRow>> {
    let (w, mut args) = tx_where(filter);
    args.push(Value::Integer(limit));
    args.push(Value::Integer(offset));
    let mut stmt = store.conn.prepare_cached(&format!("{TX_SELECT} {w} ORDER BY t.booking_date DESC, t.id DESC LIMIT ? OFFSET ?"))?;
    let items = stmt.query_map(params_from_iter(args), tx)?.collect::<Result<_, _>>()?;
    Ok(items)
}

fn rows_by_id(store: &SqliteStore, ids: impl Iterator<Item = i64>) -> DbResult<Vec<TxRow>> {
    let mut stmt = store.conn.prepare_cached(&format!("{TX_SELECT} WHERE t.id = ?"))?;
    let mut items = Vec::new();
    for id in ids {
        let mut rows = stmt.query_map([id], tx)?;
        if let Some(row) = rows.next() {
            items.push(row?);
        }
    }
    Ok(items)
}

fn next_key(rows: &mut Rows<'_>) -> DbResult<Option<Key>> {
    Ok(match rows.next()? {
        Some(r) => Some((r.get(1)?, r.get(0)?)),
        None => None,
    })
}

/// The ids of a page, read in order from the index of each account (`INDEXED BY`: the planner would sort for some filters) and merged.
fn merged_ids(store: &SqliteStore, filter: &TxFilterRow, limit: i64, offset: i64) -> DbResult<Vec<i64>> {
    let accounts: Vec<i64> = match filter.account_id {
        Some(id) => vec![id],
        None => store.conn.prepare_cached("SELECT id FROM accounts")?.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?,
    };
    let select = |account: i64| {
        let mut one = filter.clone();
        one.account_id = Some(account);
        let (w, args) = tx_where(&one);
        (format!("SELECT t.id, t.booking_date FROM transactions t INDEXED BY idx_tx_account_date {w} ORDER BY t.booking_date DESC, t.id DESC"), args)
    };
    if let [account] = accounts[..] {
        let (sql, mut args) = select(account);
        args.push(Value::Integer(limit));
        args.push(Value::Integer(offset));
        let mut stmt = store.conn.prepare_cached(&format!("{sql} LIMIT ? OFFSET ?"))?;
        let ids = stmt.query_map(params_from_iter(args), |r| r.get(0))?.collect::<Result<_, _>>()?;
        return Ok(ids);
    }
    let mut statements = Vec::with_capacity(accounts.len());
    let mut arguments = Vec::with_capacity(accounts.len());
    for &account in &accounts {
        let (sql, args) = select(account);
        statements.push(store.conn.prepare(&sql)?);
        arguments.push(args);
    }
    let mut cursors = Vec::with_capacity(accounts.len());
    for (stmt, args) in statements.iter_mut().zip(arguments) {
        cursors.push(stmt.query(params_from_iter(args))?);
    }
    let mut heads = BinaryHeap::new();
    for (i, cursor) in cursors.iter_mut().enumerate() {
        if let Some((date, id)) = next_key(cursor)? {
            heads.push((date, id, Reverse(i)));
        }
    }
    let end = offset.saturating_add(limit);
    let mut ids = Vec::new();
    let mut position = 0;
    while position < end {
        let Some((_, id, Reverse(i))) = heads.pop() else { break };
        if position >= offset {
            ids.push(id);
        }
        position += 1;
        if let Some((date, next)) = next_key(&mut cursors[i])? {
            heads.push((date, next, Reverse(i)));
        }
    }
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::DbKey;
    use crate::rows::{CategoryFilter, Direction};
    use crate::store::{OpenOptions, Store};

    /// The plain queries of the TypeScript core, for a filter.
    fn expected(store: &SqliteStore, filter: &TxFilterRow, limit: i64, offset: i64) -> (Vec<i64>, TxTotals) {
        let (w, args) = tx_where(filter);
        let mut page = args.clone();
        page.push(Value::Integer(limit));
        page.push(Value::Integer(offset));
        let ids = store
            .conn
            .prepare(&format!("SELECT t.id FROM transactions t {w} ORDER BY t.booking_date DESC, t.id DESC LIMIT ? OFFSET ?"))
            .unwrap()
            .query_map(params_from_iter(page), |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        let fx = "fx(t.amount_cents, t.currency, t.booking_date, ?)";
        let mut all = vec![Value::Text("EUR".into()), Value::Text("EUR".into())];
        all.extend(args);
        let totals = store
            .conn
            .query_row(
                &format!(
                    "SELECT count(*), coalesce(sum(CASE WHEN amount_cents > 0 THEN {fx} END), 0), coalesce(sum(CASE WHEN amount_cents < 0 THEN {fx} END), 0) FROM transactions t {w}"
                ),
                params_from_iter(all),
                |r| Ok(TxTotals { count: r.get(0)?, income: r.get(1)?, outgoing: r.get(2)? }),
            )
            .unwrap();
        (ids, totals)
    }

    #[test]
    fn every_way_to_read_a_page_gives_the_plain_answer() {
        let dir = tempfile::tempdir().unwrap();
        let key = DbKey::from_hex(&"a1".repeat(32)).unwrap();
        let store = SqliteStore::open(&dir.path().join("kasboek.db"), &key, OpenOptions::default()).unwrap();
        store
            .execute_script(
                "INSERT INTO accounts (name) VALUES ('A'), ('B'), ('C');
                 INSERT INTO categories (name, kind, sort_order) VALUES ('Food', 'expense', 1), ('Pay', 'income', 2);
                 INSERT INTO fx_rates (currency, date, per_eur, source) VALUES ('USD', '2026-01-01', 1.1, 'ecb'), ('USD', '2026-02-01', 1.25, 'ecb');
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 900)
                 INSERT INTO transactions (account_id, booking_date, amount_cents, currency, description, counterparty_name, category_id, fingerprint)
                 SELECT 1 + i % 3, date('2026-01-01', '+' || ((i * 7) % 45) || ' days'),
                        CASE WHEN i % 4 = 0 THEN i * 13 ELSE -(i * 17) END, CASE WHEN i % 9 = 0 THEN 'USD' WHEN i % 31 = 0 THEN 'XYZ' ELSE 'EUR' END,
                        'Payment ' || i, CASE i % 5 WHEN 0 THEN 'Shop_%' ELSE 'Bakery' END, CASE i % 3 WHEN 0 THEN NULL ELSE 1 + i % 2 END, 'f' || i
                 FROM n",
            )
            .unwrap();
        store.reload_fx_rates().unwrap();
        let filters = [
            TxFilterRow::default(),
            TxFilterRow { account_id: Some(2), ..Default::default() },
            TxFilterRow { account_id: Some(99), ..Default::default() },
            TxFilterRow { category: Some(CategoryFilter::None), ..Default::default() },
            TxFilterRow { category: Some(CategoryFilter::Id(2)), direction: Some(Direction::Out), ..Default::default() },
            TxFilterRow { account_id: Some(1), direction: Some(Direction::In), ..Default::default() },
            TxFilterRow { month: Some(("2026-01-01".into(), "2026-02-01".into())), ..Default::default() },
            TxFilterRow { account_id: Some(3), from: Some("2026-01-10".into()), to: Some("2026-02-10".into()), ..Default::default() },
            TxFilterRow { search: Some("Payment 1".into()), ..Default::default() },
            TxFilterRow { search: Some("shop_%".into()), account_id: Some(1), ..Default::default() },
            TxFilterRow { search: Some("nothing like it".into()), ..Default::default() },
        ];
        for filter in &filters {
            for (limit, offset) in [(10, 0), (50, 5), (200, 300), (7, 899), (10, 2000), (500, 0)] {
                let (want_ids, want_totals) = expected(&store, filter, limit, offset);
                let (rows, totals) = page(&store, filter, limit, offset, "EUR").unwrap();
                assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), want_ids, "{filter:?} {limit} {offset}");
                assert_eq!(totals, want_totals, "{filter:?}");
                // The paths a small test database does not take by itself.
                assert_eq!(aggregate(&store, filter, "EUR").unwrap(), want_totals, "{filter:?}");
                let plain_ids: Vec<i64> = plain(&store, filter, limit, offset).unwrap().iter().map(|r| r.id).collect();
                assert_eq!(plain_ids, want_ids, "plain {filter:?}");
                if offset < want_totals.count {
                    assert_eq!(merged_ids(&store, filter, limit, offset).unwrap(), want_ids, "merged {filter:?} {limit} {offset}");
                }
                if filter.search.is_some() {
                    let (collected, keys) = collect(&store, filter, "EUR").unwrap();
                    assert_eq!(collected, want_totals, "collected {filter:?}");
                    let keys = keys.unwrap();
                    let from = usize::try_from(offset).unwrap().min(keys.len());
                    let to = (from + usize::try_from(limit).unwrap()).min(keys.len());
                    assert_eq!(keys[from..to].iter().map(|k| k.1).collect::<Vec<_>>(), want_ids, "kept {filter:?}");
                }
            }
        }
    }

    #[test]
    fn totals_are_worked_out_again_after_a_change_and_not_before() {
        let dir = tempfile::tempdir().unwrap();
        let key = DbKey::from_hex(&"a1".repeat(32)).unwrap();
        let store = SqliteStore::open(&dir.path().join("kasboek.db"), &key, OpenOptions::default()).unwrap();
        store
            .execute_script(
                "INSERT INTO accounts (name) VALUES ('A');
                 INSERT INTO fx_rates (currency, date, per_eur, source) VALUES ('USD', '2026-01-01', 2.0, 'ecb');
                 INSERT INTO transactions (account_id, booking_date, amount_cents, currency, description, fingerprint) VALUES
                   (1, '2026-01-05', 1000, 'USD', 'a', 'a'), (1, '2026-01-06', -400, 'EUR', 'b', 'b')",
            )
            .unwrap();
        store.reload_fx_rates().unwrap();
        let filter = TxFilterRow::default();
        let first = page(&store, &filter, 10, 0, "EUR").unwrap().1;
        assert_eq!((first.count, first.income, first.outgoing), (2, 500.0, -400.0));
        assert_eq!(store.tx_cache.borrow().entries.len(), 1);
        // A change by this connection, then new rates for the same rows.
        store.execute_script("INSERT INTO transactions (account_id, booking_date, amount_cents, description, fingerprint) VALUES (1, '2026-01-07', 100, 'c', 'c')").unwrap();
        assert_eq!(page(&store, &filter, 10, 0, "EUR").unwrap().1.income, 600.0);
        store.execute_script("UPDATE fx_rates SET per_eur = 4.0").unwrap();
        assert_eq!(page(&store, &filter, 10, 0, "EUR").unwrap().1.income, 600.0, "the rates are loaded when asked");
        store.reload_fx_rates().unwrap();
        assert_eq!(page(&store, &filter, 10, 0, "EUR").unwrap().1.income, 350.0);
        // Another main currency is another entry.
        assert_eq!(page(&store, &filter, 10, 0, "USD").unwrap().1.income, 1400.0);
    }
}
