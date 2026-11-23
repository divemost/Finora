//! The filter of the page: what `transactions.list` and `searches.save` take (`TxFilter` of Transactions.tsx plus the date range
//! and the direction that the operation has had all along).
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CategoryFilter {
    #[default]
    All,
    /// Uncategorised.
    None,
    Id(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    In,
    Out,
}

impl Direction {
    fn key(self) -> &'static str {
        match self {
            Direction::In => "in",
            Direction::Out => "out",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Filter {
    pub search: String,
    pub account: Option<i64>,
    pub category: CategoryFilter,
    /// `YYYY-MM`.
    pub month: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub direction: Option<Direction>,
}

/// The operation takes at most 100 characters of search text.
pub const SEARCH_MAX: usize = 100;

impl Filter {
    /// `activeFilter` of the page: the keys that are set, as `searches.save` stores them.
    pub fn active(&self) -> Map<String, Value> {
        let mut m = Map::new();
        if let Some(id) = self.account {
            m.insert("accountId".into(), json!(id));
        }
        match self.category {
            CategoryFilter::All => {}
            CategoryFilter::None => {
                m.insert("categoryId".into(), json!("none"));
            }
            CategoryFilter::Id(id) => {
                m.insert("categoryId".into(), json!(id));
            }
        }
        for (key, value) in [("month", &self.month), ("from", &self.from), ("to", &self.to)] {
            if let Some(v) = value.as_ref().filter(|v| !v.is_empty()) {
                m.insert(key.into(), json!(v));
            }
        }
        let search: String = self.search.chars().take(SEARCH_MAX).collect();
        if !search.is_empty() {
            m.insert("search".into(), json!(search));
        }
        if let Some(d) = self.direction {
            m.insert("direction".into(), json!(d.key()));
        }
        m
    }

    pub fn is_empty(&self) -> bool {
        self.active().is_empty()
    }

    /// The input of `transactions.list` for one page.
    pub fn list_input(&self, limit: usize, offset: usize) -> Value {
        let mut m = self.active();
        m.insert("limit".into(), json!(limit));
        m.insert("offset".into(), json!(offset));
        Value::Object(m)
    }

    /// A saved search (`SavedSearch.filter`) back into a filter.
    pub fn from_saved(saved: &Value) -> Self {
        let text = |k: &str| saved.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
        Self {
            search: text("search").unwrap_or_default(),
            account: saved.get("accountId").and_then(Value::as_i64),
            category: match saved.get("categoryId") {
                Some(Value::String(s)) if s == "none" => CategoryFilter::None,
                Some(v) => v.as_i64().map_or(CategoryFilter::All, CategoryFilter::Id),
                None => CategoryFilter::All,
            },
            month: text("month"),
            from: text("from"),
            to: text("to"),
            direction: match saved.get("direction").and_then(Value::as_str) {
                Some("in") => Some(Direction::In),
                Some("out") => Some(Direction::Out),
                _ => None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_values_are_not_part_of_the_filter() {
        let f = Filter { month: Some(String::new()), ..Filter::default() };
        assert!(f.is_empty());
        assert_eq!(f.list_input(200, 400), json!({ "limit": 200, "offset": 400 }));
    }

    #[test]
    fn saved_search_round_trip() {
        let f = Filter {
            search: "coffee".into(),
            account: Some(2),
            category: CategoryFilter::None,
            month: Some("2026-10".into()),
            from: Some("2026-10-02".into()),
            to: Some("2026-10-20".into()),
            direction: Some(Direction::Out),
        };
        let saved = Value::Object(f.active());
        assert_eq!(saved["categoryId"], "none");
        assert_eq!(Filter::from_saved(&saved), f);
    }

    #[test]
    fn search_is_cut_at_the_length_the_operation_takes() {
        let f = Filter { search: "x".repeat(150), ..Filter::default() };
        assert_eq!(f.active()["search"].as_str().map(str::len), Some(SEARCH_MAX));
    }
}
