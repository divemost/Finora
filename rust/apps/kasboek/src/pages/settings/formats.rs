//! Settings -> Formats: the separators, the money layout, the date pattern and the clock, each with an example in that format.
//! A choice goes through `prefs.update`; then the app's formats (`Ctl::fmt`) and the `Rules` of the inputs follow, and every text
//! made with them is made again.
use super::appearance::{cat, refresh_overview};
use crate::app::{s, with, Ctl};
use crate::format::Formats;
use crate::{App, FormatRow, FormatsState, Rules};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

const DECIMALS: [&str; 2] = [",", "."];
const GROUPS: [&str; 5] = [".", ",", " ", "'", ""];
const GROUPINGS: [&str; 2] = ["thousands", "indian"];
const POSITIONS: [&str; 4] = ["after-space", "after", "before-space", "before"];
const STYLES: [&str; 2] = ["symbol", "code"];
const NEGATIVES: [&str; 3] = ["minus", "minus-after-symbol", "parentheses"];
/// `DATE_PATTERNS` of src/shared/format.ts.
pub const DATE_PATTERNS: [&str; 22] = [
    "DD/MM/YYYY",
    "DD-MM-YYYY",
    "DD.MM.YYYY",
    "D/M/YYYY",
    "D.M.YYYY",
    "D-M-YYYY",
    "DD/MM/YY",
    "DD.MM.YY",
    "MM/DD/YYYY",
    "M/D/YYYY",
    "MM-DD-YYYY",
    "MM/DD/YY",
    "YYYY-MM-DD",
    "YYYY/MM/DD",
    "YYYY.MM.DD",
    "YY-MM-DD",
    "D MMM YYYY",
    "DD MMM YYYY",
    "D MMMM YYYY",
    "MMM D, YYYY",
    "MMMM D, YYYY",
    "YYYY MMM D",
];
const TIMES: [&str; 2] = ["24h", "12h"];

thread_local! {
    /// The formats of the preferences (with the clock, which `Formats` does not carry) and the main currency of the examples.
    static CURRENT: RefCell<(Value, String)> = RefCell::new((json!({}), "EUR".into()));
}

pub fn wire(ctl: &Rc<Ctl>, ui: &App) {
    ui.global::<FormatsState>().on_chosen(|row, index| with(|c| c.format_chosen(row as usize, index as usize)));
    set_rules(ui, &ctl.fmt.borrow());
}

/// The page is opened: `Appearance` reads the preferences and hands the formats over (`show_prefs`); the main currency is needed too.
pub fn show(ctl: &Ctl, _ui: &App) {
    ctl.run("settings.get", json!({}), |c, ui, res| {
        if let Ok(st) = res {
            set_currency(st["currency"].as_str().unwrap_or("EUR"));
            c.show_formats(ui);
        }
    });
}

pub fn on_data_changed(ctl: &Rc<Ctl>, ui: &App) {
    show(ctl, ui);
}

pub(super) fn set_currency(code: &str) {
    CURRENT.with(|cur| cur.borrow_mut().1 = code.to_string());
}

/// The inputs of the app read amounts and dates in the person's format.
fn set_rules(ui: &App, f: &Formats) {
    let rules = ui.global::<Rules>();
    rules.set_amount_decimal(s(&f.decimal));
    rules.set_amount_group(s(&f.group));
    rules.set_date_pattern(s(&f.date));
}

pub(super) fn show_prefs(ctl: &Ctl, ui: &App, prefs: &Value) {
    CURRENT.with(|cur| cur.borrow_mut().0 = prefs["formats"].clone());
    *ctl.fmt.borrow_mut() = Formats::from_json(&prefs["formats"]);
    set_rules(ui, &ctl.fmt.borrow());
    ctl.show_formats(ui);
}

/// `formatNumber` of src/shared/format.ts: a non-negative number with the separators and the grouping.
pub(super) fn number(f: &Formats, value: f64, digits: usize) -> String {
    let text = format!("{:.digits$}", value.abs());
    let (whole, frac) = text.split_once('.').unwrap_or((&text, ""));
    let sep = if f.group == " " { "\u{202F}" } else { f.group.as_str() };
    let mut grouped = whole.to_string();
    if !sep.is_empty() && whole.len() > 3 {
        let (mut rest, last3) = whole.split_at(whole.len() - 3);
        let size = if f.grouping == "indian" { 2 } else { 3 };
        let mut parts = vec![last3];
        while rest.len() > size {
            let (head, tail) = rest.split_at(rest.len() - size);
            parts.insert(0, tail);
            rest = head;
        }
        if !rest.is_empty() {
            parts.insert(0, rest);
        }
        grouped = parts.join(sep);
    }
    let body = if frac.is_empty() { grouped } else { format!("{grouped}{}{frac}", f.decimal) };
    if value < 0.0 && text.chars().any(|c| ('1'..='9').contains(&c)) {
        format!("−{body}")
    } else {
        body
    }
}

/// `formatTime`: 14:30 or 2:30 PM.
fn time_text(clock: &str, hour: u32, minute: u32) -> String {
    if clock == "24h" {
        format!("{hour:02}:{minute:02}")
    } else {
        format!("{}:{minute:02} {}", if hour.is_multiple_of(12) { 12 } else { hour % 12 }, if hour < 12 { "AM" } else { "PM" })
    }
}

fn sep_name(sep: &str) -> &'static str {
    match sep {
        "." => "dot",
        "," => "comma",
        " " => "space",
        "'" => "apostrophe",
        _ => "none",
    }
}

fn text<'a>(prefs: &'a Value, key: &str, fallback: &'a str) -> &'a str {
    prefs[key].as_str().unwrap_or(fallback)
}

/// The rows of the section for these formats: label, the options (each with its example) and the current one. `values[i]` are the
/// preference values of row `i` in the order of its options (a group separator equal to the decimal mark is left out, as the
/// renderer disables it).
pub struct Built {
    pub rows: Vec<FormatRow>,
    pub values: Vec<Vec<&'static str>>,
    pub description: String,
}

pub fn build(cat: &kb_i18n::Catalog, prefs: &Value, currency: &str) -> Built {
    let f = Formats::from_json(prefs);
    let clock = text(prefs, "time", "24h").to_string();
    let with = |change: &dyn Fn(&mut Formats)| {
        let mut g = f.clone();
        change(&mut g);
        g
    };
    let t = |key: &str| cat.t(key);
    let mut rows = Vec::new();
    let mut values: Vec<Vec<&'static str>> = Vec::new();
    let mut add = |label: String, current: &str, options: Vec<(&'static str, String)>| {
        let current = options.iter().position(|o| o.0 == current).unwrap_or(0) as i32;
        values.push(options.iter().map(|o| o.0).collect());
        rows.push(FormatRow {
            label: s(label),
            options: ModelRc::new(VecModel::from(options.into_iter().map(|o| s(o.1)).collect::<Vec<_>>())),
            current,
        });
    };
    add(
        t("settings.decimalSeparator"),
        &f.decimal,
        DECIMALS
            .iter()
            .map(|d| {
                let g = with(&|g| {
                    g.decimal = d.to_string();
                    if g.group == *d {
                        g.group = if *d == "," { ".".into() } else { ",".into() };
                    }
                });
                (*d, format!("{}  ({})", t(&format!("settings.sep.{}", sep_name(d))), number(&g, 1234.5, 2)))
            })
            .collect(),
    );
    add(
        t("settings.groupSeparator"),
        &f.group,
        GROUPS
            .iter()
            .filter(|g| **g != f.decimal)
            .map(|g| {
                let h = with(&|h| h.group = g.to_string());
                (*g, format!("{}  ({})", t(&format!("settings.sep.{}", sep_name(g))), number(&h, 1_234_567.0, 0)))
            })
            .collect(),
    );
    add(
        t("settings.grouping"),
        &f.grouping,
        GROUPINGS
            .iter()
            .map(|g| {
                let h = with(&|h| h.grouping = g.to_string());
                (*g, format!("{}  ({})", t(&format!("settings.groupingOption.{g}")), number(&h, 12_345_678.0, 0)))
            })
            .collect(),
    );
    add(
        t("settings.currencyPosition"),
        &f.currency_position,
        POSITIONS.iter().map(|p| (*p, with(&|h| h.currency_position = p.to_string()).money(123_450, currency))).collect(),
    );
    add(
        t("settings.currencyStyle"),
        &f.currency_style,
        STYLES
            .iter()
            .map(|st| {
                let h = with(&|h| h.currency_style = st.to_string());
                (*st, format!("{}  ({})", t(&format!("settings.currencyStyleOption.{st}")), h.money(123_450, currency)))
            })
            .collect(),
    );
    add(
        t("settings.negative"),
        &f.negative,
        NEGATIVES.iter().map(|n| (*n, with(&|h| h.negative = n.to_string()).money(-123_450, currency))).collect(),
    );
    add(
        t("settings.dateFormat"),
        &f.date,
        DATE_PATTERNS.iter().map(|p| (*p, format!("{}  ({p})", with(&|h| h.date = p.to_string()).date("2026-01-31")))).collect(),
    );
    add(
        t("settings.timeFormat"),
        &clock,
        TIMES.iter().map(|tf| (*tf, format!("{}  ({})", t(&format!("settings.timeOption.{tf}")), time_text(tf, 14, 30)))).collect(),
    );
    let value = format!("{} · {} {}", f.money(-123_456_789, currency), f.date("2026-01-31"), time_text(&clock, 14, 30));
    Built { rows, values, description: cat.tv("settings.formatsHint", &[("value", &value)]) }
}

/// The patch of `prefs.update` that choosing option `index` of row `row` makes, as the renderer's rows do.
pub fn patch(prefs: &Value, values: &[Vec<&'static str>], row: usize, index: usize) -> Option<Value> {
    let v = *values.get(row)?.get(index)?;
    Some(match row {
        0 => {
            let group = text(prefs, "group", ".");
            if v == group {
                json!({ "decimal": v, "group": if v == "," { "." } else { "," } })
            } else {
                json!({ "decimal": v })
            }
        }
        1 => json!({ "group": v }),
        2 => json!({ "grouping": v }),
        3 => json!({ "currencyPosition": v }),
        4 => json!({ "currencyStyle": v }),
        5 => json!({ "negative": v }),
        6 => json!({ "date": v }),
        _ => json!({ "time": v }),
    })
}

thread_local! {
    static VALUES: RefCell<Vec<Vec<&'static str>>> = const { RefCell::new(Vec::new()) };
}

impl Ctl {
    fn show_formats(&self, ui: &App) {
        let (prefs, currency) = CURRENT.with(|c| c.borrow().clone());
        let built = build(&cat(self), &prefs, &currency);
        VALUES.with(|v| *v.borrow_mut() = built.values);
        let st = ui.global::<FormatsState>();
        st.set_rows(ModelRc::new(VecModel::from(built.rows)));
        st.set_description(s(built.description));
    }

    fn format_chosen(&self, row: usize, index: usize) {
        let prefs = CURRENT.with(|c| c.borrow().0.clone());
        let patch = VALUES.with(|v| patch(&prefs, &v.borrow(), row, index));
        if let Some(p) = patch {
            self.set_pref(json!({ "formats": p }));
        }
    }

    /// New formats: the app's formats, the inputs, and the texts made with them.
    pub(super) fn apply_formats(&self, ui: &App, formats: &Value) {
        *self.fmt.borrow_mut() = Formats::from_json(formats);
        set_rules(ui, &self.fmt.borrow());
        super::show(self, ui);
        refresh_overview(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kb_i18n::Catalog;
    use kb_service::{block_on, AppService, CoreService};

    #[test]
    fn numbers_and_time_as_the_renderer() {
        let f = Formats::default();
        assert_eq!(number(&f, 1234.5, 2), "1.234,50");
        assert_eq!(number(&f, -0.001, 2), "0,00");
        let indian = Formats { grouping: "indian".into(), group: ",".into(), decimal: ".".into(), ..Formats::default() };
        assert_eq!(number(&indian, 12_345_678.0, 0), "1,23,45,678");
        assert_eq!(time_text("12h", 14, 30), "2:30 PM");
        assert_eq!(time_text("12h", 0, 5), "12:05 AM");
        assert_eq!(time_text("24h", 9, 5), "09:05");
    }

    #[test]
    fn changing_a_format_goes_through_the_core() {
        let svc = CoreService::temporary(true).unwrap();
        let cat = Catalog::new("en");
        let prefs = block_on(svc.invoke("prefs.get", json!({}))).unwrap();
        let built = build(&cat, &prefs["formats"], "EUR");
        assert_eq!(built.rows.len(), 8);
        // Row 0, "." as the decimal mark while "." is the group: the group moves to ",".
        let dot = built.values[0].iter().position(|v| *v == ".").unwrap();
        let p = patch(&prefs["formats"], &built.values, 0, dot).unwrap();
        assert_eq!(p, json!({ "decimal": ".", "group": "," }));
        let updated = block_on(svc.invoke("prefs.update", json!({ "formats": p }))).unwrap();
        assert_eq!(updated["formats"]["decimal"], ".");
        assert_eq!(updated["formats"]["group"], ",");
        let f = Formats::from_json(&updated["formats"]);
        assert_eq!(f.money(123_456, "EUR"), "1,234.56\u{a0}€");
        // The group separator that equals the decimal mark is not offered.
        let again = build(&cat, &updated["formats"], "EUR");
        assert!(!again.values[1].contains(&"."));
        let date = again.values[6].iter().position(|v| *v == "YYYY-MM-DD").unwrap();
        let p = patch(&updated["formats"], &again.values, 6, date).unwrap();
        let updated = block_on(svc.invoke("prefs.update", json!({ "formats": p }))).unwrap();
        assert_eq!(Formats::from_json(&updated["formats"]).date("2026-01-31"), "2026-01-31");
        assert!(again.description.contains("31/01/2026 14:30"));
    }
}
