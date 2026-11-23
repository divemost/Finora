//! The rules dialog: the list in the order that decides (move up and down, edit, delete) and the form that creates or edits one,
//! with what the rule reaches shown while it is typed.
use super::categories::{Category, KINDS};
use super::{strings, with_page, Page};
use crate::app::s;
use crate::{App, BudgetsState, RuleItem};
use kb_i18n::Catalog;
use kb_rules::iban::shown_account;
use kb_rules::mask::mask_numbers;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, TimerMode, VecModel};
use std::rc::Rc;
use std::time::Duration;

/// The "appears in" list and the "how it matches" list, in their order.
const FIELDS: [&str; 4] = ["counterparty", "description", "any", "iban"];
const MATCHES: [&str; 3] = ["contains", "word", "starts"];
/// The text of a rule is at least this long (`rules.create`), so a preview of less is not asked for.
const MIN_PATTERN: usize = 2;

#[derive(Debug, Clone)]
pub(crate) struct Rule {
    pub id: i64,
    pub field: String,
    pub match_kind: String,
    pub pattern: String,
    pub category_id: i64,
    pub category_name: String,
}

fn parse(v: &Value) -> Vec<Rule> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| {
            Some(Rule {
                id: r["id"].as_i64()?,
                field: r["field"].as_str()?.into(),
                match_kind: r["match"].as_str().unwrap_or("contains").into(),
                pattern: r["pattern"].as_str()?.into(),
                category_id: r["categoryId"].as_i64()?,
                category_name: r["categoryName"].as_str().unwrap_or_default().into(),
            })
        })
        .collect()
}

/// The form being filled in.
#[derive(Default)]
pub(crate) struct Form {
    /// `None`: a new rule.
    pub editing: Option<i64>,
    /// The ids behind the "put it in" list.
    pub cats: Vec<i64>,
    /// Numbers the previews, so that an answer that comes late is dropped.
    pub token: u64,
}

pub(super) fn wire(ui: &App) {
    let b = ui.global::<BudgetsState>();
    b.on_rule_new(|| with_page(|p| p.open_form(None)));
    b.on_rule_edit(|i| {
        with_page(|p| {
            let rule = p.st.borrow().rules.get(i as usize).cloned();
            if rule.is_some() {
                p.open_form(rule);
            }
        })
    });
    b.on_rule_move(|i, by| with_page(|p| p.move_rule(i as usize, by)));
    b.on_rule_delete(|i| with_page(|p| p.ask_delete(i as usize)));
    b.on_rule_delete_confirmed(|| with_page(|p| p.delete_rule()));
    b.on_rules_back(|| {
        with_page(|p| {
            p.st.borrow_mut().delete_rule = None;
            p.set_dialog("rules");
        })
    });
    b.on_rule_changed(|pattern, field, kind, category| {
        with_page(|p| {
            let (pattern, weak) = (pattern.to_string(), Rc::downgrade(p));
            p.debounce.start(TimerMode::SingleShot, Duration::from_millis(250), move || {
                if let Some(p) = weak.upgrade() {
                    p.preview(&pattern, field as usize, kind as usize, category as usize);
                }
            });
        })
    });
    b.on_rule_save(|pattern, field, kind, category, apply| {
        with_page(|p| p.save_rule(&pattern, field as usize, kind as usize, category as usize, apply))
    });
}

/// "Counterparty contains" (an account number: "Account number (IBAN) is").
fn when(cat: &Catalog, r: &Rule) -> String {
    let how = if r.field == "iban" { cat.t("budgets.match.is") } else { cat.t(&format!("budgets.match.{}", r.match_kind)) };
    format!("{} {how}", cat.t(&format!("budgets.field.{}", r.field)))
}

/// The text of a rule as it is shown: `reveal` is the real text, else the numbers in it are masked.
fn pattern_text(r: &Rule, reveal: bool) -> String {
    match (r.field == "iban", reveal) {
        (true, reveal) => shown_account(&r.pattern, reveal),
        (false, true) => r.pattern.clone(),
        (false, false) => mask_numbers(&r.pattern),
    }
}

/// The whole rule in one sentence, with its numbers masked (the name of its buttons and of the question before it is deleted).
fn summary(cat: &Catalog, r: &Rule) -> String {
    format!("{} “{}” → {}", when(cat, r), pattern_text(r, false), r.category_name)
}

impl Page {
    /// Reads the rules; `then` runs when they are in.
    pub(super) fn load_rules(self: &Rc<Self>, then: impl FnOnce(&Rc<Page>) + Send + 'static) {
        self.op("rules.list", json!({}), move |p, res| match res {
            Ok(v) => {
                p.st.borrow_mut().rules = parse(&v);
                p.show_rules();
                then(p);
            }
            Err(e) => p.toast_error(&e),
        });
    }

    pub(super) fn open_rules(self: &Rc<Self>) {
        self.load_rules(|p| p.set_dialog("rules"));
    }

    pub(super) fn show_rules(&self) {
        let (Some(ui), Some(cat)) = (self.ui.upgrade(), self.cat()) else { return };
        let st = self.st.borrow();
        let last = st.rules.len().saturating_sub(1);
        let items: Vec<RuleItem> = st
            .rules
            .iter()
            .enumerate()
            .map(|(i, r)| RuleItem {
                when: s(when(&cat, r)),
                pattern_hidden: s(pattern_text(r, false)),
                pattern_shown: s(pattern_text(r, true)),
                category: s(&r.category_name),
                label: s(summary(&cat, r)),
                can_up: i > 0,
                can_down: i < last,
            })
            .collect();
        ui.global::<BudgetsState>().set_rules(ModelRc::new(VecModel::from(items)));
    }

    /// Moves a rule by one place (the first rule that matches wins, so the order matters).
    fn move_rule(self: &Rc<Self>, row: usize, by: i32) {
        let mut ids: Vec<i64> = self.st.borrow().rules.iter().map(|r| r.id).collect();
        let Some(to) = row.checked_add_signed(by as isize).filter(|to| *to < ids.len() && row < ids.len()) else { return };
        ids.swap(row, to);
        self.op("rules.reorder", json!({ "ids": ids }), |p, res| match res {
            Ok(v) => {
                p.st.borrow_mut().rules = parse(&v);
                p.show_rules();
            }
            Err(e) => p.toast_error(&e),
        });
    }

    fn ask_delete(&self, row: usize) {
        let (Some(ui), Some(cat)) = (self.ui.upgrade(), self.cat()) else { return };
        let Some(rule) = self.st.borrow().rules.get(row).cloned() else { return };
        self.st.borrow_mut().delete_rule = Some(rule.id);
        ui.global::<BudgetsState>()
            .set_rule_delete_message(s(cat.tv("native.budgets.deleteRuleMessage", &[("rule", &summary(&cat, &rule))])));
        self.set_dialog("rule-delete");
    }

    fn delete_rule(self: &Rc<Self>) {
        let Some(id) = self.st.borrow_mut().delete_rule.take() else { return };
        self.op("rules.delete", json!({ "id": id }), |p, res| {
            p.set_dialog("rules");
            match res {
                Ok(v) => {
                    p.st.borrow_mut().rules = parse(&v);
                    p.show_rules();
                    if let Some(cat) = p.cat() {
                        p.toast_ok(cat.t("native.budgets.ruleDeleted"));
                    }
                }
                Err(e) => p.toast_error(&e),
            }
        });
    }

    /// The form, empty for a new rule or filled in from `rule`. The categories are read first: the list of "put it in" is theirs.
    fn open_form(self: &Rc<Self>, rule: Option<Rule>) {
        self.load_categories(move |p| p.show_form(rule));
    }

    fn show_form(self: &Rc<Self>, rule: Option<Rule>) {
        let (Some(ui), Some(cat)) = (self.ui.upgrade(), self.cat()) else { return };
        let choices: Vec<Category> = {
            let st = self.st.borrow();
            let keep = rule.as_ref().map(|r| r.category_id);
            KINDS
                .iter()
                .flat_map(|k| st.categories.iter().filter(move |c| c.kind == *k))
                .filter(|c| !c.archived || Some(c.id) == keep)
                .cloned()
                .collect()
        };
        let category = rule.as_ref().and_then(|r| choices.iter().position(|c| c.id == r.category_id)).unwrap_or(0);
        let field = rule.as_ref().and_then(|r| FIELDS.iter().position(|f| *f == r.field)).unwrap_or(0);
        let kind = rule.as_ref().and_then(|r| MATCHES.iter().position(|m| *m == r.match_kind)).unwrap_or(0);
        let pattern = rule.as_ref().map(|r| r.pattern.clone()).unwrap_or_default();
        {
            let mut st = self.st.borrow_mut();
            st.form.editing = rule.as_ref().map(|r| r.id);
            st.form.cats = choices.iter().map(|c| c.id).collect();
            st.form.token += 1;
        }
        let state = ui.global::<BudgetsState>();
        state.set_rule_editing(rule.is_some());
        state.set_rule_pattern_start(s(&pattern));
        state.set_rule_fields(strings(FIELDS.iter().map(|f| cat.t(&format!("budgets.field.{f}")))));
        state.set_rule_field_start(field as i32);
        state.set_rule_matches(strings(MATCHES.iter().map(|m| cat.t(&format!("budgets.matchOption.{m}")))));
        state.set_rule_match_start(kind as i32);
        state.set_rule_categories(strings(choices.iter().map(|c| c.name.clone())));
        state.set_rule_category_start(category as i32);
        state.set_rule_apply_start(true);
        state.set_busy(false);
        self.show_preview(None);
        self.set_dialog("rule-form");
        self.preview(&pattern, field, kind, category);
    }

    /// What the rule being typed would do, asked from the core (`rules.preview`).
    fn preview(self: &Rc<Self>, pattern: &str, field: usize, kind: usize, category: usize) {
        let token = {
            let mut st = self.st.borrow_mut();
            st.form.token += 1;
            st.form.token
        };
        let pattern = pattern.trim();
        if pattern.chars().count() < MIN_PATTERN {
            self.show_preview(None);
            return;
        }
        let category = self.st.borrow().form.cats.get(category).copied();
        let input = json!({ "field": FIELDS.get(field).unwrap_or(&FIELDS[0]), "pattern": pattern, "match": MATCHES.get(kind).unwrap_or(&MATCHES[0]), "categoryId": category });
        self.op("rules.preview", input, move |p, res| {
            if p.st.borrow().form.token == token {
                // A pattern the core refuses (an account number that is not one) shows nothing, as in the renderer.
                p.show_preview(res.ok());
            }
        });
    }

    fn show_preview(&self, reach: Option<Value>) {
        let (Some(ui), Some(cat)) = (self.ui.upgrade(), self.cat()) else { return };
        let state = ui.global::<BudgetsState>();
        let Some(v) = reach else {
            state.set_rule_preview("".into());
            state.set_rule_examples_hidden("".into());
            state.set_rule_examples_shown("".into());
            return;
        };
        let n = |k: &str| v[k].as_i64().unwrap_or(0);
        let mut text = cat.tn("budgets.reach", Some(n("matches")), &[("uncategorised", &n("uncategorised").to_string())]);
        if n("otherCategory") > 0 {
            text = format!("{text} {}", cat.tn("budgets.reachOther", Some(n("otherCategory")), &[]));
        }
        if v["wholeWord"] == true {
            text = format!("{text} {}", cat.t("budgets.reachWord"));
        }
        let examples = v["examples"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(" · ");
        state.set_rule_preview(s(text));
        state.set_rule_examples_hidden(s(mask_numbers(&examples)));
        state.set_rule_examples_shown(s(examples));
    }

    fn save_rule(self: &Rc<Self>, pattern: &str, field: usize, kind: usize, category: usize, apply: bool) {
        let pattern = pattern.trim().to_owned();
        let (editing, category) = {
            let st = self.st.borrow();
            (st.form.editing, st.form.cats.get(category).copied())
        };
        let (Some(category), Some(field), Some(kind)) = (category, FIELDS.get(field), MATCHES.get(kind)) else { return };
        if pattern.chars().count() < MIN_PATTERN {
            return;
        }
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<BudgetsState>().set_busy(true);
        }
        let mut input = json!({ "field": field, "pattern": pattern, "match": kind, "categoryId": category, "applyToExisting": apply });
        let op = match editing {
            Some(id) => {
                input["id"] = json!(id);
                "rules.update"
            }
            None => "rules.create",
        };
        self.op(op, input, move |p, res| {
            if let Some(ui) = p.ui.upgrade() {
                ui.global::<BudgetsState>().set_busy(false);
            }
            match res {
                Ok(v) => {
                    if let Some(cat) = p.cat() {
                        let applied = v["applied"].as_i64().unwrap_or(0);
                        let key = if editing.is_some() { "native.budgets.ruleUpdated" } else { "transactions.ruleCreated" };
                        p.toast_ok(cat.tn(key, Some(applied), &[]));
                    }
                    p.load_rules(|p| p.set_dialog("rules"));
                }
                Err(e) => p.toast_error(&e),
            }
        });
    }
}
