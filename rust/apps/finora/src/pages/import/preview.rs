//! The open import as the page reads it: the JSON of `ImportPreview` (src/shared/types.ts), the filters of its rows, and the cells,
//! spoken labels and texts of the review.
use crate::format::Formats;
use crate::TableRowData;
use kb_i18n::Catalog;
use serde_json::Value;
use slint::{ModelRc, SharedString, VecModel};
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    All,
    Ready,
    Duplicate,
    PossibleDuplicate,
    Problem,
    Skipped,
}

impl Filter {
    pub fn status(self) -> Option<&'static str> {
        Some(match self {
            Filter::All => return None,
            Filter::Ready => "ready",
            Filter::Duplicate => "duplicate",
            Filter::PossibleDuplicate => "possible_duplicate",
            Filter::Problem => "problem",
            Filter::Skipped => "skipped",
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub index: i64,
    pub booking_date: Option<String>,
    pub amount_cents: Option<i64>,
    pub description: String,
    pub counterparty_name: Option<String>,
    pub counterparty_iban: Option<String>,
    pub communication: Option<String>,
    pub category_id: Option<i64>,
    pub issues: Vec<String>,
    pub status: String,
    pub note: Option<String>,
    /// (date, text) of the transaction a (possible) duplicate matches.
    pub matches: Option<(String, String)>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Stats {
    pub total: usize,
    pub ready: usize,
    pub duplicates: usize,
    pub possible_duplicates: usize,
    pub problems: usize,
    pub skipped: usize,
    pub in_cents: i64,
    pub out_cents: i64,
    pub from: Option<String>,
    pub to: Option<String>,
    pub file_from: Option<String>,
    pub file_to: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct Preview {
    pub session_id: String,
    pub file_name: String,
    pub account_name: String,
    pub currency: String,
    pub layout: bool,
    pub mapping_source: String,
    pub kind: String,
    pub headers: Vec<String>,
    pub sample: Vec<String>,
    pub mapping: Option<Value>,
    pub rows: Vec<Row>,
    pub stats: Stats,
    pub notes: Vec<String>,
    pub xml_notes: Vec<Value>,
    /// The remarks of reading a PDF statement (`PdfNote` codes).
    pub pdf_notes: Vec<Value>,
    /// False for a PDF statement in which no table of transactions was found: there is nothing to map or import.
    pub table_found: bool,
    /// Rows of a PDF statement whose running balance does not follow from the one before.
    pub running_mismatches: usize,
    /// (sum of the rows, difference to the closing balance) of an XML or PDF statement.
    pub reconciliation: Option<(f64, Option<f64>)>,
}

fn text(v: &Value, k: &str) -> Option<String> {
    v[k].as_str().map(str::to_owned)
}

impl Row {
    fn from_json(v: &Value) -> Option<Self> {
        Some(Self {
            index: v["index"].as_i64()?,
            booking_date: text(v, "bookingDate"),
            amount_cents: v["amountCents"].as_i64(),
            description: text(v, "description").unwrap_or_default(),
            counterparty_name: text(v, "counterpartyName"),
            counterparty_iban: text(v, "counterpartyIban"),
            communication: text(v, "communication"),
            category_id: v["categoryId"].as_i64(),
            issues: v["issues"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(str::to_owned)).collect(),
            status: text(v, "status")?,
            note: text(v, "note"),
            matches: v["match"].as_object().map(|m| {
                let who = m.get("counterpartyName").and_then(Value::as_str).filter(|n| !n.is_empty());
                let what = who.or_else(|| m.get("description").and_then(Value::as_str)).unwrap_or_default();
                (m.get("bookingDate").and_then(Value::as_str).unwrap_or_default().to_owned(), what.to_owned())
            }),
        })
    }
}

impl Preview {
    /// An `ImportPreview` of the contract; `None` when it lacks what the page needs.
    pub fn from_json(v: &Value) -> Option<Self> {
        let s = &v["stats"];
        let count = |k: &str| s[k].as_u64().unwrap_or(0) as usize;
        let cents = |k: &str| s[k].as_f64().unwrap_or(0.0).round() as i64;
        Some(Self {
            session_id: text(v, "sessionId")?,
            file_name: text(v, "fileName")?,
            account_name: text(v, "accountName").unwrap_or_default(),
            currency: text(v, "currency").unwrap_or_else(|| "EUR".into()),
            layout: v["layout"].is_string(),
            mapping_source: text(v, "mappingSource").unwrap_or_default(),
            kind: text(v, "fileKind").unwrap_or_default(),
            headers: v["headers"].as_array().into_iter().flatten().map(|h| h.as_str().unwrap_or_default().to_owned()).collect(),
            sample: v["sample"][0].as_array().into_iter().flatten().map(|c| c.as_str().unwrap_or_default().to_owned()).collect(),
            mapping: v["mapping"].is_object().then(|| v["mapping"].clone()),
            rows: v["rows"].as_array()?.iter().map(Row::from_json).collect::<Option<Vec<_>>>()?,
            stats: Stats {
                total: count("total"),
                ready: count("ready"),
                duplicates: count("duplicates"),
                possible_duplicates: count("possibleDuplicates"),
                problems: count("problems"),
                skipped: count("skipped"),
                in_cents: cents("inCents"),
                out_cents: cents("outCents"),
                from: text(s, "from"),
                to: text(s, "to"),
                file_from: text(s, "fileFrom"),
                file_to: text(s, "fileTo"),
            },
            notes: v["notes"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)).collect(),
            xml_notes: v["xml"]["notes"].as_array().cloned().unwrap_or_default(),
            pdf_notes: v["pdf"]["notes"].as_array().cloned().unwrap_or_default(),
            table_found: v["pdf"]["tableFound"] != false,
            running_mismatches: v["pdf"]["reconciliation"]["runningMismatches"].as_u64().unwrap_or(0) as usize,
            reconciliation: ["xml", "pdf"]
                .iter()
                .map(|k| &v[*k]["reconciliation"])
                .find(|r| r.is_object())
                .map(|r| (r["sumCents"].as_f64().unwrap_or(0.0), r["differenceCents"].as_f64())),
        })
    }

    /// Every row of the file is already in Kasboek: there is nothing to import.
    pub fn all_known(&self) -> bool {
        let s = &self.stats;
        self.mapping.is_some()
            && s.total > 0
            && s.ready == 0
            && s.duplicates + s.possible_duplicates + s.skipped == s.total
            && s.duplicates > 0
    }

    /// The filter a fresh preview starts with: the problems, else the maybe-duplicates, else everything.
    pub fn first_filter(&self) -> Filter {
        if self.stats.problems > 0 {
            Filter::Problem
        } else if self.stats.possible_duplicates > 0 {
            Filter::PossibleDuplicate
        } else {
            Filter::All
        }
    }

    /// The filters shown, with their counts (the maybe-duplicates only when there are some).
    pub fn filters(&self) -> Vec<(Filter, usize)> {
        let s = &self.stats;
        let mut list = vec![(Filter::All, s.total), (Filter::Ready, s.ready), (Filter::Duplicate, s.duplicates)];
        if s.possible_duplicates > 0 {
            list.push((Filter::PossibleDuplicate, s.possible_duplicates));
        }
        list.push((Filter::Problem, s.problems));
        list.push((Filter::Skipped, s.skipped));
        list
    }

    /// The indexes (into `rows`) of the rows a filter shows.
    pub fn visible(&self, filter: Filter) -> Vec<usize> {
        let want = filter.status();
        self.rows.iter().enumerate().filter(|(_, r)| want.is_none_or(|w| r.status == w)).map(|(i, _)| i).collect()
    }
}

/// What the cells need besides the row: the person's formats, the texts, the names of the categories and whether account
/// numbers are hidden.
pub(crate) struct Style {
    pub fmt: Formats,
    pub cat: Rc<Catalog>,
    pub hide_numbers: bool,
    pub currency: String,
    pub categories: Vec<(i64, String)>,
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

    pub fn issues(&self, row: &Row) -> String {
        row.issues.iter().map(|i| self.cat.t(&format!("import.issue.{i}"))).collect::<Vec<_>>().join(", ")
    }

    fn status(&self, row: &Row) -> String {
        let name = self.cat.t(&format!("import.status.{}", row.status));
        let issues = self.issues(row);
        let mark = if row.status == "problem" { "⚠ " } else { "" };
        if issues.is_empty() {
            format!("{mark}{name}")
        } else {
            format!("{mark}{name} · {issues}")
        }
    }

    fn what(&self, row: &Row) -> String {
        let title = row.counterparty_name.as_deref().filter(|n| !n.is_empty());
        let mut out = self.shown(title.unwrap_or(&row.description));
        if title.is_some() && !row.description.is_empty() {
            out.push_str("  ");
            out.push_str(&self.shown(&row.description));
        }
        match (&row.note, &row.communication) {
            (Some(n), _) if !n.is_empty() => out.push_str(&format!("  ✦ {}", self.shown(n))),
            (_, Some(c)) if !c.is_empty() => out.push_str(&format!("  {}", self.shown(c))),
            _ => {}
        }
        out
    }

    fn category(&self, row: &Row) -> String {
        row.category_id
            .and_then(|id| self.categories.iter().find(|c| c.0 == id).map(|c| c.1.clone()))
            .unwrap_or_else(|| self.cat.t("transactions.uncategorized"))
    }

    /// The cells (date, what, category, amount, status) and the spoken label of a row.
    pub fn row(&self, row: &Row) -> TableRowData {
        let date = row.booking_date.as_deref().map_or_else(|| self.cat.t("import.badDate"), |d| self.fmt.date(d));
        let amount = row.amount_cents.map_or_else(|| self.cat.t("import.badAmount"), |c| self.fmt.money(c, &self.currency));
        let spoken = amount.replacen('−', &format!("{} ", self.cat.t("native.tx.minus")), 1);
        let (what, category, status) = (self.what(row), self.category(row), self.status(row));
        let label = format!("{date}, {what}, {category}, {spoken}, {status}");
        let cells: Vec<SharedString> = vec![date.into(), what.into(), category.into(), amount.into(), status.into()];
        TableRowData { cells: ModelRc::new(VecModel::from(cells)), label: label.into() }
    }

    /// What the focused row adds: all its issues, the matching transaction, the account number.
    pub fn detail(&self, row: &Row) -> String {
        let mut parts = Vec::new();
        let issues = self.issues(row);
        if !issues.is_empty() {
            parts.push(format!("{}: {issues}", self.cat.t(&format!("import.status.{}", row.status))));
        }
        if let Some((date, text)) = &row.matches {
            parts.push(self.cat.tv("import.matches", &[("date", &self.fmt.date(date)), ("text", &self.shown(text))]));
        }
        if let Some(iban) = row.counterparty_iban.as_deref().filter(|i| !i.is_empty()) {
            parts.push(format!("IBAN: {}", kb_rules::iban::shown_account(iban, !self.hide_numbers)));
        }
        parts.join(" · ")
    }

    /// `Period: … · In … · Out …`.
    pub fn summary(&self, p: &Preview) -> String {
        let s = &p.stats;
        let period = match (&s.from, &s.to) {
            (Some(a), Some(b)) => format!("{} – {}", self.fmt.date(a), self.fmt.date(b)),
            _ => "—".into(),
        };
        format!(
            "{}: {period} · {} {} · {} {}",
            self.cat.t("import.period"),
            self.cat.t("transactions.in"),
            self.fmt.money(s.in_cents, &p.currency),
            self.cat.t("transactions.out"),
            self.fmt.money(s.out_cents, &p.currency)
        )
    }

    /// The reconciliation of an XML or PDF statement: (text, is a warning). When the rows go the other way round than the balances
    /// imply, a PDF statement says it may be a credit card statement (`reconciliationBanner` of src/shared/pdf-import.ts).
    pub fn banner(&self, p: &Preview) -> Option<(String, bool)> {
        let (sum, diff) = p.reconciliation?;
        let diff = diff?;
        let shown = diff.round() as i64;
        Some(if diff == 0.0 {
            (self.cat.t("import.pdf.balanceOk"), false)
        } else {
            let mut text = self.cat.tv("import.pdf.balanceMismatch", &[("amount", &self.fmt.money(shown, &p.currency))]);
            let implied = diff + sum;
            if p.kind == "pdf" && sum != 0.0 && implied != 0.0 && sum.signum() != implied.signum() {
                text = format!("{text} {}", self.cat.t("import.pdf.flipHint"));
            }
            (text, true)
        })
    }

    /// The notes of the file: the reader's own, the words of the PDF and XML codes.
    pub fn notes(&self, p: &Preview) -> Vec<String> {
        let mut notes = p.notes.clone();
        if !p.table_found {
            notes.push(self.cat.t("import.pdf.noTable"));
            notes.push(self.cat.t("import.pdf.askBank"));
        }
        if p.running_mismatches > 0 {
            notes.push(self.cat.tn("import.pdf.runningMismatch", Some(p.running_mismatches as i64), &[]));
        }
        for n in &p.pdf_notes {
            let count = n["count"].as_i64();
            match n["code"].as_str() {
                Some("other_account") => {
                    notes.push(self.cat.tv("import.pdf.note.other_account", &[("iban", n["iban"].as_str().unwrap_or_default())]))
                }
                Some("dates_without_year") => notes.push(self.cat.t("import.pdf.note.dates_without_year")),
                Some("pages_without_text") => notes.push(self.cat.tn("import.pdf.note.pages_without_text", count, &[])),
                Some("no_table") => notes.push(self.cat.tv(
                    "import.pdf.note.no_table",
                    &[("pages", &n["pages"].as_i64().unwrap_or(0).to_string()), ("lines", &n["lines"].as_i64().unwrap_or(0).to_string())],
                )),
                _ => {}
            }
        }
        for n in &p.xml_notes {
            let count = n["count"].as_i64();
            match n["code"].as_str() {
                Some("other_account") => {
                    notes.push(self.cat.tv("import.xml.note.other_account", &[("iban", n["iban"].as_str().unwrap_or_default())]))
                }
                Some(code @ ("accounts_left_out" | "not_booked")) => {
                    notes.push(self.cat.tn(&format!("import.xml.note.{code}"), count, &[]))
                }
                _ => {}
            }
        }
        notes
    }

    /// The label of a column in the column lists: `A · Date  (01/11/2026)`.
    pub fn column(&self, p: &Preview, i: usize) -> String {
        let letter = (b'A' + (i % 26) as u8) as char;
        let tail = if i >= 26 { (i / 26).to_string() } else { String::new() };
        let name = p
            .headers
            .get(i)
            .filter(|h| !h.is_empty())
            .cloned()
            .unwrap_or_else(|| self.cat.tv("import.column", &[("n", &(i + 1).to_string())]));
        let sample =
            p.sample.get(i).filter(|s| !s.is_empty()).map(|s| format!("  ({})", self.shown(&s.chars().take(24).collect::<String>())));
        format!("{letter}{tail} · {name}{}", sample.unwrap_or_default())
    }
}
