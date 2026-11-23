//! The page against the real core on a temporary database: the numbers on the screen are what `summary.year` returns, written the
//! way the person's formats say; the arrows and "All years" change the year; the CSV goes through `export.csv`. Also here, ignored by
//! default: the screenshots (`P6_SHOTS=dir P6_THEME=light|dark P6_LANG=en|de`).
use super::testkit::Harness;
use super::*;
use crate::testkit::hook;
use kb_service::{AppService, CoreService};
use serde_json::json;
use slint::Model;
use std::sync::Arc;

fn category(h: &Harness, kind: &str) -> i64 {
    let list = h.call("categories.list", json!({}));
    list.as_array().unwrap().iter().find(|c| c["kind"] == kind && c["archived"] == false).expect("a category")["id"].as_i64().unwrap()
}

/// Two years of life: a salary and some spending in 2026 (one payment without a category), a little in 2025.
fn household(h: &Harness) {
    let (income, expense) = (category(h, "income"), category(h, "expense"));
    for (date, cents, category) in [
        ("2026-01-25", 285_000, Some(income)),
        ("2026-02-25", 285_000, Some(income)),
        ("2026-11-02", 3_000_000, Some(income)),
        ("2026-01-10", -85_000, Some(expense)),
        ("2026-02-10", -85_050, Some(expense)),
        ("2026-03-05", -1_234, None),
        ("2025-12-24", 120_000, Some(income)),
        ("2025-12-28", -20_000, Some(expense)),
    ] {
        h.call(
            "transactions.create",
            json!({ "accountId": 1, "bookingDate": date, "amountCents": cents, "description": "x", "categoryId": category }),
        );
    }
    h.call("budgets.set", json!({ "categoryId": expense, "month": "2026-01", "amountCents": 90_000 }));
}

fn texts(model: slint::ModelRc<slint::SharedString>) -> Vec<String> {
    model.iter().map(|t| t.to_string()).collect()
}

#[test]
fn the_page_shows_what_the_year_summary_says() {
    crate::testkit::run(|| {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, "light", "en");
        household(&h);
        h.open("year");
        let state = h.ui.global::<YearState>();
        let fmt = h.ctl.fmt.borrow().clone();
        let money = |c: i64| fmt.money(c, "EUR");
        let op = h.call("summary.year", json!({ "year": 2026 }));
        let (income, spending) = (op["incomeCents"].as_i64().unwrap(), op["spendingCents"].as_i64().unwrap());
        assert_eq!((income, spending), (3_570_000, 171_284));

        // The three numbers, the hints and the exports.
        assert_eq!(state.get_year(), 2026);
        assert!(state.get_loaded() && state.get_error().is_empty());
        assert_eq!(state.get_income(), money(income));
        assert_eq!(state.get_spending(), money(spending));
        assert_eq!(state.get_spending_hint().to_string(), format!("Budgeted: {}", money(90_000)));
        assert_eq!(state.get_net().to_string(), format!("+{}", money(income - spending)));
        assert_eq!(state.get_net_tone(), "accent");
        assert_eq!(state.get_net_hint(), "95% of income");
        assert!(state.get_can_export());
        assert_eq!(state.get_pdf_note(), "export.pdf is not available in this version yet.");

        // The bars: twelve months, the same numbers, a text alternative with every month.
        let months = state.get_months();
        assert_eq!(months.row_count(), 12);
        for (i, m) in op["months"].as_array().unwrap().iter().enumerate() {
            let d = months.row_data(i).unwrap();
            assert_eq!(d.income as i64, m["incomeCents"].as_i64().unwrap());
            assert_eq!(d.spending as i64, m["spendingCents"].as_i64().unwrap());
            assert_eq!(d.spending_text.to_string(), money(m["spendingCents"].as_i64().unwrap()));
        }
        assert_eq!(state.get_month_top(), 3_000_000.0);
        let summary = state.get_chart_summary().to_string();
        assert!(summary.starts_with("Jan: Income €2.850,00, Spending €850,00; Feb:"), "{summary}");
        assert_eq!(texts(state.get_month_heads()).len(), 12);

        // The table: every category of the answer with its months and total, the total lines add up.
        let rows: Vec<YearRow> = state.get_rows().iter().collect();
        let kinds: Vec<&str> = rows.iter().map(|r| r.kind.as_str()).collect();
        let categories = op["categories"].as_array().unwrap();
        let income_n = categories.iter().filter(|c| c["kind"] == "income").count();
        let expense_n = categories.len() - income_n;
        let mut expected = vec!["section"];
        expected.extend(vec!["row"; income_n]);
        expected.push("total");
        expected.push("section");
        expected.extend(vec!["row"; expense_n]);
        expected.push("total");
        assert_eq!(kinds, expected);
        assert_eq!(rows[0].name, "INCOME");
        let salary = &rows[1];
        let source = categories.iter().find(|c| c["kind"] == "income").unwrap();
        assert_eq!(salary.total.to_string(), money(source["totalCents"].as_i64().unwrap()));
        let cells = texts(salary.cells.clone());
        assert_eq!(cells.len(), 12);
        assert_eq!(cells[0], "€2.850", "{cells:?}");
        assert_eq!(cells[2], "", "no money in March");
        assert_eq!(cells[10], "€30.000");
        assert!(
            salary.label.contains("Jan €2.850")
                && salary.label.ends_with(&format!("Total {}", money(source["totalCents"].as_i64().unwrap()))),
            "{}",
            salary.label
        );
        let income_total = &rows[income_n + 1];
        assert_eq!((income_total.kind.as_str(), income_total.total.to_string()), ("total", money(income)));
        let uncategorised = rows.iter().find(|r| r.name == "Uncategorised").expect("the payment without a category");
        assert_eq!(uncategorised.total.to_string(), money(1_234));
        assert_eq!(uncategorised.cells.row_data(2).unwrap(), "€12,34", "cents are kept when they are not 00");
        assert_eq!(rows.last().unwrap().total.to_string(), money(spending));

        // All years, the newest first, the shown one marked.
        let years: Vec<YearTotals> = state.get_years().iter().collect();
        assert_eq!(years.iter().map(|y| y.year).collect::<Vec<_>>(), [2026, 2025]);
        assert!(years[0].current && !years[1].current);
        assert_eq!(years[1].income.to_string(), money(120_000));
        assert_eq!((years[1].net.to_string(), years[1].tone.as_str()), (format!("+{}", money(100_000)), "accent"));

        // A year on its own: the arrows, "All years", and the limits of the operation.
        state.invoke_year_picked(2025);
        hook::pump();
        assert_eq!((state.get_year(), state.get_income().to_string()), (2025, money(120_000)));
        assert_eq!(state.get_spending_hint(), "");
        state.invoke_year_picked(2024);
        hook::pump();
        assert_eq!(state.get_income().to_string(), money(0));
        assert!(!state.get_can_export() && state.get_rows().row_count() == 0, "an empty year offers no export and no table");
        assert_eq!((state.get_net_tone(), state.get_net_hint()), ("".into(), "".into()));
        state.invoke_year_picked(1899);
        state.invoke_year_picked(2201);
        assert_eq!(state.get_year(), 2024, "outside what the operation accepts");

        // A change of the data refreshes the page.
        state.invoke_year_picked(2026);
        hook::pump();
        h.call("transactions.create", json!({ "accountId": 1, "bookingDate": "2026-04-01", "amountCents": -5_000, "description": "y" }));
        crate::pages::on_data_changed(&h.ctl, &h.ui);
        hook::pump();
        assert_eq!(state.get_spending().to_string(), money(spending + 5_000));
    });
}

#[test]
fn the_csv_of_the_year_goes_through_export_csv() {
    crate::testkit::run(|| {
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, "light", "en");
        household(&h);
        h.open("year");
        let state = h.ui.global::<YearState>();
        state.invoke_export_clicked();
        assert!(state.get_exporting(), "the button waits for the answer");
        hook::pump();
        assert!(!state.get_exporting(), "answered (the temporary core's desktop has no save dialog: nothing is written)");
        // The same call by hand: the rows of the year only.
        let labels: Vec<String> = EXPORT_COLUMNS.iter().map(|k| h.ctl.cat.t(&format!("export.col.{k}"))).collect();
        let answer = h.call(
            "export.csv",
            json!({ "filter": { "from": "2026-01-01", "to": "2026-12-31" }, "labels": labels, "defaultName": "Kasboek 2026.csv" }),
        );
        assert_eq!(answer["rows"], 6);
    });
}

/// A household with some life in it for the screenshots.
#[test]
#[ignore = "writes screenshots: needs P6_SHOTS"]
fn screenshots() {
    crate::testkit::run(|| {
        let (Ok(dir), theme, lang) = (
            std::env::var("P6_SHOTS"),
            std::env::var("P6_THEME").unwrap_or("light".into()),
            std::env::var("P6_LANG").unwrap_or("en".into()),
        ) else {
            return;
        };
        let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
        let h = Harness::new(service, &theme, &lang);
        super::testkit::life(&h);
        h.open("year");
        kb_ui::shot::open(&h.window, &h.ui, 1440, 1700, 1.0);
        hook::pump();
        slint::platform::update_timers_and_animations();
        kb_ui::shot::write_png(&h.window, &std::path::PathBuf::from(dir).join(format!("year-{theme}-{lang}.png")));
    });
}
