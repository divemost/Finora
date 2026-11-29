//! The page against the real core on a temporary database: the numbers on the screen are what `networth.summary` returns, the periods,
//! recording a value of an investment (add, edit, delete) and setting the balance of a bank account, driven through the callbacks of
//! `AccountsState` the way the controls call them. Also here, ignored by default: the screenshots (`P6_SHOTS=dir P6_THEME=light|dark
//! P6_LANG=en|de`).
use super::*;
use crate::pages::year::testkit::{life, Harness};
use crate::testkit::hook;
use crate::{BalanceLine, ValueLine};
use kb_service::{AppService, CoreService};
use slint::Model;
use std::sync::Arc;

fn page(h: &Harness) -> AccountsState<'_> {
    h.ui.global::<AccountsState>()
}

fn harness() -> Harness {
    harness_with("light", "en")
}

fn harness_with(theme: &str, lang: &str) -> Harness {
    let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
    Harness::new(service, theme, lang)
}

fn texts(model: slint::ModelRc<slint::SharedString>) -> Vec<String> {
    model.iter().map(|t| t.to_string()).collect()
}

fn line(state: &AccountsState<'_>, name: &str) -> AccountLine {
    state.get_groups().iter().flat_map(|g| g.accounts.iter().collect::<Vec<_>>()).find(|a| a.name == name).expect("account")
}

#[test]
fn the_page_shows_what_the_net_worth_summary_says() {
    crate::testkit::run(|| {
        let h = harness();
        life(&h);
        h.open("accounts");
        let state = page(&h);
        let money = |c: i64| h.ctl.fmt.borrow().money(c, "EUR");
        let op = h.call("networth.summary", json!({ "months": 24 }));
        assert!(state.get_loaded() && state.get_error().is_empty());
        assert_eq!(state.get_total(), money(op["totalCents"].as_i64().unwrap()));
        assert_eq!(state.get_assets(), money(op["assetsCents"].as_i64().unwrap()));
        assert_eq!(state.get_debts(), money(-op["liabilitiesCents"].as_i64().unwrap()));
        assert_eq!(op["unconverted"], 1, "the dollar account has no rate");
        assert_eq!(state.get_unconverted_text(), "1 account has no exchange rate and is left out. Add rates in Settings → Currencies.");

        // The history: a point for each month with the same cents, the change over the period in the hint, the text alternative.
        let history = op["history"].as_array().unwrap();
        let points = state.get_points();
        assert_eq!(points.row_count(), history.len());
        for (i, h) in history.iter().enumerate() {
            let p = points.row_data(i).unwrap();
            assert_eq!(p.cents as i64, h["cents"].as_i64().unwrap());
            assert_eq!(p.value.to_string(), money(h["cents"].as_i64().unwrap()));
        }
        let change = history.last().unwrap()["cents"].as_i64().unwrap() - history[0]["cents"].as_i64().unwrap();
        assert_eq!(state.get_total_hint().to_string(), format!("+{} over {} months", money(change), history.len() - 1));
        assert!(
            state.get_chart_summary().starts_with(&format!("{} {}: {}", "Oct", "25", money(history[0]["cents"].as_i64().unwrap()))),
            "{}",
            state.get_chart_summary()
        );
        let ticks = texts(state.get_tick_texts());
        assert!(
            !ticks.is_empty()
                && ticks
                    .iter()
                    .all(|t| t.starts_with('€') && (t.ends_with('k') || t.ends_with('M') || t.chars().last().unwrap().is_ascii_digit())),
            "{ticks:?}"
        );
        assert_eq!(state.get_points().row_count(), 14, "history starts with the oldest transaction");

        // The groups and their accounts: everyday, savings, investments, debts, each with its total.
        let groups: Vec<AccountGroup> = state.get_groups().iter().collect();
        assert_eq!(groups.iter().map(|g| g.title.to_string()).collect::<Vec<_>>(), ["Everyday", "Savings", "Investments", "Debts"]);
        let brokerage = line(&state, "Brokerage");
        assert!(brokerage.action == "value" && brokerage.action_text == "Update value");
        assert!(
            brokerage.detail_before.contains("Investment") && brokerage.detail_before.contains("value from 31/10/2026"),
            "{}",
            brokerage.detail_before
        );
        assert!(brokerage.has_gain && brokerage.gain.starts_with('+') && brokerage.gain.contains('%'), "{}", brokerage.gain);
        let accounts = op["accounts"].as_array().unwrap();
        let source = accounts.iter().find(|a| a["name"] == "Brokerage").unwrap();
        assert_eq!(brokerage.value, money(source["valueCents"].as_i64().unwrap()));
        assert_eq!(brokerage.gain.split(' ').next().unwrap(), format!("+{}", money(source["gainCents"].as_i64().unwrap())));
        let savings = line(&state, "Savings");
        assert!(savings.action == "balance" && savings.action_text == "Check balance");
        let dollars = line(&state, "Dollar account");
        assert_eq!((dollars.value.to_string(), dollars.approx.to_string()), ("US$2.500,00".replace("US", ""), "No exchange rate".into()));
        assert_eq!(
            groups[0].total,
            money(
                accounts
                    .iter()
                    .filter(|a| ["current", "cash", "other"].contains(&a["kind"].as_str().unwrap()))
                    .map(|a| a["valueMainCents"].as_i64().unwrap_or(0))
                    .sum()
            )
        );
        assert_eq!(line(&state, "Visa card").value, money(-33_689));

        // The periods: a period that reaches back no further than a shorter one is switched off; picking one reads the summary again.
        let ranges: Vec<SegmentOption> = state.get_ranges().iter().collect();
        assert_eq!(ranges.iter().map(|r| r.label.to_string()).collect::<Vec<_>>(), ["1 year", "2 years", "5 years", "All"]);
        assert_eq!(state.get_range_index(), 1);
        assert_eq!(
            ranges.iter().map(|r| r.disabled).collect::<Vec<_>>(),
            [false, false, true, false],
            "14 months of history: 5 years shows no more than 2"
        );
        assert!(state.get_starts_at().starts_with("History starts in October 2025"), "24 months asked, 14 there are: the page says so");
        state.invoke_range_picked(0);
        hook::pump();
        assert_eq!(state.get_points().row_count(), 12);
        assert_eq!(state.get_range_index(), 0);
        assert_eq!(state.get_starts_at().to_string(), "", "a year is all there is to see");
        state.invoke_range_picked(3);
        hook::pump();
        assert_eq!(state.get_points().row_count(), 14);
        assert!(state.get_starts_at().starts_with("History starts in October 2025"), "{}", state.get_starts_at());
        state.invoke_range_picked(2);
        hook::pump();
        assert_eq!(state.get_range_index(), 1, "5 years shown as the 2 years it is the same as");
    });
}

#[test]
fn settle_and_months_between_are_the_renderer_s_rules() {
    crate::testkit::run(|| {
        assert_eq!(months_between("2025-10", "2026-11"), 13);
        assert_eq!(settle(60, Some(14)), 24);
        assert_eq!(settle(60, Some(6)), 12);
        assert_eq!(settle(24, Some(12)), 12);
        assert_eq!(settle(24, Some(24)), 24);
        assert_eq!(settle(24, Some(25)), 24);
        assert_eq!(settle(0, Some(3)), 0);
        assert_eq!(settle(60, None), 60);
    });
}

#[test]
fn numbers_are_written_the_way_the_person_set_them_up() {
    crate::testkit::run(|| {
        let fmt = Formats::default();
        assert_eq!(number(1234.5, 1, &fmt), "1.234,5");
        assert_eq!(number(-0.04, 1, &fmt), "0,0", "no sign for what rounds to zero");
        assert_eq!(number(-12.5, 0, &fmt), "−13");
        assert_eq!(compact(1_200_000_000, &fmt, "EUR"), "€12,0M");
        assert_eq!(compact(123_456_789, &fmt, "EUR"), "€1,2M");
        assert_eq!(compact(12_345_600, &fmt, "EUR"), "€123k");
        assert_eq!(compact(-5_000_000, &fmt, "EUR"), "€−50k");
        assert_eq!(compact(99_900, &fmt, "EUR"), "€999");
        let after = Formats { currency_position: "after-space".into(), ..Formats::default() };
        assert_eq!(compact(500_000, &after, "EUR"), "5.000 €");
        let code = Formats { currency_style: "code".into(), currency_position: "after-space".into(), ..Formats::default() };
        assert_eq!(symbol(&code, "EUR"), "€");
        let indian = Formats { grouping: "indian".into(), group: ",".into(), decimal: ".".into(), ..Formats::default() };
        assert_eq!(number(12_345_678.0, 0, &indian), "1,23,45,678");
    });
}

#[test]
fn a_value_of_an_investment_is_added_edited_and_deleted() {
    crate::testkit::run(|| {
        let h = harness();
        life(&h);
        h.open("accounts");
        let state = page(&h);
        let money = |c: i64| h.ctl.fmt.borrow().money(c, "EUR");
        let before = line(&state, "Brokerage");

        // Open: the dialog has today's date and what the account is worth now, and the values so far, newest first.
        state.invoke_value_clicked(3);
        hook::pump();
        assert_eq!(state.get_dialog(), "value");
        assert_eq!(state.get_value_title(), "Value of Brokerage");
        assert_eq!(state.get_value_amount_label(), "Value (EUR)");
        assert_eq!((state.get_value_date().as_str(), state.get_value_amount().as_str()), ("2026-11-14", "14.025,00"));
        let values: Vec<ValueLine> = state.get_values().iter().collect();
        assert_eq!(values.iter().map(|v| v.date.to_string()).collect::<Vec<_>>(), ["31/10/2026", "30/06/2026", "31/03/2026"]);
        assert_eq!((values[1].note.to_string(), values[1].amount.to_string()), ("Statement".into(), money(1_345_000)));

        // Add: a new value with a note (typed in the person's format); the list and the page follow.
        state.set_value_amount("15.000,50".into());
        state.set_value_note("  Year end ".into());
        state.set_value_date("2026-11-14".into());
        state.invoke_value_save();
        hook::pump();
        assert!(state.get_value_error().is_empty() && !state.get_value_busy());
        let values: Vec<ValueLine> = state.get_values().iter().collect();
        assert_eq!(values.len(), 4);
        assert_eq!(
            (values[0].date.to_string(), values[0].amount.to_string(), values[0].note.to_string()),
            ("14/11/2026".into(), money(1_500_050), "Year end".into())
        );
        let listed = h.call("valuations.list", json!({ "accountId": 3 }));
        assert_eq!(listed[0], json!({ "accountId": 3, "date": "2026-11-14", "valueCents": 1_500_050, "note": "Year end" }));
        assert_ne!(line(&state, "Brokerage").value, before.value);
        assert_eq!(line(&state, "Brokerage").value, money(1_500_050));
        assert!(line(&state, "Brokerage").detail_before.contains("value from 14/11/2026"));

        // Edit: the same day again replaces the value.
        state.set_value_amount("15.100".into());
        state.invoke_value_save();
        hook::pump();
        assert_eq!(state.get_values().row_count(), 4);
        assert_eq!(state.get_values().row_data(0).unwrap().amount.to_string(), money(1_510_000));
        assert_eq!(line(&state, "Brokerage").value, money(1_510_000));

        // A number that is not one is not sent.
        state.set_value_amount("12x".into());
        state.invoke_value_save();
        hook::pump();
        assert_eq!(state.get_value_error(), "Enter an amount like 150 or 150,00.");
        assert_eq!(h.call("valuations.list", json!({ "accountId": 3 })).as_array().unwrap().len(), 4);

        // Delete asks first; "no" leaves everything, "yes" removes the value.
        state.invoke_value_delete(0);
        assert!(state.get_delete_open());
        assert_eq!(state.get_delete_title(), "Delete this value?");
        assert!(
            state.get_delete_message().contains("Brokerage") && state.get_delete_message().contains("14/11/2026"),
            "{}",
            state.get_delete_message()
        );
        state.invoke_delete_cancelled();
        hook::pump();
        assert!(!state.get_delete_open() && state.get_dialog() == "value");
        assert_eq!(h.call("valuations.list", json!({ "accountId": 3 })).as_array().unwrap().len(), 4);
        state.invoke_value_delete(0);
        state.invoke_delete_confirmed();
        hook::pump();
        assert!(!state.get_delete_open() && state.get_dialog() == "value", "the dialog stays for the next one");
        assert_eq!(state.get_values().row_count(), 3);
        assert_eq!(h.call("valuations.list", json!({ "accountId": 3 })).as_array().unwrap().len(), 3);
        assert_eq!(line(&state, "Brokerage").value, before.value, "back to the value of 31/10/2026 and the payments since");
        state.invoke_dialog_close();
        assert_eq!(state.get_dialog(), "");
    });
}

#[test]
fn the_bank_balance_of_an_account_is_set_compared_and_deleted() {
    crate::testkit::run(|| {
        let h = harness();
        life(&h);
        h.open("accounts");
        let state = page(&h);
        let money = |c: i64| h.ctl.fmt.borrow().money(c, "EUR");

        state.invoke_balance_clicked(2);
        hook::pump();
        assert_eq!(state.get_dialog(), "balance");
        assert_eq!(state.get_balance_title(), "Bank balance · Savings");
        assert_eq!(state.get_balance_amount_label(), "Balance (EUR)");
        assert_eq!((state.get_balance_date().as_str(), state.get_balance_amount().as_str()), ("2026-11-14", ""));
        let balances: Vec<BalanceLine> = state.get_balances().iter().collect();
        assert_eq!(balances.len(), 3);
        assert_eq!(balances[0].date, "10/11/2026");
        assert_eq!((balances[0].status.to_string(), balances[0].status_ok), (format!("{} off", money(-4_970)), false));
        assert!(
            balances[0].verdict.contains("Finora expected")
                && balances[0].verdict.contains("since 31/10/2026")
                && balances[0].verdict.contains("Your bank has less"),
            "{}",
            balances[0].verdict
        );
        assert_eq!((balances[1].status.to_string(), balances[1].status_ok), ("matches".into(), true));
        assert_eq!(balances[2].status, "", "the first balance has nothing to compare with");

        // Set a balance that matches what Finora expects, and one that does not.
        let expected = h.call("balances.list", json!({ "accountId": 2 }))[0]["balanceCents"].as_i64().unwrap();
        assert_eq!(expected, 1_295_030);
        state.set_balance_amount("12.950,30".into());
        state.set_balance_date("2026-11-14".into());
        state.invoke_balance_save();
        hook::pump();
        assert!(state.get_balance_error().is_empty() && !state.get_balance_busy(), "{}", state.get_balance_error());
        assert_eq!(state.get_balance_result(), "Matches what Finora counted.");
        assert!(state.get_balance_result_ok());
        assert_eq!(state.get_balance_amount(), "", "the form is ready for the next one");
        assert_eq!(state.get_balances().row_count(), 4);
        state.set_balance_amount("13.500,00".into());
        state.set_balance_date("2026-11-14".into());
        state.invoke_balance_save();
        hook::pump();
        assert!(!state.get_balance_result_ok());
        assert_eq!(
            state.get_balance_result().to_string(),
            format!(
                "Finora expected {}: a difference of {}. Your bank has more: income may be missing, or a payment counted twice.",
                money(1_295_030),
                money(54_970)
            )
        );
        assert_eq!(state.get_balances().row_count(), 4, "the same day again replaces the balance");
        assert_eq!(line(&state, "Savings").value, money(1_350_000), "the account is counted from the balance of the bank");

        // The amount must be a number; the account's date cannot lie in the future.
        state.set_balance_amount("abc".into());
        state.invoke_balance_save();
        hook::pump();
        assert_eq!(state.get_balance_error(), "Enter an amount like 150 or 150,00.");
        state.set_balance_amount("1".into());
        state.set_balance_date("2027-01-01".into());
        state.invoke_balance_save();
        hook::pump();
        assert!(!state.get_balance_error().is_empty() && !state.get_balance_busy(), "{}", state.get_balance_error());
        assert_eq!(h.call("balances.list", json!({ "accountId": 2 })).as_array().unwrap().len(), 4);

        // Delete asks first.
        state.invoke_balance_delete(0);
        assert!(state.get_delete_open() && state.get_delete_title() == "Delete this balance?");
        state.invoke_delete_confirmed();
        hook::pump();
        assert_eq!(state.get_balances().row_count(), 3);
        assert_eq!(h.call("balances.list", json!({ "accountId": 2 })).as_array().unwrap().len(), 3);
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
        let h = harness_with(&theme, &lang);
        life(&h);
        h.open("accounts");
        kb_ui::shot::open(&h.window, &h.ui, 1440, 1700, 1.0);
        let state = page(&h);
        let out = |name: &str| std::path::PathBuf::from(&dir).join(format!("{name}-{theme}-{lang}.png"));
        let snap = |name: &str| {
            hook::pump();
            slint::platform::update_timers_and_animations();
            kb_ui::shot::write_png(&h.window, &out(name));
        };
        snap("accounts");
        state.invoke_value_clicked(3);
        snap("accounts-value");
        state.invoke_value_delete(1);
        snap("accounts-delete");
        state.invoke_delete_cancelled();
        state.invoke_dialog_close();
        state.invoke_balance_clicked(2);
        state.set_balance_amount("13.500,00".into());
        state.invoke_balance_save();
        snap("accounts-balance");
        state.invoke_dialog_close();
        state.invoke_edit(account_id(&h, "Visa card") as i32);
        snap("accounts-form");
    });
}

fn account_id(h: &Harness, name: &str) -> i64 {
    let list = h.call("accounts.list", json!({}));
    list.as_array().unwrap().iter().find(|a| a["name"] == name).unwrap()["id"].as_i64().unwrap()
}

fn view(kind: &str, archived: bool, value_cents: i64) -> AccountView {
    AccountView {
        id: 1,
        name: "A".into(),
        kind: kind.into(),
        bank: String::new(),
        iban: None,
        currency: "EUR".into(),
        archived,
        value_cents,
        value_main_cents: Some(value_cents),
        gain_cents: None,
        invested_cents: None,
        last_valuation: None,
        last_bank: None,
    }
}

#[test]
fn accounts_are_merged_by_id_grouped_and_archived_ones_stay_while_they_hold_money() {
    let list = json!([
        { "id": 2, "name": "Visa", "kind": "credit_card", "bank": "B", "iban": "", "currency": "EUR", "archived": false,
          "lastBankBalance": { "date": "2026-11-01", "balanceCents": -100, "differenceCents": 50 } },
        { "id": 7, "name": "Old", "kind": "savings", "currency": "USD", "archived": true }
    ]);
    let summary = json!({ "accounts": [
        { "id": 2, "valueCents": -33_689, "valueMainCents": -33_689 },
        { "id": 9, "valueCents": 5 }
    ] });
    let views = merge(&list, &summary);
    assert_eq!(views.iter().map(|a| a.id).collect::<Vec<_>>(), [2, 7], "the accounts of the list, once each");
    assert_eq!(
        (views[0].value_cents, views[0].iban.clone(), views[0].last_bank.clone()),
        (-33_689, None, Some(("2026-11-01".into(), Some(50))))
    );
    assert_eq!((views[1].value_cents, views[1].value_main_cents), (0, None), "the summary does not know it: worth nothing");

    assert_eq!(group_of("loan"), Group::Debts);
    assert_eq!(group_of("credit_card"), Group::Debts);
    assert_eq!(group_of("investment"), Group::Investments);
    assert_eq!(group_of("savings"), Group::Savings);
    assert_eq!([group_of("current"), group_of("cash"), group_of("other")], [Group::Everyday; 3]);
    assert!(stays_in_group(&view("savings", true, 100)));
    assert!(!stays_in_group(&view("savings", true, 0)));
    assert!(stays_in_group(&view("savings", false, 0)));
}

#[test]
fn edit_opens_the_form_restore_brings_an_account_back_and_the_name_shows_its_transactions() {
    crate::testkit::run(|| {
        let h = harness();
        life(&h);
        let (savings, visa) = (account_id(&h, "Savings"), account_id(&h, "Visa card"));
        h.open("accounts");
        let state = page(&h);
        let form = h.ui.global::<crate::AccountFormState>();

        // Edit: the shared form opens on that account; saving it shows on the page once the data is read again.
        state.invoke_edit(savings as i32);
        hook::pump();
        assert!(form.get_dialog_open() && !form.get_is_new() && form.get_name() == "Savings");
        form.set_name("Rainy day".into());
        form.invoke_form_edited();
        form.invoke_save();
        hook::pump();
        crate::pages::on_data_changed(&h.ctl, &h.ui);
        hook::pump();
        assert_eq!(line(&state, "Rainy day").id as i64, savings);

        // An archived account without money goes to the archived list; Restore brings it back.
        h.call("accounts.update", json!({ "id": visa, "archived": true }));
        h.call(
            "transactions.create",
            json!({ "accountId": visa, "bookingDate": "2026-11-01", "amountCents": 33_689, "description": "Payment" }),
        );
        crate::pages::on_data_changed(&h.ctl, &h.ui);
        hook::pump();
        let archived: Vec<AccountLine> = state.get_archived().iter().collect();
        assert_eq!(archived.len(), 1, "the Visa card is paid off");
        assert_eq!((archived[0].name.as_str(), archived[0].action.as_str()), ("Visa card", ""));
        assert_eq!(state.get_archived_title(), "Archived accounts (1)");
        state.invoke_restore(visa as i32);
        hook::pump();
        assert_eq!(state.get_archived().row_count(), 0);
        assert!(!line(&state, "Visa card").archived);

        // The name: the Transactions page opens with that account only.
        state.invoke_show_transactions(savings as i32);
        hook::pump();
        assert_eq!(h.ui.global::<crate::ShellState>().get_page(), "transactions");
        let tx = h.ui.global::<crate::TransactionsState>();
        assert_eq!(tx.get_rows().row_count(), 0, "the savings account has no transactions");
        assert!(tx.get_filter_active());
    });
}

fn draw(h: &Harness) {
    kb_ui::shot::open(&h.window, &h.ui, 1440, 1200, 1.0);
    hook::pump();
    for _ in 0..3 {
        drop(kb_ui::shot::pixels(&h.window));
    }
}

#[test]
fn a_focus_request_goes_to_a_row_that_is_there_else_to_the_toggle_else_to_add() {
    let (active, gone) = (view("savings", false, 0), view("savings", true, 0));
    let views = [AccountView { id: 1, ..active.clone() }, AccountView { id: 2, ..gone.clone() }];
    assert_eq!(settle_focus("edit:1", &views, false), "edit:1");
    assert_eq!(settle_focus("edit:2", &views, false), "toggle", "the archived list is closed");
    assert_eq!(settle_focus("edit:2", &views, true), "edit:2");
    assert_eq!(settle_focus("edit:9", &views[..1], false), "add", "nothing archived: no toggle either");
    assert_eq!(settle_focus("add", &views, false), "add");
}

#[test]
fn closing_the_form_gives_the_focus_back_to_the_button_that_opened_it() {
    crate::testkit::run(|| {
        let h = harness();
        life(&h);
        let spare = h.call("accounts.create", json!({ "name": "Spare", "kind": "savings", "currency": "EUR" }))["id"].as_i64().unwrap();
        h.open("accounts");
        draw(&h);
        let state = page(&h);
        let form = h.ui.global::<crate::AccountFormState>();

        // Add account, then Cancel: the focus is on Add account again.
        state.set_opener("add".into());
        state.invoke_add();
        hook::pump();
        draw(&h);
        assert!(form.get_dialog_open());
        form.invoke_cancel();
        hook::pump();
        draw(&h);
        assert_eq!(state.get_focused(), "add");

        // Edit, then Cancel: on the Edit button of that row.
        state.set_opener(format!("edit:{spare}").into());
        state.invoke_edit(spare as i32);
        hook::pump();
        draw(&h);
        form.invoke_cancel();
        hook::pump();
        draw(&h);
        assert_eq!(state.get_focused(), format!("edit:{spare}"));

        // Archive from the form: the row is gone from the list (it holds nothing), the focus is on the archived toggle.
        state.set_opener(format!("edit:{spare}").into());
        state.invoke_edit(spare as i32);
        hook::pump();
        draw(&h);
        form.invoke_archive();
        hook::pump();
        crate::pages::on_data_changed(&h.ctl, &h.ui);
        hook::pump();
        draw(&h);
        assert!(!form.get_dialog_open());
        assert_eq!(state.get_focused(), "toggle");

        // A dialog that is open keeps the focus it has: the request is dropped.
        state.set_dialog("value".into());
        state.set_focus_request("add".into());
        draw(&h);
        assert_eq!(state.get_focus_request(), "");
        assert_ne!(state.get_focused(), "add");
    });
}

#[test]
fn restoring_puts_the_focus_on_the_restored_row() {
    crate::testkit::run(|| {
        let h = harness();
        life(&h);
        let visa = account_id(&h, "Visa card");
        h.call("accounts.update", json!({ "id": visa, "archived": true }));
        h.open("accounts");
        draw(&h);
        let state = page(&h);
        state.invoke_restore(visa as i32);
        hook::pump();
        draw(&h);
        assert_eq!(state.get_focused(), format!("edit:{visa}"));
    });
}

#[test]
fn cancelling_the_archive_question_returns_to_the_archive_button() {
    crate::testkit::run(|| {
        let h = harness();
        h.open("accounts");
        draw(&h);
        let state = page(&h);
        let form = h.ui.global::<crate::AccountFormState>();
        state.invoke_edit(2);
        hook::pump();
        draw(&h);
        form.set_name("Changed".into());
        form.invoke_form_edited();
        form.invoke_archive();
        hook::pump();
        draw(&h);
        assert!(form.get_archive_ask_open());
        assert!(!form.get_archive_focused());
        // Cancel in the question closes it.
        form.set_archive_ask_open(false);
        draw(&h);
        assert!(form.get_archive_focused());
    });
}

#[test]
fn account_numbers_are_masked_while_numbers_are_hidden() {
    crate::testkit::run(|| {
        let h = harness();
        h.call("settings.update", json!({ "hideAccountNumbers": true }));
        h.open("accounts");
        let state = page(&h);
        assert!(state.get_hide_numbers());
        let everyday = line(&state, "Everyday account");
        assert!(everyday.has_iban);
        assert_eq!(everyday.iban_hidden, "BE…7034");
        assert_eq!(everyday.iban_shown, "BE68 5390 0754 7034");
        assert!(everyday.eye_label.contains("Everyday account"));
        // The buttons are named for the account, and start with their visible text.
        assert_eq!(everyday.edit_label, "Edit Everyday account");
        assert_eq!(everyday.action_label, "Check balance of Everyday account");
        assert!(everyday.detail_before.ends_with(" · "), "{}", everyday.detail_before);
    });
}

#[test]
fn without_accounts_the_page_has_no_figures_to_show() {
    crate::testkit::run(|| {
        let dir = tempfile::tempdir().unwrap();
        let service: Arc<dyn AppService> = Arc::new(
            CoreService::scenario(
                dir.path().join("data"),
                1_794_650_400_000,
                Arc::new(kb_service::FakeDesktop::new(vec![])),
                Arc::new(kb_service::NoHttp),
            )
            .expect("service"),
        );
        let h = Harness::new(service, "light", "en");
        h.open("accounts");
        let state = page(&h);
        assert!(state.get_loaded() && state.get_no_accounts());
        assert_eq!(state.get_groups().row_count() + state.get_archived().row_count(), 0);
    });
}

#[test]
fn account_numbers_stay_hidden_when_the_settings_cannot_be_read() {
    crate::testkit::run(|| {
        let h = harness();
        h.open("accounts");
        let form = h.ui.global::<crate::AccountFormState>();
        form.set_hide_numbers(false);
        h.ctl.begin_account_form(FormRequest { account: None, intro: None, then: None }, &Value::Null);
        assert!(form.get_hide_numbers());
    });
}
