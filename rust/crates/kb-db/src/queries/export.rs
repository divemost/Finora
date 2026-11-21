//! Typed queries of the CSV export and the ECB download (`export.csv`, `fx.updateEcb`), batch B3: the SQL is copied from
//! `transactionsCsv` (src/core/finance.ts) and `storeEcbRates` (src/core/fx.ts); the trait and its `impl for SqliteStore`
//! stay in this file.
use crate::error::DbResult;
use crate::rows::TxFilterRow;
use crate::sqlite::SqliteStore;
use crate::sqlite_queries::tx_where;
use rusqlite::{params, params_from_iter};

/// One line of the CSV: a transaction, or one part of a split one.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportRow {
    pub booking_date: String,
    pub account: String,
    pub counterparty_name: Option<String>,
    pub counterparty_iban: Option<String>,
    pub description: String,
    pub communication: Option<String>,
    pub notes: Option<String>,
    pub currency: String,
    pub amount_cents: i64,
    /// The category of the part, else of the transaction.
    pub category: Option<String>,
    pub part_note: Option<String>,
}

pub trait ExportQueries {
    /// Every transaction of the filter (its limit and offset do not apply), per part of a split, oldest first.
    fn export_rows(&self, filter: &TxFilterRow) -> DbResult<Vec<ExportRow>>;
    /// How many rates of the ECB are stored.
    fn ecb_rate_count(&self) -> DbResult<i64>;
    /// Stores one ECB rate, replacing the one of the same currency and day.
    fn ecb_rate_store(&self, currency: &str, date: &str, per_eur: f64) -> DbResult<()>;
}

impl ExportQueries for SqliteStore {
    fn export_rows(&self, filter: &TxFilterRow) -> DbResult<Vec<ExportRow>> {
        let (w, args) = tx_where(filter);
        let mut stmt = self.conn.prepare(&format!(
            "SELECT t.id, t.booking_date, a.name AS account, t.counterparty_name, t.counterparty_iban, t.description, t.communication, t.notes, t.currency,
              coalesce(s.amount_cents, t.amount_cents) AS amount, coalesce(sc.name, c.name) AS category, s.note AS part_note
       FROM transactions t JOIN accounts a ON a.id = t.account_id LEFT JOIN categories c ON c.id = t.category_id
       LEFT JOIN transaction_splits s ON s.tx_id = t.id LEFT JOIN categories sc ON sc.id = s.category_id
       {w} ORDER BY t.booking_date, t.id, s.id"
        ))?;
        let rows = stmt
            .query_map(params_from_iter(args), |r| {
                Ok(ExportRow {
                    booking_date: r.get("booking_date")?,
                    account: r.get("account")?,
                    counterparty_name: r.get("counterparty_name")?,
                    counterparty_iban: r.get("counterparty_iban")?,
                    description: r.get("description")?,
                    communication: r.get("communication")?,
                    notes: r.get("notes")?,
                    currency: r.get("currency")?,
                    amount_cents: r.get("amount")?,
                    category: r.get("category")?,
                    part_note: r.get("part_note")?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(rows)
    }

    fn ecb_rate_count(&self) -> DbResult<i64> {
        Ok(self.conn.query_row("SELECT count(*) AS n FROM fx_rates WHERE source = 'ecb'", [], |r| r.get(0))?)
    }

    fn ecb_rate_store(&self, currency: &str, date: &str, per_eur: f64) -> DbResult<()> {
        self.conn.execute(
            "INSERT INTO fx_rates (currency, date, per_eur, source) VALUES (?, ?, ?, 'ecb') ON CONFLICT(currency, date, source) DO UPDATE SET per_eur = excluded.per_eur",
            params![currency, date, per_eur],
        )?;
        Ok(())
    }
}
