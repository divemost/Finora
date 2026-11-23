//! The sync engine, without files, crypto or network: a port of src/core/sync.ts, so that two databases can be tested against each
//! other (and against the TypeScript engine: the parity suite lets one of each sync through one folder).
//!
//! - Triggers (kb-db `sync_schema`) note which rows changed. [`flush`] turns those into a change list: per row, the fields that
//!   changed, each with a timestamp. `sync_rows` remembers the last synced state of every row.
//! - [`apply`] merges another computer's changes field by field: the newer timestamp wins. When the other computer changed a field
//!   without having seen this computer's latest value for it (a real clash), a note is kept so nothing disappears silently. A
//!   deletion always wins over edits.
//! - Timestamps are hybrid logical clocks: wall time, a counter and the device id, so they sort the same everywhere and a change
//!   made after seeing another one always sorts after it.
use crate::error::{SyncError, SyncResult};
use crate::jsjson::{self, cmp16, js_string, slice16};
use kb_db::queries::sync::{ConflictRow, StoredState};
use kb_db::sync_schema::{TableSpec, SYNC_TABLES};
use kb_db::{Cell, DbError, Store};
use serde_json::{Map, Value};
use std::cmp::Ordering;

/// What a synced row holds: a field's value is null, a number or a text.
type Row = Map<String, Value>;

/// A change to one row, as it travels: `{t, u, op: 'upsert', f: {field: [value, timestamp, the timestamp the sender had before]}}`
/// or `{t, u, op: 'delete', ts}`. The object is kept as it came (key order and all), because a change that has to wait is stored
/// as the text it arrived in.
#[derive(Debug, Clone, PartialEq)]
pub struct Change(Map<String, Value>);

/// What a change does, looked at.
enum Op<'a> {
    Upsert(&'a Map<String, Value>),
    Delete(&'a str),
}

fn bad(why: &str) -> SyncError {
    SyncError::new("sync.bad_change", format!("A sync file holds a change this version cannot read ({why})."))
}

impl Change {
    pub fn upsert(table: &str, uid: &str, fields: Map<String, Value>) -> Self {
        let mut m = Map::new();
        m.insert("t".into(), table.into());
        m.insert("u".into(), uid.into());
        m.insert("op".into(), "upsert".into());
        m.insert("f".into(), Value::Object(fields));
        Self(m)
    }

    pub fn delete(table: &str, uid: &str, ts: &str) -> Self {
        let mut m = Map::new();
        m.insert("t".into(), table.into());
        m.insert("u".into(), uid.into());
        m.insert("op".into(), "delete".into());
        m.insert("ts".into(), ts.into());
        Self(m)
    }

    /// Checks the shape of a change that came from a file and makes whole numbers integers (`JSON.parse` of a number).
    pub fn from_value(mut value: Value) -> SyncResult<Self> {
        jsjson::normalize(&mut value);
        let Value::Object(m) = value else { return Err(bad("not an object")) };
        let text = |k: &str| m.get(k).and_then(Value::as_str).is_some();
        if !text("t") || !text("u") {
            return Err(bad("no table or id"));
        }
        match m.get("op").and_then(Value::as_str) {
            Some("delete") if text("ts") => {}
            Some("upsert") => {
                let Some(Value::Object(f)) = m.get("f") else { return Err(bad("no fields")) };
                for entry in f.values() {
                    let ok = matches!(entry, Value::Array(a) if a.len() == 3
                        && matches!(a[0], Value::Null | Value::Number(_) | Value::String(_))
                        && a[1].is_string()
                        && matches!(a[2], Value::Null | Value::String(_)));
                    if !ok {
                        return Err(bad("a field"));
                    }
                }
            }
            _ => return Err(bad("unknown kind")),
        }
        Ok(Self(m))
    }

    pub fn to_value(&self) -> Value {
        Value::Object(self.0.clone())
    }

    /// The text a waiting change is stored as.
    fn to_json(&self) -> String {
        jsjson::stringify(&Value::Object(self.0.clone()), None)
    }

    pub fn table(&self) -> &str {
        self.0.get("t").and_then(Value::as_str).unwrap_or_default()
    }

    pub fn uid(&self) -> &str {
        self.0.get("u").and_then(Value::as_str).unwrap_or_default()
    }

    fn op(&self) -> Op<'_> {
        match (self.0.get("f"), self.0.get("ts")) {
            (Some(Value::Object(f)), _) => Op::Upsert(f),
            (_, Some(Value::String(ts))) => Op::Delete(ts),
            _ => Op::Delete(""),
        }
    }
}

/// The last synced state of a row: its values, when each last changed, and whether it was deleted.
#[derive(Debug, Clone, Default)]
struct RowState {
    data: Row,
    ts: Map<String, Value>,
    deleted: Option<String>,
}

impl RowState {
    fn ts_of(&self, field: &str) -> Option<&str> {
        self.ts.get(field).and_then(Value::as_str)
    }
}

fn spec_of(table: &str) -> Option<&'static TableSpec> {
    SYNC_TABLES.iter().find(|s| s.table == table)
}

/// `Number(text)` for the digits of a timestamp; `None` where JavaScript would get `NaN`.
fn js_int(text: &str) -> Option<i64> {
    let t = text.trim();
    if t.is_empty() {
        Some(0)
    } else {
        t.parse().ok()
    }
}

/* ---------- Meta, clock ---------- */

pub fn get_meta<S: Store>(db: &S, key: &str) -> SyncResult<Option<String>> {
    Ok(db.sync_meta_get(key)?)
}

pub fn set_meta<S: Store>(db: &S, key: &str, value: Option<&str>) -> SyncResult<()> {
    Ok(db.sync_meta_set(key, value)?)
}

/// A new timestamp, later than anything this database has seen: `<15 digits of ms>-<4 digits of counter>-<device>`.
pub fn tick<S: Store>(db: &S, device: &str, now_ms: i64) -> SyncResult<String> {
    let last = get_meta(db, "clock")?;
    let (mut ms, mut counter) = (now_ms, 0i64);
    if let Some(last) = last.filter(|l| !l.is_empty()) {
        let last_ms = js_int(&slice16(&last, 0, Some(15)));
        let last_counter = js_int(&slice16(&last, 16, Some(20)));
        if let Some(last_ms) = last_ms.filter(|m| *m >= ms) {
            ms = last_ms;
            counter = last_counter.unwrap_or(0) + 1;
            // Keep the counter at four digits so timestamps keep sorting as text.
            if counter > 9999 {
                ms += 1;
                counter = 0;
            }
        }
    }
    let ts = format!("{ms:0>15}-{counter:0>4}-{device}");
    set_meta(db, "clock", Some(&ts))?;
    Ok(ts)
}

/// Moves the clock past a timestamp from elsewhere.
fn observe<S: Store>(db: &S, ts: &str) -> SyncResult<()> {
    let last = get_meta(db, "clock")?;
    let head = slice16(ts, 0, Some(20));
    let later = match last.as_deref().filter(|l| !l.is_empty()) {
        None => true,
        Some(l) => cmp16(&head, &slice16(l, 0, Some(20))) == Ordering::Greater,
    };
    if later {
        let device = last.as_deref().map_or_else(|| "x".to_owned(), |l| slice16(l, 21, None));
        set_meta(db, "clock", Some(&format!("{head}-{device}")))?;
    }
    Ok(())
}

pub fn is_enabled<S: Store>(db: &S) -> SyncResult<bool> {
    Ok(db.sync_is_enabled()?)
}

/* ---------- Rows <-> records ---------- */

fn cell_value(cell: &Cell) -> Value {
    match cell {
        Cell::Int(i) => Value::from(*i),
        Cell::Real(r) => jsjson::js_number(*r),
        Cell::Text(t) => Value::String(t.clone()),
        Cell::Null | Cell::Blob(_) => Value::Null,
    }
}

fn value_cell(value: &Value) -> Cell {
    match value {
        Value::Number(n) => n.as_i64().map(Cell::Int).unwrap_or_else(|| Cell::Real(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => Cell::Text(s.clone()),
        _ => Cell::Null,
    }
}

fn fk_table(s: &TableSpec, column: &str) -> Option<&'static str> {
    s.fks.iter().find(|(c, _)| *c == column).map(|(_, t)| *t)
}

/// `uidOf`.
fn uid_of<S: Store>(db: &S, table: &str, cell: &Cell) -> SyncResult<Value> {
    let id = match cell {
        Cell::Int(i) => *i,
        Cell::Real(r) if r.fract() == 0.0 && r.abs() < 9.0e15 => *r as i64,
        _ => return Ok(Value::Null),
    };
    Ok(db.sync_uid_of(table, id)?.map_or(Value::Null, Value::String))
}

/// The row as it travels: its fields, with foreign keys as uids. `None` when it doesn't exist or isn't synced.
fn read_record<S: Store>(db: &S, s: &TableSpec, uid: &str) -> SyncResult<Option<Row>> {
    let Some(cells) = db.sync_read_row(s, uid)? else { return Ok(None) };
    let mut out = Row::new();
    for (column, cell) in s.cols.iter().zip(&cells) {
        let value = match fk_table(s, column) {
            Some(table) => uid_of(db, table, cell)?,
            None => cell_value(cell),
        };
        out.insert((*column).to_owned(), value);
    }
    Ok(Some(out))
}

fn read_state<S: Store>(db: &S, table: &str, uid: &str) -> SyncResult<Option<RowState>> {
    let Some(stored) = db.sync_state_get(table, uid)? else { return Ok(None) };
    let corrupt = || SyncError::new("sync.bad_state", "The sync bookkeeping of this data is damaged. Stop syncing and start again.");
    let parse = |text: &str| match jsjson::parse(text) {
        Ok(Value::Object(m)) => Ok(m),
        _ => Err(corrupt()),
    };
    let (data, ts) = (parse(&stored.data)?, parse(&stored.ts)?);
    Ok(Some(RowState { data, ts, deleted: stored.deleted }))
}

fn write_state<S: Store>(db: &S, table: &str, uid: &str, st: &RowState) -> SyncResult<()> {
    let stored = StoredState {
        data: jsjson::stringify(&Value::Object(st.data.clone()), None),
        ts: jsjson::stringify(&Value::Object(st.ts.clone()), None),
        deleted: st.deleted.clone(),
    };
    Ok(db.sync_state_put(table, uid, &stored)?)
}

/// `(a ?? null) === (b ?? null)`.
fn same(a: Option<&Value>, b: Option<&Value>) -> bool {
    a.unwrap_or(&Value::Null) == b.unwrap_or(&Value::Null)
}

/* ---------- Turning sync on ---------- */

/// Starts recording changes, with everything currently here as the synced starting point. Used by the first computer; others start
/// from its snapshot, which carries this state along.
pub fn enable<S: Store>(db: &S, device: &str, now_ms: i64) -> SyncResult<()> {
    db.transaction::<_, SyncError, _>(|db| {
        // One timestamp for the whole starting point: every later change sorts after it.
        let ts = tick(db, device, now_ms)?;
        for s in SYNC_TABLES {
            for uid in db.sync_uids(s.table)? {
                if read_state(db, s.table, &uid)?.is_some() {
                    continue;
                }
                let Some(rec) = read_record(db, s, &uid)? else { continue };
                let stamps = rec.keys().map(|k| (k.clone(), Value::String(ts.clone()))).collect();
                write_state(db, s.table, &uid, &RowState { data: rec, ts: stamps, deleted: None })?;
            }
        }
        Ok(db.sync_switch_on()?)
    })
}

pub fn disable<S: Store>(db: &S) -> SyncResult<()> {
    Ok(db.sync_switch_off()?)
}

/* ---------- Outgoing ---------- */

/// Collects the local changes since the last flush, marks them as synced and returns them.
pub fn flush<S: Store>(db: &S, device: &str, now_ms: i64) -> SyncResult<Vec<Change>> {
    db.transaction::<_, SyncError, _>(|db| {
        let mut changes = Vec::new();
        let mut pending = db.sync_outbox_pending()?;
        // Parents before children, so the receiver can resolve references in one pass.
        let order = |table: &str| SYNC_TABLES.iter().position(|s| s.table == table).unwrap_or(99);
        pending.sort_by_key(|(tbl, _)| order(tbl));
        for (tbl, uid) in pending {
            let Some(s) = spec_of(&tbl) else { continue };
            let rec = read_record(db, s, &uid)?;
            let prev = read_state(db, &tbl, &uid)?;
            let Some(rec) = rec else {
                if let Some(prev) = prev.filter(|p| p.deleted.is_none()) {
                    let ts = tick(db, device, now_ms)?;
                    changes.push(Change::delete(&tbl, &uid, &ts));
                    write_state(db, &tbl, &uid, &RowState { deleted: Some(ts), ..prev })?;
                }
                continue;
            };
            // A row deleted elsewhere stays deleted (deletion wins); local edits to it are not sent.
            if prev.as_ref().is_some_and(|p| p.deleted.is_some()) {
                continue;
            }
            let mut f = Map::new();
            let mut next = prev.clone().unwrap_or_default();
            for c in s.cols {
                if prev.as_ref().is_some_and(|p| p.data.contains_key(*c) && same(p.data.get(*c), rec.get(*c))) {
                    continue;
                }
                let ts = tick(db, device, now_ms)?;
                let value = rec.get(*c).cloned().unwrap_or(Value::Null);
                let base = prev.as_ref().and_then(|p| p.ts_of(c)).map_or(Value::Null, |b| Value::String(b.to_owned()));
                f.insert((*c).to_owned(), Value::Array(vec![value.clone(), Value::String(ts.clone()), base]));
                next.data.insert((*c).to_owned(), value);
                next.ts.insert((*c).to_owned(), Value::String(ts));
            }
            if f.is_empty() {
                continue;
            }
            changes.push(Change::upsert(&tbl, &uid, f));
            write_state(db, &tbl, &uid, &next)?;
        }
        db.sync_outbox_clear()?;
        Ok(changes)
    })
}

/* ---------- Incoming ---------- */

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ApplyResult {
    pub applied: usize,
    pub conflicts: usize,
    pub deferred: usize,
}

enum Written {
    Ok,
    MissingRef,
    Skipped,
}

/// `idOf`: `Some(None)` is a null reference, `None` a row that is not here (yet).
fn id_of<S: Store>(db: &S, table: &str, uid: &Value) -> SyncResult<Option<Option<i64>>> {
    let text = match uid {
        Value::Null => return Ok(Some(None)),
        Value::String(s) => s.clone(),
        other => js_string(other),
    };
    Ok(db.sync_id_of(table, &text)?.map(Some))
}

/// Writes one row to its table (insert or update), mapping uids back to local ids.
fn write_row<S: Store>(db: &S, s: &TableSpec, uid: &str, data: &Row, exists: bool) -> SyncResult<Written> {
    let mut values: Vec<(&'static str, Cell)> = Vec::new();
    for c in s.cols {
        let Some(value) = data.get(*c) else { continue };
        match fk_table(s, c) {
            Some(table) => match id_of(db, table, value)? {
                None => return Ok(Written::MissingRef),
                Some(id) => values.push((c, id.map_or(Cell::Null, Cell::Int))),
            },
            None => values.push((c, value_cell(value))),
        }
    }
    for attempt in 0..20 {
        match db.sync_write_row(s.table, uid, exists, &values) {
            Ok(()) => return Ok(Written::Ok),
            Err(DbError::Unique(_)) => {
                // The same thing made on two computers under different ids.
                let name = values.iter().position(|(c, v)| *c == "name" && matches!(v, Cell::Text(_)));
                let iban = values.iter().position(|(c, v)| *c == "iban" && !matches!(v, Cell::Null));
                if let (true, Some(at)) = (s.table == "categories", name) {
                    let original = data.get("name").map(js_string).unwrap_or_default();
                    values[at].1 = Cell::Text(format!("{original} ({})", attempt + 2));
                } else if let (true, Some(at)) = (s.table == "accounts", iban) {
                    values[at].1 = Cell::Null;
                } else {
                    return Ok(Written::Skipped);
                }
            }
            Err(e) => {
                if !exists && e.to_string().contains("NOT NULL") {
                    return Ok(Written::MissingRef);
                }
                return Err(e.into());
            }
        }
    }
    Ok(Written::Skipped)
}

/// Bookkeeping fields: merged like the others, but never worth a note.
const QUIET: [&str; 3] = ["updated_at", "created_at", "sort_order"];

fn label(field: &str) -> String {
    match field {
        "category_id" => "category".to_owned(),
        "account_id" => "account".to_owned(),
        "amount_cents" => "amount".to_owned(),
        "booking_date" => "date".to_owned(),
        "counterparty_name" => "counterparty".to_owned(),
        "opening_balance_cents" => "opening balance".to_owned(),
        "value_cents" => "value".to_owned(),
        "per_eur" => "rate".to_owned(),
        other => other.replace('_', " "),
    }
}

fn show(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => "empty".to_owned(),
        Some(Value::String(s)) if s.is_empty() => "empty".to_owned(),
        Some(Value::Number(n)) => jsjson::number(n),
        Some(other) => format!("“{}”", slice16(&js_string(other), 0, Some(60))),
    }
}

/// JavaScript truthiness of a value from a change.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::Bool(b)) => *b,
        Some(_) => true,
    }
}

fn describe(table: &str, data: &Row) -> String {
    let text = |key: &str, otherwise: &str| data.get(key).filter(|v| !v.is_null()).map_or_else(|| otherwise.to_owned(), js_string);
    match table {
        "transactions" => {
            let who = ["counterparty_name", "description"].iter().find_map(|k| truthy(data.get(*k)).then(|| js_string(&data[*k])));
            format!("Transaction “{}” ({})", slice16(&who.unwrap_or_else(|| "?".to_owned()), 0, Some(50)), text("booking_date", ""))
        }
        "accounts" => format!("Account “{}”", text("name", "?")),
        "categories" => format!("Category “{}”", text("name", "?")),
        "budgets" => format!("Budget for {}", text("month", "?")),
        "rules" => format!("Rule “{}”", text("pattern", "?")),
        "valuations" => format!("Value on {}", text("date", "?")),
        "recurring_marks" => {
            let key = text("key", "?");
            let key = key.strip_prefix("in:").or_else(|| key.strip_prefix("out:")).unwrap_or(&key).to_owned();
            format!("Fixed cost “{key}”")
        }
        other => other.replace('_', " "),
    }
}

/// Applies changes from another computer. Runs inside one transaction; the triggers don't record these writes as local changes.
pub fn apply<S: Store>(db: &S, me: &str, from: &str, changes: Vec<Change>) -> SyncResult<ApplyResult> {
    db.transaction::<_, SyncError, _>(|db| {
        let mut result = ApplyResult::default();
        db.sync_set_applying(true)?;
        // New changes, then earlier deferred ones (their references may have arrived), repeated while that makes progress.
        let mut queue: Vec<(String, Change)> = changes.into_iter().map(|c| (from.to_owned(), c)).collect();
        for waiting in db.sync_pending_take()? {
            let value = jsjson::parse(&waiting.change).map_err(|_| bad("a waiting change"))?;
            queue.push((waiting.device, Change::from_value(value)?));
        }
        let mut touched_fx = false;
        // Changes for a table this version doesn't know (a newer computer added it). The cursor moves past their file, so they are
        // kept here and applied once an update knows the table.
        let mut unknown: Vec<(String, Change)> = Vec::new();
        loop {
            let mut deferred: Vec<(String, Change)> = Vec::new();
            let applied_before = result.applied;
            for (device, c) in queue {
                let Some(s) = spec_of(c.table()) else {
                    unknown.push((device, c));
                    continue;
                };
                if c.table() == "fx_rates" {
                    touched_fx = true;
                }
                let prev = read_state(db, c.table(), c.uid())?;
                match c.op() {
                    Op::Delete(ts) => {
                        observe(db, ts)?;
                        if prev.as_ref().is_some_and(|p| p.deleted.is_some()) {
                            continue;
                        }
                        if let Some(prev) = &prev {
                            let suffix = format!("-{me}");
                            let edited_later = prev
                                .ts
                                .values()
                                .filter_map(Value::as_str)
                                .any(|t| cmp16(t, ts) == Ordering::Greater && t.ends_with(&suffix));
                            if edited_later {
                                note(
                                    db,
                                    &mut result,
                                    &format!(
                                        "{} was deleted on another computer, after it was changed here. It has been deleted.",
                                        describe(c.table(), &prev.data)
                                    ),
                                )?;
                            }
                        }
                        // Transactions point at categories/accounts: let the database's own rules handle it.
                        db.sync_delete_row(s.table, c.uid())?;
                        let (data, stamps) = prev.map(|p| (p.data, p.ts)).unwrap_or_default();
                        write_state(db, c.table(), c.uid(), &RowState { data, ts: stamps, deleted: Some(ts.to_owned()) })?;
                        result.applied += 1;
                    }
                    Op::Upsert(f) => {
                        for entry in f.values() {
                            if let Some(ts) = entry.get(1).and_then(Value::as_str) {
                                observe(db, ts)?;
                            }
                        }
                        if prev.as_ref().is_some_and(|p| p.deleted.is_some()) {
                            continue;
                        }
                        let had_state = prev.is_some();
                        let mut next = prev.map(|p| RowState { deleted: None, ..p }).unwrap_or_default();
                        let mut changed = Row::new();
                        for (field, entry) in f {
                            let (value, ts, base) = (&entry[0], entry[1].as_str().unwrap_or_default(), entry[2].as_str());
                            let local_ts = next.ts_of(field).map(str::to_owned);
                            // A real clash: the sender hadn't seen the value this computer wrote.
                            let clash = !QUIET.contains(&field.as_str())
                                && had_state
                                && local_ts.as_deref().is_some_and(|l| l.ends_with(&format!("-{me}")) && base != Some(l))
                                && !same(next.data.get(field), Some(value));
                            let newer = local_ts.as_deref().is_none_or(|l| cmp16(ts, l) == Ordering::Greater);
                            if newer {
                                if clash {
                                    note(
                                        db,
                                        &mut result,
                                        &format!(
                                            "{}: {} was changed on two computers. Kept the later change ({}); the other was {}.",
                                            describe(c.table(), &next.data),
                                            label(field),
                                            show(Some(value)),
                                            show(next.data.get(field))
                                        ),
                                    )?;
                                }
                                next.data.insert(field.clone(), value.clone());
                                next.ts.insert(field.clone(), Value::String(ts.to_owned()));
                                changed.insert(field.clone(), value.clone());
                            } else if clash {
                                note(
                                    db,
                                    &mut result,
                                    &format!(
                                        "{}: {} was changed on two computers. Kept the later change ({}); the other was {}.",
                                        describe(c.table(), &next.data),
                                        label(field),
                                        show(next.data.get(field)),
                                        show(Some(value))
                                    ),
                                )?;
                            }
                        }
                        if changed.is_empty() && had_state {
                            continue;
                        }
                        let exists = db.sync_row_exists(c.table(), c.uid())?;
                        let outcome = write_row(db, s, c.uid(), if exists { &changed } else { &next.data }, exists)?;
                        if matches!(outcome, Written::MissingRef) {
                            deferred.push((device, c));
                            continue;
                        }
                        write_state(db, c.table(), c.uid(), &next)?;
                        result.applied += 1;
                    }
                }
            }
            if deferred.is_empty() || result.applied == applied_before {
                for (device, c) in &deferred {
                    db.sync_pending_add(device, &c.to_json())?;
                }
                result.deferred = deferred.len();
                break;
            }
            queue = deferred;
        }
        for (device, c) in &unknown {
            db.sync_pending_add(device, &c.to_json())?;
        }
        if touched_fx {
            db.reload_fx_rates()?;
        }
        db.sync_set_applying(false)?;
        Ok(result)
    })
}

fn note<S: Store>(db: &S, result: &mut ApplyResult, summary: &str) -> SyncResult<()> {
    db.sync_conflict_add(summary)?;
    result.conflicts += 1;
    Ok(())
}

/* ---------- Cursors and conflicts ---------- */

/// For each other computer, the number of the last change file applied.
pub fn cursors<S: Store>(db: &S) -> SyncResult<Map<String, Value>> {
    match get_meta(db, "cursors")? {
        None => Ok(Map::new()),
        Some(text) => match jsjson::parse(&text) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err(SyncError::new("sync.bad_state", "The sync bookkeeping of this data is damaged. Stop syncing and start again.")),
        },
    }
}

pub fn cursor_of<S: Store>(db: &S, device: &str) -> SyncResult<i64> {
    Ok(cursors(db)?.get(device).and_then(Value::as_i64).unwrap_or(0))
}

pub fn set_cursor<S: Store>(db: &S, device: &str, seq: i64) -> SyncResult<()> {
    let mut all = cursors(db)?;
    all.insert(device.to_owned(), Value::from(seq));
    set_meta(db, "cursors", Some(&jsjson::stringify(&Value::Object(all), None)))
}

pub fn list_conflicts<S: Store>(db: &S) -> SyncResult<Vec<ConflictRow>> {
    Ok(db.sync_conflicts()?)
}

pub fn dismiss_conflicts<S: Store>(db: &S) -> SyncResult<()> {
    Ok(db.sync_conflicts_dismiss()?)
}
