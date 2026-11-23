//! One transaction as the list shows it: the JSON of `transactions.list` and the cells and spoken label of a table row.
use crate::format::Formats;
use crate::TableRowData;
use kb_i18n::Catalog;
use serde_json::Value;
use slint::{ModelRc, SharedString, VecModel};
use std::rc::Rc;

/// `Transaction` of src/shared/types.ts (the fields the page uses).
#[derive(Debug, Clone, PartialEq)]
pub struct Tx {
    pub id: i64,
    pub account_id: i64,
    pub booking_date: String,
    pub amount_cents: i64,
    pub currency: String,
    pub description: String,
    pub counterparty_name: Option<String>,
    pub counterparty_iban: Option<String>,
    pub communication: Option<String>,
    pub category_id: Option<i64>,
    pub category_name: Option<String>,
    pub notes: Option<String>,
    pub transfer_account: Option<String>,
    pub split_count: i64,
}

/// `TransactionPage`: a page of rows and the totals of the whole filter.
#[derive(Debug, Clone, Default)]
pub struct PageData {
    pub items: Vec<Tx>,
    pub total: usize,
    pub in_cents: i64,
    pub out_cents: i64,
}

impl Tx {
    /// A `Transaction` of the contract; `None` when it lacks what a row needs.
    pub fn from_json(v: &Value) -> Option<Self> {
        let text = |k: &str| v[k].as_str().map(str::to_owned);
        Some(Self {
            id: v["id"].as_i64()?,
            account_id: v["accountId"].as_i64()?,
            booking_date: text("bookingDate")?,
            amount_cents: v["amountCents"].as_i64()?,
            currency: text("currency")?,
            description: text("description").unwrap_or_default(),
            counterparty_name: text("counterpartyName"),
            counterparty_iban: text("counterpartyIban"),
            communication: text("communication"),
            category_id: v["categoryId"].as_i64(),
            category_name: text("categoryName"),
            notes: text("notes"),
            transfer_account: text("transferAccount"),
            split_count: v["splitCount"].as_i64().unwrap_or(0),
        })
    }

    /// The title of a row: the readable counterparty, else the description.
    pub fn title(&self) -> &str {
        self.counterparty_name.as_deref().filter(|n| !n.is_empty()).unwrap_or(&self.description)
    }
}

/// What the cells need besides the transaction: the person's formats, the texts, and whether account numbers are hidden.
pub struct Style {
    pub fmt: Formats,
    pub cat: Rc<Catalog>,
    pub hide_numbers: bool,
}

impl PageData {
    /// A `TransactionPage` of the contract.
    pub fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            items: v["items"].as_array()?.iter().map(Tx::from_json).collect::<Option<Vec<_>>>()?,
            total: v["total"].as_u64()? as usize,
            in_cents: v["inCents"].as_i64().unwrap_or(0),
            out_cents: v["outCents"].as_i64().unwrap_or(0),
        })
    }
}

impl Style {
    /// `shownText`: account and card numbers in a text as `BE…1234` while numbers are hidden.
    pub fn shown(&self, text: &str) -> String {
        if self.hide_numbers {
            kb_rules::mask::mask_numbers(text)
        } else {
            text.to_owned()
        }
    }

    /// `+€1.234,50` for money in, the plain amount for money out.
    pub fn amount(&self, tx: &Tx) -> String {
        format!("{}{}", if tx.amount_cents > 0 { "+" } else { "" }, self.fmt.money(tx.amount_cents, &tx.currency))
    }

    /// The category cell: the part count of a split, the name, or "Uncategorised".
    pub fn category(&self, tx: &Tx) -> String {
        if tx.split_count > 0 {
            self.cat.tn("splits.badge", Some(tx.split_count), &[])
        } else {
            tx.category_name.clone().unwrap_or_else(|| self.cat.t("transactions.uncategorized"))
        }
    }

    /// The description cell: `⇄ Savings`, the split badge, the title and, behind the readable name, the bank's text.
    pub fn what(&self, tx: &Tx) -> String {
        let mut text = String::new();
        if let Some(account) = &tx.transfer_account {
            text.push_str(&format!("⇄ {account}  "));
        }
        text.push_str(&self.shown(tx.title()));
        if tx.counterparty_name.as_deref().is_some_and(|n| !n.is_empty()) {
            text.push_str("  ");
            text.push_str(&self.shown(&tx.description));
        }
        text
    }

    pub fn row(&self, tx: &Tx) -> TableRowData {
        let (date, what, category, amount) = (self.fmt.date(&tx.booking_date), self.what(tx), self.category(tx), self.amount(tx));
        let spoken = amount.replacen('−', &format!("{} ", self.cat.t("native.tx.minus")), 1);
        let label = format!("{date}, {what}, {category}, {spoken}");
        let cells: Vec<SharedString> = vec![date.into(), what.into(), category.into(), amount.into()];
        TableRowData { cells: ModelRc::new(VecModel::from(cells)), label: label.into() }
    }

    /// A row that is on its way (its page has been asked for).
    pub fn placeholder(&self) -> TableRowData {
        let cells: Vec<SharedString> = vec![SharedString::new(), "…".into(), SharedString::new(), SharedString::new()];
        TableRowData { cells: ModelRc::new(VecModel::from(cells)), label: self.cat.t("native.tx.loading").into() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_service::{block_on, AppService, FixtureConfig, FixtureService};
    use slint::Model;

    /// The rows of the page fixture, read through the `FixtureService` like the page reads them.
    #[test]
    fn fixture_rows_read_like_the_list() {
        let config = FixtureConfig { state: "unlocked".into(), ..FixtureConfig::default() };
        let service = FixtureService::from_json(include_str!("../../../fixtures/pages/transactions.json"), config).expect("fixture");
        let page = block_on(service.invoke("transactions.list", serde_json::json!({ "limit": 200, "offset": 0 }))).expect("list");
        let data = PageData::from_json(&page).expect("page");
        assert_eq!((data.total, data.items.len(), data.in_cents, data.out_cents), (5, 5, 285_000, -140_149));
        let style = Style { fmt: Formats::default(), cat: Rc::new(Catalog::new("en")), hide_numbers: true };
        let labels: Vec<String> = data.items.iter().map(|t| style.row(t).label.to_string()).collect();
        assert_eq!(labels[0], "14/11/2026, Delhaize  CARD PAYMENT DELHAIZE 4411, Groceries, minus €42,50");
        assert!(labels[1].ends_with("split in 2, +€2.850,00"), "{}", labels[1]);
        assert!(labels[2].contains("⇄ Savings"), "{}", labels[2]);
        assert!(labels[3].contains("Uncategorised"), "{}", labels[3]);
        let cells: Vec<String> = style.row(&data.items[0]).cells.iter().map(|c| c.to_string()).collect();
        assert_eq!(cells, ["14/11/2026", "Delhaize  CARD PAYMENT DELHAIZE 4411", "Groceries", "−€42,50"]);
    }
}
