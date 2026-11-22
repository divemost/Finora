//! The sentence on a confirmation card, and the check of a PDF import (`describeChange`, `isPdfCommit` and the helpers of
//! src/main/assistant/tools.ts). Written for the person, in their own number and date formats. What the model asked for is shown as
//! it is, so the person approves what will really happen; the account number of a rule taken from a transaction is shown in full
//! (the person sees their own data, the model never does).
//!
//! Not as the TypeScript has it: the money of a currency without a table entry is written with its code, the months are English
//! (as `formatDate` without a language), the card of `import.commit` is the general sentence (the TypeScript adds the rows, the
//! total and the dates of the open file), and the exchange cost of `transfers.setCost` is written in the currency of the
//! transaction asked about.
use kb_core::finance::{list_categories, main_currency};
use kb_core::jsstr::{js_trim, slice_units};
use kb_core::{Actor, Core};
use kb_db::queries::memory::MemoryQueries;
use kb_db::{Queries, SqliteStore};
use serde_json::Value;
use std::collections::HashMap;

/// `getPrefs().formats`, as far as money and dates need them.
struct Formats {
    decimal: String,
    group: String,
    grouping: String,
    currency_position: String,
    currency_style: String,
    negative: String,
    date: String,
}

impl Formats {
    fn of(core: &Core<SqliteStore>) -> Self {
        let prefs = core.dispatch("prefs.get", Value::Null, Actor::User).unwrap_or(Value::Null);
        let f = &prefs["formats"];
        let get = |key: &str, fallback: &str| f[key].as_str().unwrap_or(fallback).to_owned();
        Self {
            decimal: get("decimal", ","),
            group: get("group", "."),
            grouping: get("grouping", "thousands"),
            currency_position: get("currencyPosition", "after-space"),
            currency_style: get("currencyStyle", "symbol"),
            negative: get("negative", "minus"),
            date: get("date", "DD/MM/YYYY"),
        }
    }

    fn group_digits(&self, digits: &str) -> String {
        let sep = if self.group == " " { "\u{202F}" } else { self.group.as_str() };
        if sep.is_empty() || digits.len() <= 3 {
            return digits.to_owned();
        }
        let (mut rest, last3) = digits.split_at(digits.len() - 3);
        let size = if self.grouping == "indian" { 2 } else { 3 };
        let mut parts: Vec<&str> = Vec::new();
        while rest.len() > size {
            let (head, tail) = rest.split_at(rest.len() - size);
            parts.insert(0, tail);
            rest = head;
        }
        if !rest.is_empty() {
            parts.insert(0, rest);
        }
        parts.push(last3);
        parts.join(sep)
    }

    /// `formatMoney`.
    fn money(&self, cents: i64, currency: &str) -> String {
        let digits = if matches!(currency, "JPY" | "KRW" | "VND" | "CLP" | "ISK" | "UGX" | "XAF" | "XOF") { 0 } else { 2 };
        let abs = cents.unsigned_abs();
        let number = if digits == 0 {
            self.group_digits(&((abs + 50) / 100).to_string())
        } else {
            format!("{}{}{:02}", self.group_digits(&(abs / 100).to_string()), self.decimal, abs % 100)
        };
        let negative = cents < 0 && number.chars().any(|c| ('1'..='9').contains(&c));
        let unit = if self.currency_style == "code" { currency.to_owned() } else { symbol(currency) };
        let code_like = unit.chars().count() > 1 && unit.chars().all(|c| c.is_ascii_uppercase());
        let space = if self.currency_position.ends_with("space") || code_like { "\u{A0}" } else { "" };
        let before = self.currency_position.starts_with("before");
        let plain = if before { format!("{unit}{space}{number}") } else { format!("{number}{space}{unit}") };
        if !negative {
            return plain;
        }
        match self.negative.as_str() {
            "parentheses" => format!("({plain})"),
            "minus-after-symbol" if before => format!("{unit}{space}−{number}"),
            _ => format!("−{plain}"),
        }
    }

    /// `formatDate` of an ISO date.
    fn date(&self, iso: &str) -> String {
        const MONTHS: [&str; 12] =
            ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        let num = |from: usize, to: usize| iso.get(from..to).and_then(|t| t.parse::<usize>().ok()).unwrap_or(0);
        let (y, m, d) = (num(0, 4), num(5, 7).clamp(1, 12), num(8, 10));
        let mut out = String::new();
        let mut rest = self.date.as_str();
        while !rest.is_empty() {
            let token = ["YYYY", "YY", "MMMM", "MMM", "MM", "M", "DD", "D"].into_iter().find(|t| rest.starts_with(t));
            match token {
                Some(t) => {
                    out.push_str(&match t {
                        "YYYY" => y.to_string(),
                        "YY" => format!("{:02}", y % 100),
                        "MMMM" => MONTHS[m - 1].to_owned(),
                        "MMM" => MONTHS[m - 1][..3].to_owned(),
                        "MM" => format!("{m:02}"),
                        "M" => m.to_string(),
                        "DD" => format!("{d:02}"),
                        _ => d.to_string(),
                    });
                    rest = &rest[t.len()..];
                }
                None => {
                    let c = rest.chars().next().unwrap_or(' ');
                    out.push(c);
                    rest = &rest[c.len_utf8()..];
                }
            }
        }
        out
    }
}

/// `Intl.NumberFormat('en', {style: 'currency'})` symbols of the common currencies; the code for the rest.
fn symbol(currency: &str) -> String {
    match currency {
        "EUR" => "€",
        "USD" => "$",
        "GBP" => "£",
        "JPY" => "¥",
        "CNY" => "CN¥",
        "INR" => "₹",
        "KRW" => "₩",
        "BRL" => "R$",
        "AUD" => "A$",
        "CAD" => "CA$",
        "NZD" => "NZ$",
        "MXN" => "MX$",
        "HKD" => "HK$",
        "ILS" => "₪",
        "VND" => "₫",
        other => other,
    }
    .to_owned()
}

/// `String(x)` of a value of a tool's input.
fn js_string(v: Option<&Value>) -> String {
    match v {
        None => "undefined".to_owned(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(items)) => items.iter().map(|i| js_string(Some(i))).collect::<Vec<_>>().join(","),
        Some(Value::Object(_)) => "[object Object]".to_owned(),
        Some(other) => other.to_string(),
    }
}

/// `Number(x)` of a value, as cents.
fn cents_of(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().map_or(0, |f| f.round() as i64),
        Some(Value::String(s)) => kb_core::jsstr::js_number(s).round() as i64,
        _ => 0,
    }
}

fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        Some(_) => true,
    }
}

struct Describe<'a> {
    core: &'a Core<SqliteStore>,
    formats: Formats,
    main: String,
}

impl Describe<'_> {
    fn db(&self) -> &SqliteStore {
        self.core.db().expect("describe_change checked that the core is open, and the worker is the only thread that closes it")
    }

    fn money(&self, cents: i64, currency: Option<&str>) -> String {
        self.formats.money(cents, currency.unwrap_or(&self.main))
    }

    fn category(&self, id: Option<&Value>) -> String {
        if matches!(id, None | Some(Value::Null)) {
            return "Uncategorised".to_owned();
        }
        let wanted = id.and_then(Value::as_i64);
        let name = list_categories(self.db()).ok().and_then(|all| all.into_iter().find(|c| Some(c.id) == wanted)).map(|c| c.name);
        name.unwrap_or_else(|| format!("category {}", js_string(id)))
    }

    /// "25 transactions (−€6,412.30, 3 Jan – 2 Nov 2026): Golden Empire Tours, Bolt ×2, …"
    fn transactions(&self, ids: Option<&Value>) -> String {
        let list: Vec<i64> = ids
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .filter(|i| i.unsigned_abs() <= 9_007_199_254_740_991)
            .collect();
        if list.is_empty() {
            return "no transactions".to_owned();
        }
        let rows: Vec<_> = list.iter().take(5000).filter_map(|id| self.db().tx_get(*id).ok().flatten()).collect();
        if rows.is_empty() {
            return format!("{} transaction(s)", list.len());
        }
        let total = if rows.iter().all(|r| r.currency == self.main) {
            format!("{}, ", self.money(rows.iter().map(|r| r.amount_cents).sum(), None))
        } else {
            String::new()
        };
        let mut dates: Vec<&str> = rows.iter().map(|r| r.booking_date.as_str()).collect();
        dates.sort_unstable();
        let (first, last) = (dates[0], dates[dates.len() - 1]);
        let range =
            if first == last { self.formats.date(first) } else { format!("{} – {}", self.formats.date(first), self.formats.date(last)) };
        let mut payees: Vec<(String, usize)> = Vec::new();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for r in &rows {
            let source = match r.counterparty_name.as_deref() {
                Some(n) if !n.is_empty() => n,
                _ => r.description.as_str(),
            };
            let name = slice_units(js_trim(source), 40).to_owned();
            match seen.get(&name) {
                Some(&at) => payees[at].1 += 1,
                None => {
                    seen.insert(name.clone(), payees.len());
                    payees.push((name, 1));
                }
            }
        }
        payees.sort_by_key(|p| std::cmp::Reverse(p.1));
        let names: Vec<String> = payees.iter().take(3).map(|(n, c)| if *c > 1 { format!("{n} ×{c}") } else { n.clone() }).collect();
        let s = if rows.len() == 1 { "" } else { "s" };
        format!("{} transaction{s} ({total}{range}): {}{}", rows.len(), names.join(", "), if payees.len() > 3 { ", …" } else { "" })
    }

    fn rule_text(&self, field: Option<&Value>, pattern: Option<&Value>, how: Option<&Value>) -> String {
        let field_name = js_string(field);
        let shown = match field_name.as_str() {
            "counterparty" => "counterparty".to_owned(),
            "description" => "description".to_owned(),
            "any" => "counterparty or description".to_owned(),
            "iban" => "account number".to_owned(),
            other => other.to_owned(),
        };
        let how = if field_name == "iban" {
            "is"
        } else {
            let kind = if how.is_none() || matches!(how, Some(Value::Null)) { "contains".to_owned() } else { js_string(how) };
            match kind.as_str() {
                "word" => "contains the word",
                "starts" => "starts with",
                _ => "contains",
            }
        };
        format!("{shown} {how} “{}”", js_string(pattern))
    }

    /// ", 14 now" style reach of a rule that is about to be created.
    fn rule_reach(&self, input: &Value) -> String {
        let field = input["field"].as_str().unwrap_or("");
        let pattern = js_string(input.get("pattern").filter(|p| !p.is_null()).or(Some(&Value::String(String::new()))));
        let how = input["match"].as_str().unwrap_or("contains");
        let Some(category) = input["categoryId"].as_i64() else { return String::new() };
        match kb_core::rules::preview_rule(self.db(), field, &pattern, how, Some(category)) {
            Ok(p) => {
                let other = if p.other_category > 0 {
                    format!("; {} already in another category stay there", p.other_category)
                } else {
                    String::new()
                };
                format!(" ({} now{other})", p.uncategorised)
            }
            Err(_) => String::new(),
        }
    }

    fn account(&self, id: Option<&Value>) -> Option<(String, String)> {
        let row = self.db().account_get(id.and_then(Value::as_i64)?).ok().flatten()?;
        Some((row.name, row.currency))
    }

    fn describe(&self, op: &str, input: &Value) -> String {
        let get = |k: &str| input.get(k);
        match op {
            "budgets.set" => {
                let (category, month) = (self.category(get("categoryId")), js_string(get("month")));
                if matches!(get("amountCents"), Some(Value::Null)) {
                    format!("Remove the {category} budget for {month}")
                } else {
                    format!("Set the {category} budget for {month} to {}", self.money(cents_of(get("amountCents")), None))
                }
            }
            "transactions.categorize" => format!("Put {} in {}", self.transactions(get("ids")), self.category(get("categoryId"))),
            "transactions.edit" => {
                let tx = get("id").and_then(Value::as_i64).and_then(|id| self.db().tx_get(id).ok().flatten());
                let what = match tx {
                    Some(t) => {
                        let who = match t.counterparty_name.as_deref() {
                            Some(n) if !n.is_empty() => n.to_owned(),
                            _ => t.description.clone(),
                        };
                        format!(
                            "the transaction of {} ({}, {})",
                            t.booking_date,
                            self.money(t.amount_cents, Some(&t.currency)),
                            slice_units(&who, 50)
                        )
                    }
                    None => "a transaction".to_owned(),
                };
                let mut parts: Vec<String> = Vec::new();
                if get("categoryId").is_some() {
                    parts.push(format!("category → {}", self.category(get("categoryId"))));
                }
                if get("counterpartyName").is_some() {
                    let name = if matches!(get("counterpartyName"), Some(Value::Null)) {
                        String::new()
                    } else {
                        js_string(get("counterpartyName"))
                    };
                    parts.push(format!("name → “{name}”"));
                }
                if get("description").is_some() {
                    parts.push(format!("description → “{}”", slice_units(&js_string(get("description")), 80)));
                }
                if get("notes").is_some() {
                    parts.push(if truthy(get("notes")) {
                        format!("note → “{}”", slice_units(&js_string(get("notes")), 80))
                    } else {
                        "remove the note".to_owned()
                    });
                }
                format!("Change {what}: {}", if parts.is_empty() { "nothing".to_owned() } else { parts.join(", ") })
            }
            "transactions.rename" => format!("Rename {} to “{}”", self.transactions(get("ids")), js_string(get("counterpartyName"))),
            "memory.remember" => format!("Remember: “{}”", slice_units(&js_string(get("text")), 300)),
            "memory.forget" => {
                let memories = self.db().memory_rows().unwrap_or_default();
                let texts: Vec<String> = get("ids")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|id| memories.iter().find(|m| Some(m.id) == id.as_i64()))
                    .map(|m| m.text.clone())
                    .filter(|t| !t.is_empty())
                    .collect();
                if texts.is_empty() {
                    "Forget something that is no longer remembered".to_owned()
                } else {
                    format!("Forget: {}", texts.iter().map(|t| format!("“{}”", slice_units(t, 120))).collect::<Vec<_>>().join(", "))
                }
            }
            "goals.create" => {
                let by = if truthy(get("targetDate")) { format!(" by {}", js_string(get("targetDate"))) } else { String::new() };
                format!("Create the savings goal “{}”: {}{by}", js_string(get("name")), self.money(cents_of(get("targetCents")), None))
            }
            "recurring.hide" => {
                let key = js_string(get("key"));
                let found = kb_core::recurring::find_recurring(self.core, &self.core.today()).ok();
                let name = found
                    .and_then(|f| f.items.into_iter().chain(f.hidden).find(|i| i.key == key).map(|i| i.name))
                    .unwrap_or_else(|| key.strip_prefix("in:").or_else(|| key.strip_prefix("out:")).unwrap_or(&key).to_owned());
                if matches!(get("hidden"), Some(Value::Bool(false))) {
                    format!("Count “{name}” as a fixed cost again")
                } else {
                    format!("Stop counting “{name}” as a fixed cost")
                }
            }
            "transactions.split" => {
                let parts = get("parts").and_then(Value::as_array).cloned().unwrap_or_default();
                if parts.is_empty() {
                    return "Remove the split of a transaction".to_owned();
                }
                let each: Vec<String> = parts
                    .iter()
                    .map(|p| format!("{} {}", self.money(cents_of(p.get("amountCents")), None), self.category(p.get("categoryId"))))
                    .collect();
                format!("Split a transaction into {}", each.join(", "))
            }
            "transfers.setCost" => {
                let currency = get("id").and_then(Value::as_i64).and_then(|id| self.db().tx_get(id).ok().flatten()).map(|t| t.currency);
                format!(
                    "Set the exchange cost of this transfer to {} (counted as a fee)",
                    self.money(cents_of(get("costCents")), currency.as_deref())
                )
            }
            "transfers.pair" => {
                let n = get("pairs").and_then(Value::as_array).map_or(0, Vec::len);
                format!(
                    "Pair {n} transfer{} between your own accounts (both halves count as neither income nor spending)",
                    if n == 1 { "" } else { "s" }
                )
            }
            "rules.create" => {
                let reach = if matches!(get("applyToExisting"), Some(Value::Bool(false))) {
                    String::new()
                } else {
                    format!(", and apply it to uncategorised transactions{}", self.rule_reach(input))
                };
                format!(
                    "Create a rule: {} → {}{reach}",
                    self.rule_text(get("field"), get("pattern"), get("match")),
                    self.category(get("categoryId"))
                )
            }
            "rules.update" => {
                let rules = self.db().rules_all().unwrap_or_default();
                let Some(old) = get("id").and_then(Value::as_i64).and_then(|id| rules.into_iter().find(|r| r.id == id)) else {
                    return "Change a rule that no longer exists".to_owned();
                };
                let (of, op_, om) =
                    (Value::String(old.field.clone()), Value::String(old.pattern.clone()), Value::String(old.match_kind.clone()));
                let given = |k: &str| get(k).filter(|v| !v.is_null());
                let (field, pattern, how) =
                    (given("field").unwrap_or(&of), given("pattern").unwrap_or(&op_), given("match").unwrap_or(&om));
                let category = Value::from(old.category_id);
                let next_category = given("categoryId").unwrap_or(&category);
                format!(
                    "Change the rule {} → {} into {} → {}",
                    self.rule_text(Some(&of), Some(&op_), Some(&om)),
                    self.category(Some(&category)),
                    self.rule_text(Some(field), Some(pattern), Some(how)),
                    self.category(Some(next_category))
                )
            }
            "rules.delete" => {
                let rules = self.db().rules_all().unwrap_or_default();
                match get("id").and_then(Value::as_i64).and_then(|id| rules.into_iter().find(|r| r.id == id)) {
                    Some(old) => format!(
                        "Delete the rule {} → {} (transactions keep their category)",
                        self.rule_text(
                            Some(&Value::String(old.field)),
                            Some(&Value::String(old.pattern)),
                            Some(&Value::String(old.match_kind))
                        ),
                        self.category(Some(&Value::from(old.category_id)))
                    ),
                    None => "Delete a rule that no longer exists".to_owned(),
                }
            }
            "categories.create" => format!("Create the {} category “{}”", js_string(get("kind")), js_string(get("name"))),
            "import.commit" => "Import the ready rows of the open CSV as transactions".to_owned(),
            "accounts.create" => {
                let other = truthy(get("currency")) && js_string(get("currency")) != self.main;
                format!(
                    "Add the account “{}”{}",
                    js_string(get("name")),
                    if other { format!(" in {}", js_string(get("currency"))) } else { String::new() }
                )
            }
            "valuations.set" => {
                let (name, currency) = self.account(get("accountId")).unzip();
                format!(
                    "Record that {} was worth {} on {}",
                    name.unwrap_or_else(|| "the account".to_owned()),
                    self.money(cents_of(get("valueCents")), currency.as_deref()),
                    js_string(get("date"))
                )
            }
            "balances.set" => {
                let (name, currency) = self.account(get("accountId")).unzip();
                format!(
                    "Record that the bank showed {} for {} at the end of {}",
                    self.money(cents_of(get("balanceCents")), currency.as_deref()),
                    name.unwrap_or_else(|| "the account".to_owned()),
                    js_string(get("date"))
                )
            }
            "fx.setRate" => format!(
                "Set the exchange rate on {}: 1 EUR = {} {}",
                js_string(get("date")),
                js_string(get("perEur")),
                js_string(get("currency"))
            ),
            _ => format!("{op}: {}", slice_units(&input.to_string(), 200)),
        }
    }
}

/// One readable sentence for the confirmation card (`describeChange`).
pub(super) fn describe_change(core: &Core<SqliteStore>, op: &str, input: &Value) -> String {
    let plain = || format!("{op}: {}", slice_units(&input.to_string(), 200));
    let Ok(main) = core.db().and_then(main_currency) else { return plain() };
    let describe = Describe { core, formats: Formats::of(core), main };
    // A rule taken from a transaction shows the person the account number it will look for.
    if matches!(op, "rules.create" | "rules.update") && input.get("fromTransactionId").is_some_and(Value::is_number) {
        let field = input["field"].as_str().map(str::to_owned).or_else(|| {
            let id = input["id"].as_i64()?;
            describe.db().rules_all().ok()?.into_iter().find(|r| r.id == id).map(|r| r.field)
        });
        if let Ok(Some(pattern)) =
            kb_core::rules::rule_pattern(describe.db(), field.as_deref(), None, input["fromTransactionId"].as_i64(), false)
        {
            let mut with = input.clone();
            if let Some(o) = with.as_object_mut() {
                o.insert("pattern".into(), Value::String(pattern));
            }
            return describe.describe(op, &with);
        }
    }
    describe.describe(op, input)
}

/// Whether this change saves an import that must wait for the person: one read from a PDF (always), or from an XML statement that
/// seems to be for another account or whose balances do not add up (`isPdfCommit`).
pub(super) fn is_pdf_commit(core: &Core<SqliteStore>, op: &str, input: &Value) -> bool {
    if op != "import.commit" {
        return false;
    }
    let Some(id) = input.get("sessionId").and_then(Value::as_str).map(str::to_owned).or_else(|| kb_core::import::latest_session(core))
    else {
        return false;
    };
    let Ok(preview) = kb_core::import::preview(core, &id).and_then(|p| serde_json::to_value(p).map_err(|_| kb_core::AppError::failed()))
    else {
        return false;
    };
    match preview["fileKind"].as_str() {
        Some("pdf") => true,
        Some("xml") => {
            let xml = &preview["xml"];
            xml.is_object()
                && (xml["notes"].as_array().is_some_and(|n| n.iter().any(|n| n["code"] == "other_account"))
                    || xml["reconciliation"]["differenceCents"].as_i64().unwrap_or(0) != 0)
        }
        _ => false,
    }
}
