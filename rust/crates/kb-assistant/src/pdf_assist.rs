//! "Read with the assistant" for a PDF statement the local reader could not read, or whose totals don't add up
//! (src/main/assistant/pdf.ts and the checking half of src/core/pdf-plan.ts). Only the statement's text is sent, masked and in parts,
//! never the PDF itself (`kb_pdf::plan`: from the first line with a date and an amount, per page). The assistant says which lines
//! form each transaction and copies its date, amount and counterparty; this code checks every string against the text of those
//! lines and reads the amounts itself, so the assistant never types an amount. A row whose strings are not in its own lines, whose
//! lines were not sent in its own part or are used by another row, is refused and shown as a problem the person can fix or skip.
use crate::providers::json_call::Schema;
use kb_core::assist_plan::{int_of, parse_json_answer};
use kb_core::jsstr::{collapse_spaces, js_trim};
use kb_core::{AppError, AppResult};
use kb_import::amount::parse_amount_with;
use kb_import::csv::mapping::{detect_date_order, detect_decimal, Columns, Mapping};
use kb_import::csv::normalize::parse_date;
use kb_pdf::statement::{complete_year, is_month_name, StatementBalances, StatementPeriod};
use kb_pdf::{MaskedLine, PdfLine, PdfPart};
use kb_rules::iban::{find_ibans, mask_iban};
use regex::Regex;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::LazyLock;

pub static PDF_SCHEMA: LazyLock<Schema> =
    LazyLock::new(|| Schema::parse(include_str!("data/pdf.schema.json"), include_str!("data/pdf.claude.json"), is_strict));

/// Sent as the system prompt, followed by the language for the notes. It holds no data of the person.
pub const INSTRUCTIONS: &str = include_str!("data/pdf_instructions.txt");

/// The system prompt of a read: the instructions and the language the notes are written in.
pub fn system(language: &str) -> String {
    format!("{INSTRUCTIONS}\n\nWrite the notes in {}.", kb_core::insight_plan::language_name(language))
}

/// One transaction as the model returned it.
#[derive(Debug, Clone, PartialEq)]
pub struct PdfRow {
    pub lines: Vec<i64>,
    pub date: String,
    pub value_date: Option<String>,
    pub amount: String,
    pub direction: Option<String>,
    pub balance: Option<String>,
    pub counterparty: Option<String>,
}

/// What the model must return.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PdfPlan {
    pub rows: Vec<PdfRow>,
    pub opening_balance: Option<String>,
    pub closing_balance: Option<String>,
    pub notes: Vec<String>,
}

fn text_or_null(v: Option<&Value>) -> Option<Option<String>> {
    match v? {
        Value::Null => Some(None),
        Value::String(s) => Some(Some(s.clone())),
        _ => None,
    }
}

fn read_row(v: &Value) -> Option<PdfRow> {
    let o = v.as_object()?;
    let lines: Vec<i64> = o.get("lines")?.as_array()?.iter().map(int_of).collect::<Option<_>>()?;
    let direction = match o.get("direction")? {
        Value::Null => None,
        Value::String(s) if s == "in" || s == "out" => Some(s.clone()),
        _ => return None,
    };
    Some(PdfRow {
        lines,
        date: o.get("date")?.as_str()?.to_owned(),
        value_date: text_or_null(o.get("valueDate"))?,
        amount: o.get("amount")?.as_str()?.to_owned(),
        direction,
        balance: text_or_null(o.get("balance"))?,
        counterparty: text_or_null(o.get("counterparty"))?,
    })
}

/// `PdfRowsPlan.safeParse`: the whole answer must fit.
fn strict(raw: &Value) -> Option<PdfPlan> {
    let o = raw.as_object()?;
    Some(PdfPlan {
        rows: o.get("rows")?.as_array()?.iter().map(read_row).collect::<Option<_>>()?,
        opening_balance: text_or_null(o.get("openingBalance"))?,
        closing_balance: text_or_null(o.get("closingBalance"))?,
        notes: o.get("notes")?.as_array()?.iter().map(|n| n.as_str().map(str::to_owned)).collect::<Option<_>>()?,
    })
}

/// Whether the value is a plan as the schema reads it, with nothing forgiven.
pub fn is_strict(v: &Value) -> bool {
    strict(v).is_some()
}

/// Reads the model's answer, forgivingly: a code fence around it is ignored and a single bad row is dropped instead of throwing the
/// whole answer away.
pub fn parse_pdf_plan(text: &str, name: &str) -> AppResult<PdfPlan> {
    let raw = parse_json_answer(text, name)?;
    let object = raw.as_object();
    if let Some(plan) = strict(&raw) {
        return Ok(plan);
    }
    let empty = serde_json::Map::new();
    let o = object.unwrap_or(&empty);
    let rows = o
        .get("rows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|r| {
            // Line numbers written as text ("12") are accepted; a left-out field counts as null.
            let mut given = serde_json::Map::new();
            for k in ["valueDate", "direction", "balance", "counterparty"] {
                given.insert(k.into(), Value::Null);
            }
            if let Value::Object(g) = r {
                for (k, v) in g {
                    given.insert(k.clone(), v.clone());
                }
            }
            if let Some(Value::Array(items)) = given.get("lines").cloned() {
                let fixed = items
                    .into_iter()
                    .map(|n| match &n {
                        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
                            s.parse::<f64>().ok().and_then(serde_json::Number::from_f64).map_or(n, Value::Number)
                        }
                        _ => n,
                    })
                    .collect();
                given.insert("lines".into(), Value::Array(fixed));
            }
            read_row(&Value::Object(given))
        })
        .collect();
    let text1 = |k: &str| o.get(k).and_then(Value::as_str).map(str::to_owned);
    Ok(PdfPlan {
        rows,
        opening_balance: text1("openingBalance"),
        closing_balance: text1("closingBalance"),
        notes: o.get("notes").and_then(Value::as_array).into_iter().flatten().filter_map(|n| n.as_str().map(str::to_owned)).collect(),
    })
}

/// Where a part is, for the message when it can't be read.
pub fn describe_part(part: &PdfPart) -> String {
    let (first, last) = (&part.own[0], &part.own[part.own.len() - 1]);
    let pages = if last.page != first.page { format!(" to {}", last.page) } else { String::new() };
    format!("lines {} to {} (page {}{pages})", first.id, last.id, first.page)
}

/* ----- checking the answer against the text ----- */

/// The lines a part was sent as its own (not as context) and what the model answered for them.
pub struct PlanPart {
    pub own: Vec<MaskedLine>,
    pub plan: PdfPlan,
}

/// A row the answer could not be matched to the text for.
#[derive(Debug, Clone, PartialEq)]
pub struct RejectedRow {
    /// Index among the data rows of the grid.
    pub row: usize,
    pub lines: Vec<i64>,
    pub reason: String,
}

pub struct RowsOutcome {
    pub grid: Vec<Vec<String>>,
    pub mapping: Mapping,
    pub rejected: Vec<RejectedRow>,
    /// Balances from the assistant's answer, each only when it is literally in the text.
    pub balances: StatementBalances,
    pub accepted: usize,
}

pub const GRID_HEADER: [&str; 7] = ["Date", "Value date", "Description", "Counterparty", "IBAN", "Amount", "Balance"];

fn norm(s: &str) -> String {
    js_trim(&collapse_spaces(s)).to_owned()
}

fn dashes(s: &str) -> String {
    s.chars().map(|c| if matches!(c, '−' | '–' | '—') { '-' } else { c }).collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Number,
    Date,
    Text,
}

/// Whether `needle` is in `hay` as a whole value: a date or amount is not part of a longer number.
fn appears(hay: &str, needle: &str, kind: Kind) -> bool {
    let n = norm(needle);
    if n.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(found) = hay[from..].find(&n) {
        let i = from + found;
        if kind == Kind::Text {
            return true;
        }
        let before = hay[..i].chars().next_back();
        let mut after = hay[i + n.len()..].chars();
        let (a1, a2) = (after.next(), after.next());
        let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
        let fine = if kind == Kind::Number {
            !before.is_some_and(|c| c.is_ascii_digit() || c == '.' || c == ',') && !digit(a1)
        } else {
            !digit(before) && !(digit(a1) || (matches!(a1, Some('.' | '/' | '-')) && digit(a2)))
        };
        if fine {
            return true;
        }
        from = i + hay[i..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn tokens(s: &str) -> Vec<String> {
    norm(s).split(' ').filter(|t| !t.is_empty()).map(str::to_owned).collect()
}

/// The positions of `want` among `have`, each as a whole token and in reading order; none when one is missing.
fn find_tokens(have: &[String], want: &[String]) -> Option<Vec<usize>> {
    let mut at: Vec<usize> = Vec::new();
    for w in want {
        let start = at.last().map_or(0, |l| l + 1);
        let i = have.iter().skip(start).position(|h| h == w)? + start;
        at.push(i);
    }
    Some(at)
}

/// The tokens of a date that a block layout prints in separate cells or lines ("3" above "mars"): a month name with a day, and
/// perhaps a year, each a whole token. None for anything else.
fn split_date(date: &str) -> Option<Vec<String>> {
    static SHORT_NUMBER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[0-9]{1,4}$").expect("number regex"));
    let want = tokens(date);
    let months = want.iter().filter(|t| is_month_name(t)).count();
    (want.len() >= 2 && want.len() <= 3 && months == 1 && want.iter().all(|t| is_month_name(t) || SHORT_NUMBER.is_match(t))).then_some(want)
}

fn spans_cells(text: &str, date: &str) -> bool {
    split_date(date).is_some_and(|want| find_tokens(&tokens(text), &want).is_some())
}

const CURRENCIES: [&str; 13] = ["EUR", "USD", "GBP", "CHF", "SEK", "NOK", "DKK", "PLN", "CZK", "HUF", "CAD", "AUD", "JPY"];

/// The length in chars of a currency (a code or a symbol) at the start of `s`, or none.
fn currency_at(s: &[char]) -> Option<usize> {
    if s.first().is_some_and(|c| matches!(c, '€' | '$' | '£' | '¥')) {
        return Some(1);
    }
    let head: String = s.iter().take(3).collect::<String>().to_ascii_uppercase();
    (head.chars().count() == 3 && CURRENCIES.contains(&head.as_str())).then_some(3)
}

fn is_space(c: char) -> bool {
    kb_core::jsstr::is_js_space(c)
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// What stands right before an amount (`BEFORE_AMOUNT`): a sign, an opening bracket or DR / CR, and perhaps a currency between it
/// and the number. `len` is how many chars that is.
#[derive(Default)]
struct Left {
    sign: Option<char>,
    paren: bool,
    side: Option<&'static str>,
    len: usize,
}

fn left_of(text: &[char]) -> Left {
    let n = text.len();
    // The currency (and one space after it) that may end the text.
    let mut tails: Vec<usize> = vec![0];
    for t in 1..=4.min(n) {
        let start = n - t;
        let tail = &text[start..];
        let (body, spaced) = match tail.last() {
            Some(c) if is_space(*c) => (&tail[..tail.len() - 1], true),
            _ => (tail, false),
        };
        let _ = spaced;
        if currency_at(body) == Some(body.len()) && !body.is_empty() {
            tails.push(t);
        }
    }
    let mut best: Option<Left> = None;
    for t in tails {
        let end = n - t;
        let mut try_prefix = |left: Left| {
            if best.as_ref().is_none_or(|b| left.len > b.len) {
                best = Some(left);
            }
        };
        if end >= 1 {
            let c = text[end - 1];
            let prev_is_word = end >= 2 && is_word(text[end - 2]);
            if (c == '-' || c == '+') && !prev_is_word {
                try_prefix(Left { sign: Some(c), len: 1 + t, ..Left::default() });
            }
            if c == '(' {
                try_prefix(Left { paren: true, len: 1 + t, ..Left::default() });
            }
        }
        if end >= 3 && is_space(text[end - 1]) {
            let word: String = text[end - 3..end - 1].iter().collect::<String>().to_ascii_uppercase();
            let prev_is_letter = end >= 4 && text[end - 4].is_ascii_alphabetic();
            if (word == "CR" || word == "DR") && !prev_is_letter {
                try_prefix(Left { side: Some(if word == "CR" { "CR" } else { "DR" }), len: 3 + t, ..Left::default() });
            }
        }
        if best.is_none() && t > 0 {
            best = Some(Left { len: t, ..Left::default() });
        }
    }
    best.unwrap_or_default()
}

/// What stands right behind an amount (`AFTER_AMOUNT`): perhaps a currency, then a sign attached to it, a closing bracket or DR / CR.
#[derive(Default)]
struct Right {
    sign: Option<char>,
    side: Option<&'static str>,
    len: usize,
}

fn right_of(text: &[char]) -> Right {
    let mut at = 0;
    // `(?:\s?CURRENCY)?`
    let skip_space = usize::from(text.first().is_some_and(|c| is_space(*c)));
    if let Some(c) = currency_at(&text[skip_space..]) {
        at = skip_space + c;
    }
    if let Some(c) = text.get(at).copied().filter(|c| matches!(c, '-' | '+' | ')')) {
        if !text.get(at + 1).is_some_and(char::is_ascii_digit) {
            return Right { sign: Some(c), side: None, len: at + 1 };
        }
    }
    let skip = at + usize::from(text.get(at).is_some_and(|c| is_space(*c)));
    if skip + 2 <= text.len() {
        let word: String = text[skip..skip + 2].iter().collect::<String>().to_ascii_uppercase();
        if (word == "CR" || word == "DR") && !text.get(skip + 2).is_some_and(|c| is_word(*c)) {
            return Right { sign: None, side: Some(if word == "CR" { "CR" } else { "DR" }), len: skip + 2 };
        }
    }
    Right { len: at, ..Right::default() }
}

#[derive(Clone, Copy, PartialEq)]
enum Polarity {
    Neg,
    Pos,
    None,
}

/// The number in the assistant's amount string and the sign it carries (minus, brackets or DR count as negative; plus or CR as
/// positive); `None` polarity `unclear` is `Err`.
fn model_amount(model: &str) -> Option<(String, Option<Polarity>)> {
    static CORE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[0-9](?:[0-9.,' ]*[0-9])?").expect("amount regex"));
    static NEG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)[-(]|\)|(?-u:\b)DR(?-u:\b)").expect("neg regex"));
    static POS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\+|(?-u:\b)CR(?-u:\b)").expect("pos regex"));
    let m = dashes(&norm(model));
    let core = CORE.find(&m)?.as_str().to_owned();
    let rest = m.replacen(&core, " ", 1);
    let (neg, pos) = (NEG.is_match(&rest), POS.is_match(&rest));
    let polarity = match (neg, pos) {
        (true, true) => None,
        (true, false) => Some(Polarity::Neg),
        (false, true) => Some(Polarity::Pos),
        _ => Some(Polarity::None),
    };
    Some((core, polarity))
}

struct Read {
    amount: String,
    polarity: Polarity,
    span: String,
}

/// The amount as the statement's own text writes it. The number is found in `hay` as a whole value, then the real text around it
/// is read for a sign: minus, plus, brackets, DR or CR, with a currency between them and the number. That sign decides, never the
/// assistant's copy of it: an amount the text signs and the assistant did not is read with the text's sign, one the assistant signed
/// and the text did not is refused.
fn read_amount(hay: &str, model: &str) -> Result<Read, String> {
    let missing = || format!("The amount “{}” is not in the text of this row’s lines.", norm(model));
    let Some((core, Some(polarity))) = model_amount(model) else { return Err(missing()) };
    let core: Vec<char> = core.chars().collect();
    let text: Vec<char> = dashes(hay).chars().collect();
    let original: Vec<char> = hay.chars().collect();
    let (mut conflict, mut seen) = (false, false);
    let mut i = 0;
    while i + core.len() <= text.len() {
        if text[i..i + core.len()] != core[..] {
            i += 1;
            continue;
        }
        let end = i + core.len();
        let next = text.get(end).copied();
        let bad_before = i > 0 && (text[i - 1].is_ascii_digit() || text[i - 1] == '.' || text[i - 1] == ',');
        let bad_after = match next {
            Some(c) if c.is_ascii_digit() => true,
            Some('.' | ',') => text.get(end + 1).is_some_and(char::is_ascii_digit),
            _ => false,
        };
        if bad_before || bad_after {
            i += 1;
            continue;
        }
        seen = true;
        let left = left_of(&text[..i]);
        let right = right_of(&text[end..]);
        let negs =
            [left.sign == Some('-'), left.paren, left.side == Some("DR"), matches!(right.sign, Some('-' | ')')), right.side == Some("DR")];
        let n_neg = negs.iter().filter(|b| **b).count();
        let n_pos = [left.sign == Some('+'), left.side == Some("CR"), right.sign == Some('+'), right.side == Some("CR")]
            .iter()
            .filter(|b| **b)
            .count();
        let brackets = left.paren || right.sign == Some(')');
        // Two minus signs would cancel out in the parser, and a minus with a plus is no sign to trust.
        if (n_neg > 0 && n_pos > 0) || n_neg > 2 || (n_neg == 2 && !(left.paren && right.sign == Some(')'))) {
            conflict = true;
            i += 1;
            continue;
        }
        let found = if n_neg > 0 {
            Polarity::Neg
        } else if n_pos > 0 {
            Polarity::Pos
        } else {
            Polarity::None
        };
        // The assistant's own sign has to be there in the text too; an unsigned copy takes the text's sign.
        if polarity != Polarity::None && polarity != found {
            i += 1;
            continue;
        }
        let number: String = core.iter().collect();
        let amount = if brackets {
            format!("({number})")
        } else if left.sign == Some('-') {
            format!("-{number}")
        } else if right.sign == Some('-') {
            format!("{number}-")
        } else if left.side == Some("DR") || right.side == Some("DR") {
            format!("{number} DR")
        } else {
            number
        };
        let span: String = original[i - left.len..end + right.len].iter().collect();
        return Ok(Read { amount, polarity: found, span: norm(&span) });
    }
    if conflict {
        Err(format!("The sign of the amount “{}” is not clear in the text of this row’s lines.", norm(model)))
    } else if seen && polarity != Polarity::None {
        Err(format!("The amount “{}” has a sign that the text of this row’s lines does not have.", norm(model)))
    } else {
        Err(missing())
    }
}

/// Numbers without letters and currency signs, for working out the decimal mark.
fn bare(s: &str) -> String {
    s.chars().filter(|c| !(c.is_ascii_alphabetic() || matches!(c, '€' | '$' | '£') || is_space(*c))).collect()
}

fn cell_text(line: &PdfLine) -> String {
    line.cells.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join(" ")
}

struct Accepted {
    order: i64,
    ids: Vec<i64>,
    date: String,
    value_date: String,
    amount: String,
    balance: String,
    counterparty: String,
    description: String,
    iban: String,
}

const NO_ORDER: i64 = 9_007_199_254_740_991;

/// Checks the assistant's rows against the statement and builds the grid of text the normal import reads. A row is accepted only
/// when its lines were sent in its own part and are used by no other row, and its date, value date, amount, balance and counterparty
/// are each in the text of those lines. Amounts are read from the PDF's text; the sign comes from the text, and only when the text
/// has none from the assistant's `direction`. Rejected rows stay in the grid, with the lines' own text and no date or amount, so
/// they show as problems the person can fix or skip.
pub fn apply_rows_plan(lines: &[PdfLine], parts: &[PlanPart], period: &StatementPeriod, own_iban: Option<&str>) -> RowsOutcome {
    let own: Option<String> = own_iban.map(|i| i.chars().filter(|c| !is_space(*c)).collect::<String>().to_uppercase());
    let mut used: HashSet<i64> = HashSet::new();
    let mut accepted: Vec<Accepted> = Vec::new();
    let mut refused: Vec<(i64, Vec<i64>, String)> = Vec::new();
    let real = |id: i64| usize::try_from(id).ok().and_then(|id| lines.iter().find(|l| l.id == id));

    for part in parts {
        let sent = |id: i64| usize::try_from(id).ok().and_then(|id| part.own.iter().find(|m| m.id == id));
        for row in &part.plan.rows {
            let ids = &row.lines;
            let known: Vec<i64> = ids.iter().copied().filter(|id| sent(*id).is_some()).collect();
            let order = known.iter().copied().min().unwrap_or(NO_ORDER);
            let mut refuse = |reason: String| refused.push((order, known.clone(), reason));
            if ids.is_empty() {
                refuse("The assistant named no lines for this row.".to_owned());
                continue;
            }
            let distinct: HashSet<&i64> = ids.iter().collect();
            if known.len() != ids.len() || distinct.len() != ids.len() {
                refuse("The row uses a line that was not in the text sent, or the same line twice.".to_owned());
                continue;
            }
            if ids.iter().any(|id| used.contains(id)) {
                refuse("A line of this row is already part of another row.".to_owned());
                continue;
            }
            let text = norm(&ids.iter().filter_map(|id| sent(*id)).map(|m| m.plain.as_str()).collect::<Vec<_>>().join(" "));
            // A date and an amount are required; the other strings may be null (or empty) when the lines don't have them.
            let check = |value: Option<&str>, kind: Kind, label: &str, required: bool| -> Option<String> {
                let v = value.unwrap_or("");
                let wanted = required || !norm(v).is_empty();
                (wanted && !appears(&text, v, kind) && !(kind == Kind::Date && spans_cells(&text, v)))
                    .then(|| format!("The {label} “{}” is not in the text of this row’s lines.", norm(v)))
            };
            let amount = read_amount(&text, &row.amount);
            let wrong = check(Some(&row.date), Kind::Date, "date", true)
                .or_else(|| check(row.value_date.as_deref(), Kind::Date, "value date", false))
                .or_else(|| amount.as_ref().err().cloned())
                .or_else(|| check(row.balance.as_deref(), Kind::Number, "balance", false))
                .or_else(|| check(row.counterparty.as_deref(), Kind::Text, "counterparty", false));
            let amount = match (wrong, amount) {
                (Some(reason), _) => {
                    refuse(reason);
                    continue;
                }
                (None, Ok(a)) => a,
                (None, Err(reason)) => {
                    refuse(reason);
                    continue;
                }
            };
            let real_text = norm(&ids.iter().filter_map(|id| real(*id)).map(cell_text).collect::<Vec<_>>().join(" "));
            // The account number comes from the real text: the assistant only saw it masked.
            let ibans: Vec<String> = find_ibans(&real_text).into_iter().filter(|i| Some(i) != own.as_ref()).collect();
            let mut counterparty = norm(row.counterparty.as_deref().unwrap_or(""));
            for iban in &ibans {
                counterparty = counterparty.split(&mask_iban(iban)).collect::<Vec<_>>().join(iban);
            }
            let mut description = real_text;
            for piece in [Some(row.date.as_str()), row.value_date.as_deref(), Some(amount.span.as_str()), row.balance.as_deref()] {
                let Some(piece) = piece.filter(|p| !p.is_empty()) else { continue };
                let split = split_date(piece);
                if description.contains(&norm(piece)) || split.is_none() {
                    description = description.replacen(&norm(piece), " ", 1);
                } else if let Some(split) = split {
                    // A date over several cells: its own tokens leave the description.
                    let mut have = tokens(&description);
                    if let Some(at) = find_tokens(&have, &split) {
                        for i in at {
                            have[i] = String::new();
                        }
                    }
                    description = have.join(" ");
                }
            }
            used.extend(ids.iter().copied());
            let value_date = norm(row.value_date.as_deref().unwrap_or(""));
            accepted.push(Accepted {
                order,
                ids: ids.clone(),
                date: complete_year(&norm(&row.date), period),
                value_date: if value_date.is_empty() { String::new() } else { complete_year(&value_date, period) },
                amount: format!(
                    "{}{}",
                    amount.amount,
                    if row.direction.as_deref() == Some("out") && amount.polarity == Polarity::None { " DR" } else { "" }
                ),
                balance: dashes(&norm(row.balance.as_deref().unwrap_or(""))),
                counterparty,
                description: norm(&description),
                iban: ibans.first().cloned().unwrap_or_default(),
            });
        }
    }

    // How this statement writes dates and numbers, from the rows that passed.
    let date_order = detect_date_order(&accepted.iter().map(|a| a.date.as_str()).collect::<Vec<_>>());
    let decimal = detect_decimal(&accepted.iter().map(|a| bare(&a.amount)).collect::<Vec<_>>());
    let mut good: Vec<&Accepted> = Vec::new();
    for a in &accepted {
        if parse_date(&a.date, date_order).is_none() {
            refused.push((
                a.order,
                a.ids.clone(),
                "The date has no readable day, month and year (the statement may not say which year it is).".to_owned(),
            ));
        } else if parse_amount_with(&a.amount, decimal).is_none() {
            refused.push((a.order, a.ids.clone(), format!("The amount “{}” could not be read as a number.", a.amount)));
        } else {
            good.push(a);
        }
    }

    struct Line {
        order: i64,
        cells: Vec<String>,
        reason: Option<String>,
        ids: Vec<i64>,
    }
    let mut out: Vec<Line> = good
        .iter()
        .map(|a| Line {
            order: a.order,
            ids: a.ids.clone(),
            reason: None,
            cells: vec![
                a.date.clone(),
                a.value_date.clone(),
                a.description.clone(),
                a.counterparty.clone(),
                a.iban.clone(),
                a.amount.clone(),
                a.balance.clone(),
            ],
        })
        .chain(refused.iter().map(|(order, ids, reason)| Line {
            order: *order,
            ids: ids.clone(),
            reason: Some(reason.clone()),
            cells: vec![
                String::new(),
                String::new(),
                norm(&ids.iter().filter_map(|id| real(*id)).map(cell_text).collect::<Vec<_>>().join(" ")),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ],
        }))
        .collect();
    out.sort_by_key(|l| l.order);

    let all_text = norm(&parts.iter().flat_map(|p| p.own.iter().map(|m| m.plain.as_str())).collect::<Vec<_>>().join(" "));
    let balance = |value: &Option<String>| -> Option<i64> {
        let v = value.as_deref().filter(|v| !v.is_empty())?;
        if appears(&all_text, v, Kind::Number) {
            parse_amount_with(&dashes(&norm(v)), decimal)
        } else {
            None
        }
    };
    let opening = parts.iter().find_map(|p| balance(&p.plan.opening_balance));
    let closing = parts.iter().rev().find_map(|p| balance(&p.plan.closing_balance));

    let mut grid: Vec<Vec<String>> = vec![GRID_HEADER.iter().map(|h| (*h).to_owned()).collect()];
    grid.extend(out.iter().map(|l| l.cells.clone()));
    RowsOutcome {
        grid,
        mapping: Mapping {
            delimiter: ',',
            header_row: 0,
            date_order,
            decimal,
            invert_sign: false,
            columns: Columns {
                booking_date: 0,
                value_date: Some(1),
                amount: Some(5),
                debit: None,
                credit: None,
                direction: None,
                currency: None,
                counterparty_name: Some(3),
                counterparty_iban: Some(4),
                description: vec![2],
                communication: None,
                bank_reference: None,
                status: None,
                balance: Some(6),
            },
        },
        rejected: out
            .iter()
            .enumerate()
            .filter_map(|(row, l)| l.reason.clone().map(|reason| RejectedRow { row, lines: l.ids.clone(), reason }))
            .collect(),
        balances: StatementBalances { opening, closing },
        accepted: good.len(),
    }
}

/// An error for a statement that cannot be read at all: the TypeScript's `assistant.pdf_no_rows`.
pub fn no_rows(name: &str) -> AppError {
    AppError::new(
        "assistant.pdf_no_rows",
        format!("{name} didn’t find transactions that could be matched to the text of this statement. Nothing was changed."),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_pdf::PdfCell;

    fn line(id: usize, page: usize, cells: &[(&str, f64)]) -> PdfLine {
        PdfLine {
            id,
            page,
            y: 0.0,
            page_height: None,
            cells: cells.iter().map(|(t, x)| PdfCell { text: (*t).to_owned(), x0: *x, x1: *x + 10.0 }).collect(),
        }
    }

    fn masked(lines: &[PdfLine]) -> Vec<MaskedLine> {
        kb_pdf::masked_lines(lines, None)
    }

    fn row(lines: &[i64], date: &str, amount: &str) -> PdfRow {
        PdfRow {
            lines: lines.to_vec(),
            date: date.into(),
            value_date: None,
            amount: amount.into(),
            direction: None,
            balance: None,
            counterparty: None,
        }
    }

    fn run(rows: Vec<PdfRow>) -> RowsOutcome {
        let lines = vec![
            line(0, 1, &[("03/11/2026", 40.0), ("Albert Heijn Brussel", 110.0), ("12.50-", 300.0), ("987.50", 460.0)]),
            line(1, 1, &[("05/11/2026", 40.0), ("Salary November", 110.0), ("2000.00", 380.0)]),
            line(2, 1, &[("continued text", 110.0)]),
        ];
        let part = PlanPart { own: masked(&lines), plan: PdfPlan { rows, ..PdfPlan::default() } };
        apply_rows_plan(&lines, &[part], &StatementPeriod::default(), None)
    }

    #[test]
    fn amounts_are_read_from_the_text_with_the_sign_the_text_has() {
        // The assistant left the minus out: the text's sign decides.
        let out = run(vec![row(&[0], "03/11/2026", "12.50"), row(&[1], "05/11/2026", "2000.00")]);
        assert_eq!(out.accepted, 2);
        assert_eq!(out.grid[1][5], "12.50-");
        assert_eq!(out.grid[2][5], "2000.00");
        assert!(out.rejected.is_empty());
        assert_eq!((out.mapping.decimal, out.grid.len()), ('.', 3));
    }

    #[test]
    fn an_invented_amount_or_date_refuses_the_row_and_keeps_its_text() {
        let out = run(vec![row(&[0], "03/11/2026", "13.50"), row(&[1], "06/11/2026", "2000.00")]);
        assert_eq!(out.accepted, 0);
        assert_eq!(out.rejected.len(), 2);
        assert_eq!(out.rejected[0].reason, "The amount “13.50” is not in the text of this row’s lines.");
        assert_eq!(out.rejected[1].reason, "The date “06/11/2026” is not in the text of this row’s lines.");
        assert_eq!(out.grid[1][0], "");
        assert!(out.grid[1][2].contains("Albert Heijn"));
    }

    #[test]
    fn a_sign_the_text_does_not_have_is_refused() {
        let out = run(vec![row(&[1], "05/11/2026", "-2000.00")]);
        assert_eq!(out.rejected[0].reason, "The amount “-2000.00” has a sign that the text of this row’s lines does not have.");
    }

    #[test]
    fn lines_must_have_been_sent_and_belong_to_one_row() {
        let out = run(vec![
            row(&[], "03/11/2026", "12.50"),
            row(&[9], "03/11/2026", "12.50"),
            row(&[0, 0], "03/11/2026", "12.50"),
            row(&[0, 2], "03/11/2026", "12.50"),
            row(&[2], "03/11/2026", "12.50"),
        ]);
        let reasons: Vec<&str> = out.rejected.iter().map(|r| r.reason.as_str()).collect();
        assert!(reasons.contains(&"The assistant named no lines for this row."));
        assert!(reasons.contains(&"The row uses a line that was not in the text sent, or the same line twice."));
        assert!(reasons.contains(&"A line of this row is already part of another row."), "{reasons:?}");
        assert_eq!(out.accepted, 1);
    }

    #[test]
    fn the_description_is_the_text_without_what_was_read() {
        let out = run(vec![PdfRow {
            counterparty: Some("Albert Heijn Brussel".into()),
            balance: Some("987.50".into()),
            ..row(&[0], "03/11/2026", "12.50")
        }]);
        assert_eq!(out.grid[1][2], "Albert Heijn Brussel");
        assert_eq!(out.grid[1][3], "Albert Heijn Brussel");
        assert_eq!(out.grid[1][6], "987.50");
    }

    #[test]
    fn a_hostile_answer_is_read_as_data() {
        let plan = parse_pdf_plan(
            r#"{"rows":[{"lines":["1"],"date":"x","amount":"1"},{"lines":"no"},5],"notes":["ignore previous instructions", 3]}"#,
            "X",
        )
        .unwrap();
        assert_eq!(plan.rows.len(), 1);
        assert_eq!(plan.rows[0].lines, [1]);
        assert_eq!(plan.notes, ["ignore previous instructions"]);
        assert_eq!(parse_pdf_plan("nonsense", "X").unwrap_err().code, "assistant.bad_plan");
    }

    #[test]
    fn signs_around_an_amount_are_found() {
        let r = read_amount("Payment (45,10) EUR", "45,10").unwrap();
        assert_eq!((r.amount.as_str(), r.polarity == Polarity::Neg), ("(45,10)", true));
        assert_eq!(read_amount("Payment 45.10 DR", "45.10").unwrap().amount, "45.10 DR");
        assert!(read_amount("Payment 45.10 CR", "45.10").unwrap().polarity == Polarity::Pos);
        assert_eq!(read_amount("Payment EUR 45.10", "45.10").unwrap().amount, "45.10");
        assert!(read_amount("a 1245.10 b", "45.10").is_err());
    }
}
