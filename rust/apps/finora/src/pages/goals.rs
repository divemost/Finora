//! Goals (`Goals.tsx`): the savings goals as cards with their progress, and the dialog to add, edit and delete one
//! (`goals.*`, `accounts.list`, `settings.get`).
//!
//! Intentional differences from `Goals.tsx`:
//! - Deleting asks in a dialog of the app (the renderer uses `window.confirm`) and there is no Undo: the core has no operation that
//!   restores a deleted goal.
//! - The amounts are typed in an amount field that writes them in the person's Formats when it loses focus.
//! - The card is one button with a name that says what it opens ("Summer trip, Edit goal"); the meter is named with the progress.
//! - A goal that follows an account that is archived since keeps that account in the list of its dialog.
use crate::app::{s, Ctl};
use crate::format::Formats;
use crate::view::Res;
use crate::{App, GoalCard, GoalsState, Rules};
use kb_ui::amount::{format_amount, parse_amount, AmountFormat};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel, Weak};
use std::cell::RefCell;
use std::rc::Rc;

#[cfg(test)]
mod tests;

/// One goal of `goals.list`.
#[derive(Debug, Clone, PartialEq)]
struct Goal {
    id: i64,
    name: String,
    target: i64,
    date: Option<String>,
    account_id: Option<i64>,
    account_name: Option<String>,
    saved: Option<i64>,
    current: i64,
    remaining: i64,
    reached: bool,
    per_month: Option<i64>,
    overdue: bool,
    archived: bool,
}

impl Goal {
    fn parse(v: &Value) -> Option<Self> {
        Some(Self {
            id: v["id"].as_i64()?,
            name: v["name"].as_str()?.into(),
            target: v["targetCents"].as_i64()?,
            date: v["targetDate"].as_str().map(str::to_owned),
            account_id: v["accountId"].as_i64(),
            account_name: v["accountName"].as_str().map(str::to_owned),
            saved: v["savedCents"].as_i64(),
            current: v["currentCents"].as_i64().unwrap_or(0),
            remaining: v["remainingCents"].as_i64().unwrap_or(0),
            reached: v["reached"] == true,
            per_month: v["perMonthCents"].as_i64(),
            overdue: v["overdue"] == true,
            archived: v["archived"] == true,
        })
    }
}

/// The goal dialog while it is open: which goal (none: a new one) and the accounts of its list (their ids, after "by hand").
#[derive(Default)]
struct Dialog {
    goal: Option<i64>,
    accounts: Vec<i64>,
}

#[derive(Default)]
struct St {
    goals: Vec<Goal>,
    main: String,
    dialog: Dialog,
}

struct Page {
    ui: Weak<App>,
    ctl: std::rc::Weak<Ctl>,
    st: RefCell<St>,
}

thread_local! {
    static PAGE: RefCell<Option<Rc<Page>>> = const { RefCell::new(None) };
}

fn with_page(f: impl FnOnce(&Rc<Page>)) {
    if let Some(p) = PAGE.with(|p| p.borrow().clone()) {
        f(&p);
    }
}

pub fn wire(ctl: &Rc<Ctl>, ui: &App) {
    let page = Rc::new(Page { ui: ui.as_weak(), ctl: Rc::downgrade(ctl), st: RefCell::new(St { main: "EUR".into(), ..St::default() }) });
    PAGE.with(|p| *p.borrow_mut() = Some(page));
    let g = ui.global::<GoalsState>();
    g.on_add_clicked(|| with_page(|p| p.open_dialog(None)));
    g.on_edit_clicked(|i| {
        with_page(|p| {
            let id = p.st.borrow().goals.iter().filter(|g| !g.archived).nth(i as usize).map(|g| g.id);
            p.open_dialog(id);
        })
    });
    g.on_target_ok(|text| {
        let mut ok = false;
        with_page(|p| ok = parse_amount(&text, &p.amount_format()).is_some_and(|c| c > 0));
        ok
    });
    g.on_saved_ok(|text| {
        let mut ok = false;
        with_page(|p| ok = text.is_empty() || parse_amount(&text, &p.amount_format()).is_some_and(|c| c >= 0));
        ok
    });
    g.on_edit_save(|name, target, date, account, saved| with_page(|p| p.save(&name, &target, &date, account as usize, &saved)));
    g.on_edit_close(|| with_page(|p| p.close_dialog()));
    g.on_edit_delete(|| with_page(|p| p.ask_delete()));
    g.on_delete_cancelled(|| {
        with_page(|p| {
            if let Some(ui) = p.ui.upgrade() {
                ui.global::<GoalsState>().set_delete_open(false);
            }
        })
    });
    g.on_delete_confirmed(|| with_page(|p| p.delete()));
}

/// The page is opened: the amount format of the fields, then the settings and the goals.
pub fn show(ctl: &Ctl, ui: &App) {
    {
        let f = ctl.fmt.borrow();
        let rules = ui.global::<Rules>();
        rules.set_amount_decimal(s(&f.decimal));
        rules.set_amount_group(s(&f.group));
        rules.set_date_pattern(s(&f.date));
    }
    let state = ui.global::<GoalsState>();
    state.set_loaded(false);
    state.set_edit_open(false);
    state.set_delete_open(false);
    let today = ctl.cfg.today;
    state.set_example_date(s(format!("{:04}-{:02}-01", today.0, today.1)));
    with_page(|p| p.load());
}

pub fn on_data_changed(_ctl: &Rc<Ctl>, ui: &App) {
    if ui.global::<crate::ShellState>().get_page() == "goals" {
        with_page(|p| p.load());
    }
}

impl Page {
    fn ctl(&self) -> Option<Rc<Ctl>> {
        self.ctl.upgrade()
    }

    /// Runs an operation in the background and hands its answer to `then` on the UI thread.
    fn op(&self, op: &'static str, input: Value, then: impl FnOnce(&Rc<Page>, Res) + Send + 'static) {
        if let Some(ctl) = self.ctl() {
            // The tests have no event loop: their answers come back through a queue the test empties.
            #[cfg(test)]
            if crate::testkit::hook::active() {
                crate::testkit::hook::run(ctl.service.clone(), op, input, Box::new(move |res| with_page(|p| then(p, res))));
                return;
            }
            ctl.run(op, input, move |_, _, res| with_page(|p| then(p, res)));
        }
    }

    fn toast_error(&self, e: &kb_service::AppError) {
        if let Some(ctl) = self.ctl() {
            ctl.toast("error", ctl.error_shown(e));
        }
    }

    fn formats(&self) -> Formats {
        self.ctl().map(|c| c.fmt.borrow().clone()).unwrap_or_default()
    }

    fn amount_format(&self) -> AmountFormat {
        let f = self.formats();
        AmountFormat::from_strs(&f.decimal, &f.group)
    }

    /// The main currency, then the goals.
    fn load(self: &Rc<Self>) {
        self.op("settings.get", json!({}), |p, res| {
            if let Ok(v) = res {
                p.st.borrow_mut().main = v["currency"].as_str().unwrap_or("EUR").into();
            }
            p.op("goals.list", json!({}), |p, res| p.listed(res));
        });
    }

    /// The answer of an operation that returns the goals.
    fn listed(&self, res: Res) {
        match res {
            Ok(v) => {
                self.st.borrow_mut().goals = v.as_array().into_iter().flatten().filter_map(Goal::parse).collect();
                self.show_cards();
            }
            Err(e) => self.toast_error(&e),
        }
    }

    fn show_cards(&self) {
        let (Some(ui), Some(ctl)) = (self.upgrade_ui(), self.ctl()) else { return };
        let (fmt, st) = (self.formats(), self.st.borrow());
        let money = |c: i64| fmt.money(c, &st.main);
        let cards: Vec<GoalCard> = st
            .goals
            .iter()
            .filter(|g| !g.archived)
            .map(|g| {
                let pct = ((g.current as f64 / g.target as f64) * 100.0).round().min(100.0) as i64;
                let saved = ctl.cat.tv("goals.saved", &[("saved", &money(g.current)), ("pct", &pct.to_string())]);
                let when = g.date.as_deref().map(|d| fmt.date(d)).unwrap_or_default();
                let mut detail = if g.reached {
                    ctl.cat.t("goals.reached")
                } else if g.overdue {
                    ctl.cat.tv("goals.overdue", &[("date", &when), ("left", &money(g.remaining))])
                } else if let Some(per_month) = g.per_month {
                    ctl.cat.tv("goals.perMonth", &[("amount", &money(per_month)), ("date", &when)])
                } else {
                    ctl.cat.tv("goals.left", &[("left", &money(g.remaining))])
                };
                if let Some(account) = &g.account_name {
                    detail = format!("{detail} · {}", ctl.cat.tv("goals.tracks", &[("account", account)]));
                }
                GoalCard {
                    name: s(&g.name),
                    target: s(money(g.target)),
                    value: g.current as f32,
                    limit: g.target as f32,
                    meter_label: s(format!("{}: {saved}", g.name)),
                    saved_text: s(saved),
                    detail: s(detail),
                    action_label: s(format!("{}, {}", g.name, ctl.cat.t("goals.edit"))),
                }
            })
            .collect();
        let state = ui.global::<GoalsState>();
        state.set_cards(ModelRc::new(VecModel::from(cards)));
        state.set_loaded(true);
    }

    fn upgrade_ui(&self) -> Option<App> {
        self.ui.upgrade()
    }

    /// Opens the dialog for the goal `id` (`None`: a new one) once the accounts are known.
    fn open_dialog(self: &Rc<Self>, id: Option<i64>) {
        self.op("accounts.list", json!({}), move |p, res| {
            let accounts = match res {
                Ok(v) => v,
                Err(e) => return p.toast_error(&e),
            };
            let (Some(ui), Some(ctl)) = (p.upgrade_ui(), p.ctl()) else { return };
            let goal = id.and_then(|id| p.st.borrow().goals.iter().find(|g| g.id == id).cloned());
            let followed = goal.as_ref().and_then(|g| g.account_id);
            let listed: Vec<(i64, String)> = accounts
                .as_array()
                .into_iter()
                .flatten()
                .filter(|a| a["archived"] != true || a["id"].as_i64() == followed)
                .filter_map(|a| Some((a["id"].as_i64()?, a["name"].as_str()?.to_owned())))
                .collect();
            let fmt = p.amount_format();
            let state = ui.global::<GoalsState>();
            let mut names = vec![ctl.cat.t("goals.byHand")];
            names.extend(listed.iter().map(|(_, n)| ctl.cat.tv("goals.balanceOf", &[("account", n)])));
            state.set_edit_accounts(ModelRc::new(VecModel::from(names.into_iter().map(SharedString::from).collect::<Vec<_>>())));
            state.set_edit_new(goal.is_none());
            state.set_edit_title(s(ctl.cat.t(if goal.is_none() { "goals.add" } else { "goals.edit" })));
            state.set_edit_name(s(goal.as_ref().map(|g| g.name.clone()).unwrap_or_default()));
            state.set_edit_target(s(goal.as_ref().map(|g| format_amount(g.target, &fmt)).unwrap_or_default()));
            state.set_edit_date(s(goal.as_ref().and_then(|g| g.date.clone()).unwrap_or_default()));
            state.set_edit_account(followed.and_then(|f| listed.iter().position(|(id, _)| *id == f)).map_or(0, |i| i as i32 + 1));
            state.set_edit_saved(s(goal
                .as_ref()
                .and_then(|g| g.saved)
                .filter(|c| *c != 0)
                .map(|c| format_amount(c, &fmt))
                .unwrap_or_default()));
            state.set_edit_busy(false);
            state.set_edit_open(true);
            p.st.borrow_mut().dialog = Dialog { goal: goal.map(|g| g.id), accounts: listed.into_iter().map(|(id, _)| id).collect() };
        });
    }

    fn close_dialog(&self) {
        if let Some(ui) = self.upgrade_ui() {
            let state = ui.global::<GoalsState>();
            state.set_edit_open(false);
            state.set_delete_open(false);
        }
        self.st.borrow_mut().dialog = Dialog::default();
    }

    /// Create or update: a goal that follows an account has no amount of its own (`savedCents` null).
    fn save(self: &Rc<Self>, name: &str, target: &str, date: &str, account: usize, saved: &str) {
        let fmt = self.amount_format();
        let Some(target) = parse_amount(target, &fmt).filter(|c| *c > 0) else { return };
        let account_id = account.checked_sub(1).and_then(|i| self.st.borrow().dialog.accounts.get(i).copied());
        let saved = if account_id.is_some() {
            None
        } else if saved.is_empty() {
            Some(0)
        } else {
            match parse_amount(saved, &fmt).filter(|c| *c >= 0) {
                Some(c) => Some(c),
                None => return,
            }
        };
        let mut input = json!({
            "name": name,
            "targetCents": target,
            "targetDate": (!date.is_empty()).then_some(date),
            "accountId": account_id,
            "savedCents": saved,
        });
        let id = self.st.borrow().dialog.goal;
        if let Some(id) = id {
            input["id"] = json!(id);
        }
        if let Some(ui) = self.upgrade_ui() {
            ui.global::<GoalsState>().set_edit_busy(true);
        }
        self.op(if id.is_some() { "goals.update" } else { "goals.create" }, input, |p, res| match res {
            Ok(v) => {
                p.listed(Ok(v));
                p.close_dialog();
            }
            Err(e) => {
                if let Some(ui) = p.upgrade_ui() {
                    ui.global::<GoalsState>().set_edit_busy(false);
                }
                p.toast_error(&e);
            }
        });
    }

    fn ask_delete(&self) {
        let (Some(ui), Some(ctl)) = (self.upgrade_ui(), self.ctl()) else { return };
        let st = self.st.borrow();
        let Some(goal) = st.dialog.goal.and_then(|id| st.goals.iter().find(|g| g.id == id)) else { return };
        let state = ui.global::<GoalsState>();
        state.set_delete_message(s(ctl.cat.tv("goals.deleteConfirm", &[("name", &goal.name)])));
        state.set_delete_open(true);
    }

    fn delete(self: &Rc<Self>) {
        let Some(id) = self.st.borrow().dialog.goal else { return };
        self.op("goals.delete", json!({ "id": id }), |p, res| match res {
            Ok(v) => {
                p.listed(Ok(v));
                p.close_dialog();
            }
            Err(e) => {
                if let Some(ui) = p.upgrade_ui() {
                    ui.global::<GoalsState>().set_delete_open(false);
                }
                p.toast_error(&e);
            }
        });
    }
}
