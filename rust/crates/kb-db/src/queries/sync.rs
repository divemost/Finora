//! Typed queries of the sync tables (`sync_*`, the `uid` columns of the synced tables), batch B6: the SQL is copied verbatim from
//! src/core/sync.ts; the trait and its `impl for SqliteStore` stay in this file. The merge decisions (hybrid clock, field by field,
//! clashes) are in `kb-sync`, which never writes SQL.
use crate::error::DbResult;
use crate::sqlite::SqliteStore;
use crate::store::Cell;
use crate::sync_schema::TableSpec;
use rusqlite::types::Value;
use rusqlite::{params, OptionalExtension};

/// A row of `sync_rows`: the last synced state of one row. `data` and `ts` are JSON text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredState {
    pub data: String,
    pub ts: String,
    pub deleted: Option<String>,
}

/// A row of `sync_conflicts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictRow {
    pub id: i64,
    pub at: String,
    pub summary: String,
}

/// A row of `sync_pending`: a change that waits for a row it refers to (or for a newer version of Kasboek). `change` is JSON text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRow {
    pub device: String,
    pub change: String,
}

pub trait SyncQueries {
    /// `getMeta`.
    fn sync_meta_get(&self, key: &str) -> DbResult<Option<String>>;
    /// `setMeta`: a `None` value forgets the key.
    fn sync_meta_set(&self, key: &str, value: Option<&str>) -> DbResult<()>;
    /// `isEnabled`.
    fn sync_is_enabled(&self) -> DbResult<bool>;
    /// `setApplying`: while on, the triggers do not record writes as local changes.
    fn sync_set_applying(&self, on: bool) -> DbResult<()>;
    /// The end of `enable`: forget the outbox, record changes from now on.
    fn sync_switch_on(&self) -> DbResult<()>;
    /// `disable`: stop recording and forget the outbox.
    fn sync_switch_off(&self) -> DbResult<()>;
    /// `uidOf`: the global id of a local row.
    fn sync_uid_of(&self, table: &str, id: i64) -> DbResult<Option<String>>;
    /// `idOf`: the local id of a global one.
    fn sync_id_of(&self, table: &str, uid: &str) -> DbResult<Option<i64>>;
    /// `readRecord` without the foreign keys mapped: the values of `spec.cols`, in that order; `None` when the row does not exist
    /// or is not synced.
    fn sync_read_row(&self, spec: &TableSpec, uid: &str) -> DbResult<Option<Vec<Cell>>>;
    fn sync_row_exists(&self, table: &str, uid: &str) -> DbResult<bool>;
    /// Every row of the table that has a global id.
    fn sync_uids(&self, table: &str) -> DbResult<Vec<String>>;
    fn sync_state_get(&self, table: &str, uid: &str) -> DbResult<Option<StoredState>>;
    fn sync_state_put(&self, table: &str, uid: &str, state: &StoredState) -> DbResult<()>;
    /// `SELECT DISTINCT tbl, uid FROM sync_outbox`, in the order the engine returns them.
    fn sync_outbox_pending(&self) -> DbResult<Vec<(String, String)>>;
    fn sync_outbox_clear(&self) -> DbResult<()>;
    /// `writeRow`: inserts the row (with its uid) or, when `exists`, updates it. Columns are the table's own names.
    /// `DbError::Unique` when a unique index refuses it; a NOT NULL failure is `DbError::Engine` with the engine's text.
    fn sync_write_row(&self, table: &str, uid: &str, exists: bool, values: &[(&str, Cell)]) -> DbResult<()>;
    /// `deleteRow`: the database's own rules decide what happens to rows that point at it.
    fn sync_delete_row(&self, table: &str, uid: &str) -> DbResult<()>;
    fn sync_conflict_add(&self, summary: &str) -> DbResult<()>;
    /// `listConflicts`: the open ones, newest first, at most 200.
    fn sync_conflicts(&self) -> DbResult<Vec<ConflictRow>>;
    fn sync_conflicts_dismiss(&self) -> DbResult<()>;
    /// The deferred changes in the order they came, which are removed from the table.
    fn sync_pending_take(&self) -> DbResult<Vec<PendingRow>>;
    fn sync_pending_add(&self, device: &str, change: &str) -> DbResult<()>;
    /// The state `stopSync` clears besides the meta keys and the secrets: `sync_rows` and `sync_pending`.
    fn sync_forget_rows(&self) -> DbResult<()>;
}

fn to_value(cell: &Cell) -> Value {
    match cell {
        Cell::Null => Value::Null,
        Cell::Int(i) => Value::Integer(*i),
        Cell::Real(r) => Value::Real(*r),
        Cell::Text(t) => Value::Text(t.clone()),
        Cell::Blob(b) => Value::Blob(b.clone()),
    }
}

impl SyncQueries for SqliteStore {
    fn sync_meta_get(&self, key: &str) -> DbResult<Option<String>> {
        Ok(self.conn.prepare_cached("SELECT value FROM sync_meta WHERE key = ?")?.query_row([key], |r| r.get(0)).optional()?)
    }

    fn sync_meta_set(&self, key: &str, value: Option<&str>) -> DbResult<()> {
        match value {
            None => self.conn.prepare_cached("DELETE FROM sync_meta WHERE key = ?")?.execute([key])?,
            Some(value) => self
                .conn
                .prepare_cached("INSERT INTO sync_meta (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value")?
                .execute([key, value])?,
        };
        Ok(())
    }

    fn sync_is_enabled(&self) -> DbResult<bool> {
        let enabled: i64 = self.conn.prepare_cached("SELECT enabled FROM sync_flags")?.query_row([], |r| r.get(0))?;
        Ok(enabled == 1)
    }

    fn sync_set_applying(&self, on: bool) -> DbResult<()> {
        self.conn.execute("UPDATE sync_flags SET applying = ?", [i64::from(on)])?;
        Ok(())
    }

    fn sync_switch_on(&self) -> DbResult<()> {
        self.conn.execute("DELETE FROM sync_outbox", [])?;
        self.conn.execute("UPDATE sync_flags SET enabled = 1, applying = 0", [])?;
        Ok(())
    }

    fn sync_switch_off(&self) -> DbResult<()> {
        self.conn.execute("UPDATE sync_flags SET enabled = 0, applying = 0", [])?;
        self.conn.execute("DELETE FROM sync_outbox", [])?;
        Ok(())
    }

    fn sync_uid_of(&self, table: &str, id: i64) -> DbResult<Option<String>> {
        let sql = format!("SELECT uid FROM {table} WHERE id = ?");
        Ok(self.conn.prepare_cached(&sql)?.query_row([id], |r| r.get::<_, Option<String>>(0)).optional()?.flatten())
    }

    fn sync_id_of(&self, table: &str, uid: &str) -> DbResult<Option<i64>> {
        let sql = format!("SELECT id FROM {table} WHERE uid = ?");
        Ok(self.conn.prepare_cached(&sql)?.query_row([uid], |r| r.get(0)).optional()?)
    }

    fn sync_read_row(&self, spec: &TableSpec, uid: &str) -> DbResult<Option<Vec<Cell>>> {
        let when = spec.when.map_or(String::new(), |f| format!(" AND {}", f("NEW").replace("NEW.", "")));
        let sql = format!("SELECT * FROM {} WHERE uid = ?{when}", spec.table);
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let found = stmt
            .query_row([uid], |r| spec.cols.iter().map(|c| Ok(crate::dump::cell(r.get_ref(*c)?))).collect::<rusqlite::Result<Vec<Cell>>>())
            .optional()?;
        Ok(found)
    }

    fn sync_row_exists(&self, table: &str, uid: &str) -> DbResult<bool> {
        let sql = format!("SELECT 1 FROM {table} WHERE uid = ?");
        Ok(self.conn.prepare_cached(&sql)?.query_row([uid], |_| Ok(())).optional()?.is_some())
    }

    fn sync_uids(&self, table: &str) -> DbResult<Vec<String>> {
        let sql = format!("SELECT uid FROM {table} WHERE uid IS NOT NULL");
        let mut stmt = self.conn.prepare_cached(&sql)?;
        let uids = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(uids)
    }

    fn sync_state_get(&self, table: &str, uid: &str) -> DbResult<Option<StoredState>> {
        Ok(self
            .conn
            .prepare_cached("SELECT data, ts, deleted FROM sync_rows WHERE tbl = ? AND uid = ?")?
            .query_row([table, uid], |r| Ok(StoredState { data: r.get(0)?, ts: r.get(1)?, deleted: r.get(2)? }))
            .optional()?)
    }

    fn sync_state_put(&self, table: &str, uid: &str, state: &StoredState) -> DbResult<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO sync_rows (tbl, uid, data, ts, deleted) VALUES (?, ?, ?, ?, ?)
     ON CONFLICT(tbl, uid) DO UPDATE SET data = excluded.data, ts = excluded.ts, deleted = excluded.deleted",
            )?
            .execute(params![table, uid, state.data, state.ts, state.deleted])?;
        Ok(())
    }

    fn sync_outbox_pending(&self) -> DbResult<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare_cached("SELECT DISTINCT tbl, uid FROM sync_outbox")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    fn sync_outbox_clear(&self) -> DbResult<()> {
        self.conn.execute("DELETE FROM sync_outbox", [])?;
        Ok(())
    }

    fn sync_write_row(&self, table: &str, uid: &str, exists: bool, values: &[(&str, Cell)]) -> DbResult<()> {
        let mut bound: Vec<Value> = values.iter().map(|(_, v)| to_value(v)).collect();
        bound.push(Value::Text(uid.to_owned()));
        if exists {
            if values.is_empty() {
                return Ok(());
            }
            let sets = values.iter().map(|(c, _)| format!("{c} = ?")).collect::<Vec<_>>().join(", ");
            self.conn.prepare_cached(&format!("UPDATE {table} SET {sets} WHERE uid = ?"))?.execute(rusqlite::params_from_iter(bound))?;
        } else {
            let cols: String = values.iter().map(|(c, _)| format!(", {c}")).collect();
            let marks = ", ?".repeat(values.len());
            // The uid is the first column, but it is bound last.
            bound.rotate_right(1);
            self.conn
                .prepare_cached(&format!("INSERT INTO {table} (uid{cols}) VALUES (?{marks})"))?
                .execute(rusqlite::params_from_iter(bound))?;
        }
        Ok(())
    }

    fn sync_delete_row(&self, table: &str, uid: &str) -> DbResult<()> {
        self.conn.prepare_cached(&format!("DELETE FROM {table} WHERE uid = ?"))?.execute([uid])?;
        Ok(())
    }

    fn sync_conflict_add(&self, summary: &str) -> DbResult<()> {
        self.conn
            .prepare_cached("INSERT INTO sync_conflicts (at, summary) VALUES (strftime('%Y-%m-%dT%H:%M:%fZ','now'), ?)")?
            .execute([summary])?;
        Ok(())
    }

    fn sync_conflicts(&self) -> DbResult<Vec<ConflictRow>> {
        let mut stmt =
            self.conn.prepare_cached("SELECT id, at, summary FROM sync_conflicts WHERE dismissed = 0 ORDER BY id DESC LIMIT 200")?;
        let rows =
            stmt.query_map([], |r| Ok(ConflictRow { id: r.get(0)?, at: r.get(1)?, summary: r.get(2)? }))?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    fn sync_conflicts_dismiss(&self) -> DbResult<()> {
        self.conn.execute("UPDATE sync_conflicts SET dismissed = 1 WHERE dismissed = 0", [])?;
        Ok(())
    }

    fn sync_pending_take(&self) -> DbResult<Vec<PendingRow>> {
        let rows = {
            let mut stmt = self.conn.prepare_cached("SELECT id, device, change FROM sync_pending ORDER BY id")?;
            let rows: Vec<PendingRow> =
                stmt.query_map([], |r| Ok(PendingRow { device: r.get(1)?, change: r.get(2)? }))?.collect::<Result<_, _>>()?;
            rows
        };
        self.conn.execute("DELETE FROM sync_pending", [])?;
        Ok(rows)
    }

    fn sync_pending_add(&self, device: &str, change: &str) -> DbResult<()> {
        self.conn.prepare_cached("INSERT INTO sync_pending (device, change) VALUES (?, ?)")?.execute([device, change])?;
        Ok(())
    }

    fn sync_forget_rows(&self) -> DbResult<()> {
        self.conn.execute("DELETE FROM sync_rows", [])?;
        self.conn.execute("DELETE FROM sync_pending", [])?;
        Ok(())
    }
}
