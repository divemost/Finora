//! The Overview of a book with no data yet ("Get started", spec C): shown instead of the Overview while no account holds a
//! transaction or a checked bank balance (archived accounts count). Import is the main road; with no active account the main card
//! first asks for one (the shared account form), then offers "Choose file…". Adding by hand and restoring a backup are the two
//! other cards. It only opens what already exists (the Import page, the transaction dialog, the restore dialog, the assistant
//! panel) and never calls an operation of its own.
use crate::app::{s, with, Ctl};
use crate::pages::accounts::form::{FormRequest, Then};
use crate::pages::transactions::{open_with, Intent};
use crate::view::{OverviewData, Res};
use crate::{App, AssistantPanelState, Ov, ShellState, StartState};
use serde_json::Value;
use slint::ComponentHandle;
use std::cell::RefCell;
use std::rc::Rc;

/// What the Overview shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screen {
    Start,
    Overview,
}

/// Whether no account holds a transaction or a checked bank balance (archived accounts count). `Err` is not empty: what could not be
/// read is not told to be nothing.
pub(crate) fn book_is_empty(accounts: &Res) -> bool {
    let Some(list) = accounts.as_ref().ok().and_then(Value::as_array) else { return false };
    !list.iter().any(|a| a["transactionCount"].as_i64().unwrap_or(0) > 0 || !a["lastBankBalance"].is_null())
}

/// Get started when the accounts are known and none holds data: a transaction, a checked bank balance, or an investment value
/// (`lastValuation` of `networth.summary`). The normal Overview when there is data, and when something could not be read.
pub(crate) fn screen(accounts: &Res, networth: &Res) -> Screen {
    let Ok(summary) = networth else { return Screen::Overview };
    let valued = summary["accounts"].as_array().is_some_and(|l| l.iter().any(|a| !a["lastValuation"].is_null()));
    if book_is_empty(accounts) && !valued {
        Screen::Start
    } else {
        Screen::Overview
    }
}

#[derive(Default)]
struct State {
    /// The accounts that can take a transaction, in the order of `accounts.list`.
    active: Vec<i64>,
    /// The account that was just added from here (id and name): step 2 of 2 says so.
    added: Option<(i64, String)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    STATE.with(|st| *st.borrow_mut() = State::default());
    let st = ui.global::<StartState>();
    st.on_import_clicked(|| {
        with(|c| {
            if let Some((id, _)) = STATE.with(|st| st.borrow().added.clone()) {
                crate::pages::import::select_account(id);
            }
            c.go("import");
        })
    });
    st.on_add_account_clicked(|| with(|c| c.add_first_account(None)));
    st.on_manual_clicked(|| {
        with(|c| match STATE.with(|st| st.borrow().active.first().copied()) {
            Some(id) => open_with(c, Intent::NewIn(id)),
            None => c.add_first_account(Some(Intent::NewIn)),
        })
    });
    st.on_restore_clicked(|| with(|c| c.open_import(&c.cat.t("overview.start.restoreTitle"))));
    st.on_assistant_clicked(|| {
        with(|c| {
            if let Some(ui) = c.ui.upgrade() {
                ui.global::<ShellState>().set_assistant_open(true);
                ui.global::<AssistantPanelState>().set_focus_request(true);
            }
        })
    });
}

/// Called with every Overview that is shown: decides between Get started and the Overview, and fills the Get started texts.
pub(crate) fn apply(ctl: &Ctl, ui: &App, data: &OverviewData) {
    let state = ui.global::<StartState>();
    let start = screen(&data.accounts, &data.networth) == Screen::Start;
    state.set_visible(start);
    if !start {
        state.set_focus_import(false);
        STATE.with(|st| st.borrow_mut().added = None);
        return;
    }
    let active: Vec<i64> = data
        .accounts
        .as_ref()
        .ok()
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|a| a["archived"] != true)
        .filter_map(|a| a["id"].as_i64())
        .collect();
    STATE.with(|st| st.borrow_mut().active = active.clone());
    state.set_needs_account(active.is_empty());
    render_step(ctl, ui, active.is_empty());
    state.set_privacy(s(privacy(ctl, data)));
    let enabled = data.settings.as_ref().ok().and_then(|v| v["assistantEnabled"].as_bool()).unwrap_or(true);
    state.set_assistant_visible(enabled);
}

/// The line above the main card: step 1 while an account is missing, step 2 right after one was added here.
fn render_step(ctl: &Ctl, ui: &App, needs_account: bool) {
    let added = STATE.with(|st| st.borrow().added.clone());
    let text = match (needs_account, added) {
        (true, _) => ctl.cat.t("overview.start.accountStep"),
        (false, Some((_, name))) => {
            format!("{} · ✓ {}", ctl.cat.t("overview.start.importStep"), ctl.cat.tv("overview.start.accountAdded", &[("name", &name)]))
        }
        (false, None) => String::new(),
    };
    ui.global::<StartState>().set_step_text(s(text));
}

/// Everything stays here, unless a cloud assistant is set up and on: then its company is named.
fn privacy(ctl: &Ctl, data: &OverviewData) -> String {
    let enabled = data.settings.as_ref().ok().and_then(|v| v["assistantEnabled"].as_bool()).unwrap_or(true);
    let status = data.assistant.as_ref().ok().filter(|a| enabled && a["configured"].as_bool().unwrap_or(false));
    match status {
        Some(a) if !a["company"].is_null() => {
            ctl.cat.tv("overview.start.privacyCloud", &[("aiCompany", a["company"].as_str().unwrap_or_default())])
        }
        Some(a) => ctl.cat.tv("assistant.privacyLocal", &[("ai", a["providerName"].as_str().unwrap_or("Claude"))]),
        None => ctl.cat.t("overview.start.privacy"),
    }
}

/// The year and month of an ISO date (`2026-11-03`).
pub(crate) fn month_of(date: &str) -> Option<(i32, u32)> {
    let (year, rest) = date.split_once('-')?;
    let month = rest.get(..2)?.parse::<u32>().ok().filter(|m| (1..=12).contains(m))?;
    Some((year.parse().ok()?, month))
}

impl Ctl {
    /// The Overview of `month` (the one shown when `None`).
    pub(crate) fn show_month(self: &Rc<Self>, month: Option<(i32, u32)>) {
        self.reload(month);
        self.go("overview");
    }

    /// Whether the one-time tip on the Overview is on (`false`) or done with (`true`). It is kept per computer, in `prefs.json`.
    pub(crate) fn first_tip(self: &Rc<Self>, done: bool) {
        self.cache_pref("firstTipDone", Value::Bool(done));
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<Ov>().set_first_tip_visible(!done);
        }
        // A reload that was already on its way may have read the old value: this one replaces it.
        self.reload(None);
    }

    /// The first transaction of a book was added by hand: the tip is on, and a toast offers the month it is in.
    pub(crate) fn ready_toast(self: &Rc<Self>, date: &str) {
        self.first_tip(false);
        let month = month_of(date);
        self.action_toast("success", self.cat.t("overview.start.readyToast"), self.cat.t("overview.start.show"), move |c| {
            c.show_month(month)
        });
    }

    /// The account form with its intro; the new account is remembered for step 2, and `then` (a new transaction in it) follows.
    fn add_first_account(&self, then_in: Option<fn(i64) -> Intent>) {
        let then: Then = Box::new(move |ctl, ui, account| {
            let Some(id) = account["id"].as_i64() else { return };
            let name = account["name"].as_str().unwrap_or_default().to_owned();
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                st.added = Some((id, name));
                st.active.push(id);
            });
            ui.global::<StartState>().set_needs_account(false);
            ui.global::<StartState>().set_focus_import(true);
            render_step(ctl, ui, false);
            if let Some(intent) = then_in {
                open_with(ctl, intent(id));
            }
        });
        self.open_account_form(FormRequest { account: None, intro: Some(self.cat.t("accounts.firstHint")), then: Some(then) });
    }
}

#[cfg(test)]
mod tests;
