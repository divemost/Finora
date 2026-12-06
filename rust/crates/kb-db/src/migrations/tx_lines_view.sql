      -- What summaries count: a transaction, or its parts when it is split.
      CREATE VIEW tx_lines AS
        SELECT t.id AS tx_id, t.account_id, t.booking_date, t.currency, t.category_id, t.amount_cents
        FROM transactions t WHERE NOT EXISTS (SELECT 1 FROM transaction_splits s WHERE s.tx_id = t.id)
        UNION ALL
        SELECT t.id, t.account_id, t.booking_date, t.currency, s.category_id, s.amount_cents
        FROM transaction_splits s JOIN transactions t ON t.id = s.tx_id;
    