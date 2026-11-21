//! `export.csv` without the dialog: the input of the operation and the CSV itself (`transactionsCsv` in src/core/finance.ts,
//! the contract of `export.csv`). The service operation (kb-service `ops/export.rs`) asks for the file name and writes it.
use crate::error::AppResult;
use crate::finance::month_range;
use crate::input::{optional, parse_input, Date, Id, IdOrNone, LenVec, Month, Plain};
use crate::jsstr::js_trim;
use kb_db::rows::{CategoryFilter, Direction, TxFilterRow};
use kb_db::Store;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize, Serialize, Clone, Copy)]
#[serde(rename_all = "lowercase")]
enum Dir {
    In,
    Out,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct FilterIn {
    #[serde(default, deserialize_with = "optional")]
    account_id: Option<Id>,
    #[serde(default, deserialize_with = "optional")]
    category_id: Option<IdOrNone>,
    #[serde(default, deserialize_with = "optional")]
    month: Option<Month>,
    #[serde(default, deserialize_with = "optional")]
    from: Option<Date>,
    #[serde(default, deserialize_with = "optional")]
    to: Option<Date>,
    #[serde(default, deserialize_with = "optional")]
    search: Option<Plain<100>>,
    #[serde(default, deserialize_with = "optional")]
    direction: Option<Dir>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CsvIn {
    filter: FilterIn,
    labels: LenVec<Plain<60>, 10, 10>,
    default_name: Plain<120>,
}

/// What `export.csv` asks for, checked.
pub struct CsvRequest {
    pub filter: TxFilterRow,
    /// The ten column headings, in the person's language.
    pub labels: Vec<String>,
    pub default_name: String,
}

/// Checks the input of `export.csv` the way its contract does (`op.invalid_input` otherwise).
pub fn parse_csv_request(raw: Value) -> AppResult<CsvRequest> {
    let i: CsvIn = parse_input(raw)?;
    let f = i.filter;
    let search = f.search.map(|s| js_trim(&s.0).to_owned()).filter(|s| !s.is_empty());
    Ok(CsvRequest {
        filter: TxFilterRow {
            account_id: f.account_id.map(|a| a.0),
            category: f.category_id.map(|c| match c {
                IdOrNone::None => CategoryFilter::None,
                IdOrNone::Id(id) => CategoryFilter::Id(id.0),
            }),
            month: f.month.as_ref().map(|m| month_range(&m.0)),
            from: f.from.map(|d| d.0),
            to: f.to.map(|d| d.0),
            direction: f.direction.map(|d| match d {
                Dir::In => Direction::In,
                Dir::Out => Direction::Out,
            }),
            search,
        },
        labels: i.labels.0.into_iter().map(|l| l.0).collect(),
        default_name: i.default_name.0,
    })
}

/// A cell: quoted when it holds a quote, a line break or the separator. Text from a bank file or typed by hand must never run
/// as a formula in a spreadsheet: a leading `=`, `+`, `-`, `@`, tab or carriage return gets a single quote in front.
fn cell(value: Option<&str>, text: bool, sep: char) -> String {
    let mut x = value.unwrap_or_default().to_owned();
    if text && x.starts_with(['=', '+', '-', '@', '\t', '\r']) {
        x.insert(0, '\'');
    }
    if x.contains(['"', '\n', '\r']) || x.contains(sep) {
        format!("\"{}\"", x.replace('"', "\"\""))
    } else {
        x
    }
}

fn money(cents: i64, decimal: &str) -> String {
    let abs = cents.unsigned_abs();
    format!("{}{}{decimal}{:02}", if cents < 0 { "-" } else { "" }, abs / 100, abs % 100)
}

/// Transactions as CSV for an accountant or a spreadsheet: one line per transaction, or per part of a split one, after a
/// byte order mark (so spreadsheet programs read the accents right). Dates as YYYY-MM-DD; amounts with `decimal` (and `;`
/// between fields when that is a comma, as spreadsheets expect). Returns the text and the number of lines.
pub fn transactions_csv<S: Store>(store: &S, filter: &TxFilterRow, decimal: &str, labels: &[String]) -> AppResult<(String, usize)> {
    let rows = store.export_rows(filter)?;
    let sep = if decimal == "," { ';' } else { ',' };
    let mut lines = vec![labels.iter().map(|l| cell(Some(l), false, sep)).collect::<Vec<_>>().join(&sep.to_string())];
    for r in &rows {
        let text = |v: Option<&str>| cell(v, true, sep);
        let note =
            [r.notes.as_deref(), r.part_note.as_deref()].into_iter().flatten().filter(|n| !n.is_empty()).collect::<Vec<_>>().join(" · ");
        lines.push(
            [
                text(Some(&r.booking_date)),
                text(Some(&r.account)),
                text(r.counterparty_name.as_deref()),
                text(r.counterparty_iban.as_deref()),
                text(Some(&r.description)),
                text(r.communication.as_deref()),
                text(r.category.as_deref()),
                cell(Some(&money(r.amount_cents, decimal)), false, sep),
                text(Some(&r.currency)),
                text(Some(&note)),
            ]
            .join(&sep.to_string()),
        );
    }
    Ok((format!("\u{FEFF}{}\r\n", lines.join("\r\n")), rows.len()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_has_two_digits_and_the_sign_in_front() {
        assert_eq!(money(-1205, ","), "-12,05");
        assert_eq!(money(5, "."), "0.05");
        assert_eq!(money(0, "."), "0.00");
    }

    #[test]
    fn formulas_get_a_quote_and_separators_force_quotes() {
        assert_eq!(cell(Some("=SUM(A1)"), true, ','), "'=SUM(A1)");
        assert_eq!(cell(Some("=SUM(A1)"), false, ','), "=SUM(A1)");
        assert_eq!(cell(Some("a;b"), true, ';'), "\"a;b\"");
        assert_eq!(cell(Some("say \"hi\"\n"), true, ','), "\"say \"\"hi\"\"\n\"");
        assert_eq!(cell(None, true, ','), "");
    }
}
