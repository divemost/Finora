//! Typed queries of the assistant's secrets (`assistant.*`; the API keys of the AI providers live only here, in the encrypted
//! database). The SQL is copied verbatim from `getSecret` / `setSecret` of src/core/secrets.ts; the trait and its
//! `impl for SqliteStore` stay in this file.
use crate::error::DbResult;
use crate::sqlite::SqliteStore;
use rusqlite::OptionalExtension;

pub trait AssistantQueries {
    /// `getSecret`: the value of a secret, if there is one.
    fn secret_get(&self, key: &str) -> DbResult<Option<String>>;
    /// `setSecret` with a value: inserts or replaces.
    fn secret_set(&self, key: &str, value: &str) -> DbResult<()>;
    /// `setSecret` with `null`: forgets the secret.
    fn secret_delete(&self, key: &str) -> DbResult<()>;
}

impl AssistantQueries for SqliteStore {
    fn secret_get(&self, key: &str) -> DbResult<Option<String>> {
        Ok(self.conn.query_row("SELECT value FROM secrets WHERE key = ?", [key], |r| r.get(0)).optional()?)
    }

    fn secret_set(&self, key: &str, value: &str) -> DbResult<()> {
        self.conn.execute(
            "INSERT INTO secrets (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )?;
        Ok(())
    }

    fn secret_delete(&self, key: &str) -> DbResult<()> {
        self.conn.execute("DELETE FROM secrets WHERE key = ?", [key])?;
        Ok(())
    }
}
