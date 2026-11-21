//! Typed queries of the assistant's memory (`memory.*`), batch B1: the SQL is copied verbatim from src/core/memory.ts; the trait and its
//! `impl for SqliteStore` stay in this file.
use crate::error::DbResult;
use crate::sqlite::SqliteStore;
use rusqlite::params;

/// A row of `memories`.
#[derive(Debug, Clone)]
pub struct MemoryRow {
    pub id: i64,
    pub text: String,
    pub source: String,
    pub created_at: String,
    pub updated_at: String,
}

pub trait MemoryQueries {
    /// Every remembered item, by id.
    fn memory_rows(&self) -> DbResult<Vec<MemoryRow>>;
    /// The text of every remembered item.
    fn memory_texts(&self) -> DbResult<Vec<String>>;
    fn memory_insert(&self, text: &str, source: &str) -> DbResult<()>;
    /// Changes the text of an item and its update time; returns how many rows that touched.
    fn memory_update(&self, id: i64, text: &str) -> DbResult<usize>;
    fn memory_delete(&self, id: i64) -> DbResult<()>;
    fn memory_delete_all(&self) -> DbResult<()>;
}

impl MemoryQueries for SqliteStore {
    fn memory_rows(&self) -> DbResult<Vec<MemoryRow>> {
        let mut stmt = self.conn.prepare_cached("SELECT * FROM memories ORDER BY id")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(MemoryRow {
                    id: r.get("id")?,
                    text: r.get("text")?,
                    source: r.get("source")?,
                    created_at: r.get("created_at")?,
                    updated_at: r.get("updated_at")?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    fn memory_texts(&self) -> DbResult<Vec<String>> {
        let mut stmt = self.conn.prepare_cached("SELECT text FROM memories")?;
        let rows = stmt.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?;
        Ok(rows)
    }

    fn memory_insert(&self, text: &str, source: &str) -> DbResult<()> {
        self.conn.prepare_cached("INSERT INTO memories (text, source) VALUES (?, ?)")?.execute(params![text, source])?;
        Ok(())
    }

    fn memory_update(&self, id: i64, text: &str) -> DbResult<usize> {
        Ok(self
            .conn
            .prepare_cached("UPDATE memories SET text = ?, updated_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE id = ?")?
            .execute(params![text, id])?)
    }

    fn memory_delete(&self, id: i64) -> DbResult<()> {
        self.conn.prepare_cached("DELETE FROM memories WHERE id = ?")?.execute([id])?;
        Ok(())
    }

    fn memory_delete_all(&self) -> DbResult<()> {
        self.conn.prepare_cached("DELETE FROM memories")?.execute([])?;
        Ok(())
    }
}
