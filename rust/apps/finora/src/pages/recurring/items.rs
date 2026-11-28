//! The items of `recurring.list` and the lines of the page made from them. No Slint here except the line the page shows.
use crate::format::Formats;
use crate::{RecurringLine, RecurringSection};
use kb_i18n::Catalog;
use serde_json::Value;
use slint::{ModelRc, VecModel};

/// One fixed cost or fixed income (a `RecurringItem` of the contract).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Item {
    pub key: String,
    pub name: String,
    pub incoming: bool,
    pub frequency: String,
    pub typical: i64,
    pub monthly: i64,
    pub last: i64,
    pub last_date: String,
    pub next_date: String,
    pub status: String,
    pub price_change: Option<i64>,
    pub category_id: Option<i64>,
    pub category: Option<String>,
    pub account: String,
    pub transaction_ids: Vec<i64>,
}

impl Item {
    pub fn parse(v: &Value) -> Option<Self> {
        Some(Self {
            key: v["key"].as_str()?.into(),
            name: v["name"].as_str()?.into(),
            incoming: v["direction"] == "in",
            frequency: v["frequency"].as_str()?.into(),
            typical: v["typicalCents"].as_i64()?,
            monthly: v["monthlyCents"].as_i64().unwrap_or(0),
            last: v["lastCents"].as_i64().unwrap_or(0),
            last_date: v["lastDate"].as_str().unwrap_or_default().into(),
            next_date: v["nextDate"].as_str().unwrap_or_default().into(),
            status: v["status"].as_str().unwrap_or("later").into(),
            price_change: v["priceChangeCents"].as_i64(),
            category_id: v["categoryId"].as_i64(),
            category: v["categoryName"].as_str().map(str::to_owned),
            account: v["accountName"].as_str().unwrap_or_default().into(),
            transaction_ids: v["transactionIds"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect(),
        })
    }
}

/// What `recurring.list` and `recurring.hide` answer.
#[derive(Debug, Default, Clone)]
pub(crate) struct Summary {
    pub items: Vec<Item>,
    pub hidden: Vec<Item>,
    pub monthly_out: i64,
    pub monthly_in: i64,
    pub due: i64,
}

impl Summary {
    pub fn parse(v: &Value) -> Self {
        let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(Item::parse).collect();
        Self {
            items: list("items"),
            hidden: list("hidden"),
            monthly_out: v["monthlyOutCents"].as_i64().unwrap_or(0),
            monthly_in: v["monthlyInCents"].as_i64().unwrap_or(0),
            due: v["dueThisMonthCents"].as_i64().unwrap_or(0),
        }
    }
}

/// What the lines are made with.
pub(crate) struct Style<'a> {
    pub cat: &'a Catalog,
    pub fmt: &'a Formats,
    pub main: &'a str,
    pub hide_numbers: bool,
}

impl Style<'_> {
    pub fn money(&self, cents: i64) -> String {
        self.fmt.money(cents, self.main)
    }

    /// Account numbers and card numbers in a name are hidden while the setting is on.
    pub fn name(&self, name: &str) -> String {
        if self.hide_numbers {
            kb_rules::mask::mask_numbers(name)
        } else {
            name.to_owned()
        }
    }

    fn frequency(&self, item: &Item) -> String {
        self.cat.t(&format!("recurring.frequency.{}", item.frequency))
    }

    fn line(&self, item: &Item) -> RecurringLine {
        let name = self.name(&item.name);
        let category = item.category.clone().unwrap_or_else(|| self.cat.t("transactions.uncategorized"));
        // The renderer's rule: warning when `price_change * sign > 0` (a cost that grew; also income that rose, which looks odd).
        let sign = if item.incoming { 1 } else { -1 };
        let change = item.price_change.map(|c| {
            (self.cat.tv("recurring.changed", &[("from", &self.money(item.last - c)), ("to", &self.money(item.last))]), c * sign > 0)
        });
        RecurringLine {
            kind: "item".into(),
            key: item.key.clone().into(),
            actions: self.cat.tv("recurring.actions", &[("name", &name)]).into(),
            meta: format!("{} · {category} · {}", self.frequency(item), item.account).into(),
            change_warn: change.as_ref().is_some_and(|c| c.1),
            change: change.map(|c| c.0).unwrap_or_default().into(),
            last: self.cat.tv("recurring.last", &[("date", &self.fmt.date(&item.last_date))]).into(),
            next: self.cat.tv("recurring.next", &[("date", &self.fmt.date(&item.next_date))]).into(),
            status: self.cat.t(&format!("recurring.status.{}", item.status)).into(),
            tone: tone(&item.status).into(),
            amount: self.money(item.typical).into(),
            direction: if item.incoming { "in" } else { "out" }.into(),
            name: name.into(),
            ..RecurringLine::default()
        }
    }

    /// The line with Undo where an item was just hidden.
    fn undone(&self, item: &Item) -> RecurringLine {
        let key = if item.incoming { "recurring.noLongerIncome" } else { "recurring.noLongerCost" };
        RecurringLine {
            kind: "undo".into(),
            key: item.key.clone().into(),
            text: self.cat.tv(key, &[("name", &self.name(&item.name))]).into(),
            ..RecurringLine::default()
        }
    }

    /// An item that is not counted: its name, the rhythm and account, the usual amount and the button to count it again.
    fn counted_out(&self, item: &Item) -> RecurringLine {
        RecurringLine {
            kind: "hidden".into(),
            key: item.key.clone().into(),
            name: self.name(&item.name).into(),
            meta: format!("{} · {}", self.frequency(item), item.account).into(),
            amount: self.money(item.typical).into(),
            text: self.cat.t("recurring.countAgain").into(),
            ..RecurringLine::default()
        }
    }

    /// The costs and then the income, each largest first; `just_hidden` are shown as the undo line where they were.
    pub fn sections(&self, items: &[Item], just_hidden: &[Item]) -> Vec<RecurringSection> {
        [false, true]
            .into_iter()
            .filter_map(|incoming| {
                let mut list: Vec<&Item> = items.iter().chain(just_hidden).filter(|i| i.incoming == incoming).collect();
                list.sort_by_key(|i| std::cmp::Reverse(i.monthly.abs()));
                let lines: Vec<RecurringLine> = list
                    .into_iter()
                    .map(|i| if just_hidden.iter().any(|h| h.key == i.key) { self.undone(i) } else { self.line(i) })
                    .collect();
                (!lines.is_empty()).then(|| RecurringSection {
                    title: self.cat.t(if incoming { "recurring.income" } else { "recurring.costs" }).into(),
                    lines: ModelRc::new(VecModel::from(lines)),
                })
            })
            .collect()
    }

    pub fn hidden_lines(&self, hidden: &[Item]) -> Vec<RecurringLine> {
        hidden.iter().map(|i| self.counted_out(i)).collect()
    }
}

fn tone(status: &str) -> &'static str {
    match status {
        "paid" => "accent",
        "due" => "warning",
        "late" => "negative",
        _ => "neutral",
    }
}
