//! The rows of a month: what `budgets.list` answers, what is left of each budget, the total line and the over-budget names, and
//! the texts of a row. No Slint here except the item the table shows.
use crate::format::Formats;
use crate::BudgetItem;
use kb_i18n::Catalog;
use kb_ui::amount::{format_amount, AmountFormat};
use serde_json::Value;

/// One category of the month.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Line {
    pub category_id: i64,
    pub name: String,
    pub budget: Option<i64>,
    pub spent: i64,
}

impl Line {
    /// What is left of the budget (negative: over it); `None` without a budget.
    pub fn left(&self) -> Option<i64> {
        self.budget.map(|b| b - self.spent)
    }

    pub fn over(&self) -> bool {
        self.left().is_some_and(|l| l < 0)
    }
}

/// The rows of `budgets.list` (the spent amount is a float of cents in the answer).
pub(crate) fn parse(v: &Value) -> Vec<Line> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            Some(Line {
                category_id: r["categoryId"].as_i64()?,
                name: r["name"].as_str()?.to_owned(),
                budget: r["budgetCents"].as_i64(),
                spent: r["spentCents"].as_f64()?.round() as i64,
            })
        })
        .collect()
}

/// The budget of all categories that have one (`None` when none has), and everything spent.
pub(crate) fn totals(lines: &[Line]) -> (Option<i64>, i64) {
    let budgeted: Vec<i64> = lines.iter().filter_map(|l| l.budget).collect();
    ((!budgeted.is_empty()).then(|| budgeted.iter().sum()), lines.iter().map(|l| l.spent).sum())
}

/// The sentence about the categories over their budget; empty when there are none.
pub(crate) fn over_text(lines: &[Line], cat: &Catalog) -> String {
    let names: Vec<&str> = lines.iter().filter(|l| l.over()).map(|l| l.name.as_str()).collect();
    if names.is_empty() {
        return String::new();
    }
    cat.tn("native.budgets.overAlert", Some(names.len() as i64), &[("names", &names.join(", "))])
}

/// The row of the table for a line.
pub(crate) fn item(line: &Line, fmt: &Formats, main: &str, amounts: &AmountFormat, cat: &Catalog) -> BudgetItem {
    let money = |c: i64| fmt.money(c, main);
    let left = match line.left() {
        None => String::new(),
        Some(l) if l < 0 => cat.tv("budgets.over", &[("amount", &money(-l))]),
        Some(l) => cat.tv("budgets.left", &[("amount", &money(l))]),
    };
    let meter = match line.budget {
        Some(b) => cat.tv("native.budgets.meterLabel", &[("name", &line.name), ("spent", &money(line.spent)), ("budget", &money(b))]),
        None => format!("{}: {}", line.name, money(line.spent)),
    };
    BudgetItem {
        name: line.name.as_str().into(),
        budget: line.budget.map(|b| format_amount(b, amounts)).unwrap_or_default().into(),
        spent: money(line.spent).into(),
        left: left.into(),
        over: line.over(),
        value: line.spent as f32 / 100.0,
        limit: line.budget.unwrap_or(0) as f32 / 100.0,
        input_label: cat.tv("budgets.budgetFor", &[("name", &line.name)]).into(),
        meter_label: meter.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn line(budget: Option<i64>, spent: i64) -> Line {
        Line { category_id: 1, name: "Food".into(), budget, spent }
    }

    #[test]
    fn what_is_left_and_what_is_over() {
        assert_eq!(line(Some(10_000), 4_000).left(), Some(6_000));
        assert!(line(Some(10_000), 12_000).over());
        assert!(!line(Some(10_000), 10_000).over(), "spending exactly the budget is not over it");
        assert_eq!(line(None, 500).left(), None);
        assert!(!line(None, 500).over());
    }

    #[test]
    fn rows_come_from_the_answer_and_total_up() {
        let answer = json!([
            { "categoryId": 1, "name": "A", "budgetCents": 1000, "spentCents": 250.0 },
            { "categoryId": 2, "name": "B", "budgetCents": null, "spentCents": 99.6 },
        ]);
        let lines = parse(&answer);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[1].spent, 100, "float cents are rounded");
        assert_eq!(totals(&lines), (Some(1000), 350));
        assert_eq!(totals(&lines[1..]), (None, 100), "no budget at all: no total");
    }
}
