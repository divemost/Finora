//! Typed queries of the assistant's secrets (`assistant.*`; the API keys of the AI providers live only here, in the encrypted
//! database), and the reads the assistant's jobs make of the transactions (`import.assist`, batch B8). The SQL is copied
//! verbatim from `getSecret` / `setSecret` of src/core/secrets.ts and from src/main/assistant/csv.ts; the trait and its
//! `impl for SqliteStore` stay in this file.
use crate::error::DbResult;
use crate::sqlite::SqliteStore;
use rusqlite::OptionalExtension;

/// A transaction of an account without a category (`existingUncategorised` of src/main/assistant/csv.ts).
#[derive(Debug, Clone)]
pub struct UncategorisedRow {
    pub id: i64,
    pub booking_date: String,
    pub amount_cents: i64,
    pub counterparty_name: Option<String>,
    pub description: String,
    pub bank_counterparty: Option<String>,
    pub bank_description: Option<String>,
    pub counterparty_iban: Option<String>,
    pub communication: Option<String>,
}

pub trait AssistantQueries {
    /// The newest 5000 transactions of the account that have no category, by booking date, newest first.
    fn assist_uncategorised(&self, account_id: i64) -> DbResult<Vec<UncategorisedRow>>;
    /// `getSecret`: the value of a secret, if there is one.
    fn secret_get(&self, key: &str) -> DbResult<Option<String>>;
    /// `setSecret` with a value: inserts or replaces.
    fn secret_set(&self, key: &str, value: &str) -> DbResult<()>;
    /// `setSecret` with `null`: forgets the secret.
    fn secret_delete(&self, key: &str) -> DbResult<()>;
}

impl AssistantQueries for SqliteStore {
    fn assist_uncategorised(&self, account_id: i64) -> DbResult<Vec<UncategorisedRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, booking_date, amount_cents, counterparty_name, description, bank_counterparty, bank_description, counterparty_iban, communication FROM transactions
         WHERE account_id = ? AND category_id IS NULL ORDER BY booking_date DESC LIMIT 5000",
        )?;
        let rows = stmt
            .query_map([account_id], |r| {
                Ok(UncategorisedRow {
                    id: r.get(0)?,
                    booking_date: r.get(1)?,
                    amount_cents: r.get(2)?,
                    counterparty_name: r.get(3)?,
                    description: r.get(4)?,
                    bank_counterparty: r.get(5)?,
                    bank_description: r.get(6)?,
                    counterparty_iban: r.get(7)?,
                    communication: r.get(8)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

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
