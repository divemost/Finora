//! The dialog "Change category": all payments of one item go to a category, and optionally a rule is made for later ones.
use super::{items::Item, Page};
use crate::view::Res;
use crate::{App, RecurringState};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use std::rc::Rc;

/// The dialog while it is open.
pub(crate) struct Dialog {
    name: String,
    transaction_ids: Vec<i64>,
    /// The category the payments have now.
    current: Option<i64>,
    /// The ids of the list, after "Uncategorised" (position 0).
    categories: Vec<i64>,
}

impl Dialog {
    fn category(&self, index: usize) -> Option<i64> {
        index.checked_sub(1).and_then(|i| self.categories.get(i).copied())
    }
}

pub(super) fn wire(ui: &App) {
    let r = ui.global::<RecurringState>();
    r.on_category_picked(|i, rule| super::with_page(|p| p.category_picked(i as usize, rule)));
    r.on_category_save(|i, rule| super::with_page(|p| p.category_save(i as usize, rule)));
    r.on_category_close(|| super::with_page(|p| p.close_category()));
}

impl Page {
    /// Opens the dialog for an item once the categories are known.
    pub(super) fn open_category(self: &Rc<Self>, key: &str) {
        let Some(item) = self.st.borrow().summary.items.iter().find(|i| i.key == key).cloned() else { return };
        self.op("categories.list", json!({}), move |p, res| match res {
            Ok(v) => p.show_category(&item, &v),
            Err(e) => p.toast_error(&e),
        });
    }

    fn show_category(&self, item: &Item, categories: &Value) {
        let (Some(ui), Some(ctl)) = (self.ui.upgrade(), self.ctl()) else { return };
        let all: Vec<(i64, String, String, bool)> = categories
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| {
                Some((c["id"].as_i64()?, c["name"].as_str()?.to_owned(), c["kind"].as_str()?.to_owned(), c["archived"] == true))
            })
            .collect();
        let listed: Vec<&(i64, String, String, bool)> = ["expense", "income", "transfer"]
            .into_iter()
            .flat_map(|kind| all.iter().filter(move |c| c.2 == kind))
            .filter(|c| !c.3 || Some(c.0) == item.category_id)
            .collect();
        let mut names = vec![ctl.cat.t("transactions.uncategorized")];
        names.extend(listed.iter().map(|c| c.1.clone()));
        let dialog = Dialog {
            name: item.name.clone(),
            transaction_ids: item.transaction_ids.clone(),
            current: item.category_id,
            categories: listed.iter().map(|c| c.0).collect(),
        };
        let position = item.category_id.and_then(|id| dialog.categories.iter().position(|c| *c == id)).map_or(0, |i| i as i32 + 1);
        let count = item.transaction_ids.len() as i64;
        let shown = if self.st.borrow().hide_numbers { kb_rules::mask::mask_numbers(&item.name) } else { item.name.clone() };
        let state = ui.global::<RecurringState>();
        state.set_category_intro(ctl.cat.tn("recurring.categoryIntro", Some(count), &[("name", &shown)]).into());
        state.set_categories(ModelRc::new(VecModel::from(names.into_iter().map(SharedString::from).collect::<Vec<_>>())));
        state.set_category_index(position);
        state.set_category_changed(false);
        state.set_reach("".into());
        state.set_category_busy(false);
        state.set_category_open(true);
        self.st.borrow_mut().dialog = Some(dialog);
    }

    pub(super) fn close_category(&self) {
        self.preview_seq.set(self.preview_seq.get() + 1);
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<RecurringState>().set_category_open(false);
        }
        self.st.borrow_mut().dialog = None;
    }

    /// The category or the box changed: is there something to save, and what would the rule reach?
    fn category_picked(self: &Rc<Self>, index: usize, rule: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (changed, preview) = {
            let st = self.st.borrow();
            let Some(d) = &st.dialog else { return };
            let category = d.category(index);
            (category != d.current, category.filter(|_| rule).map(|c| (d.name.clone(), c)))
        };
        let state = ui.global::<RecurringState>();
        state.set_category_changed(changed);
        let seq = self.preview_seq.get() + 1;
        self.preview_seq.set(seq);
        let Some((name, category)) = preview else { return state.set_reach("".into()) };
        let own = self.st.borrow().dialog.as_ref().map_or(0, |d| d.transaction_ids.len() as i64);
        // What the rule would match, shown before it is made: the payee text can also fit other payments.
        self.op("rules.preview", json!({ "field": "counterparty", "pattern": name, "categoryId": category }), move |p, res| {
            let (Some(ui), Some(ctl)) = (p.ui.upgrade(), p.ctl()) else { return };
            if p.preview_seq.get() != seq {
                return;
            }
            let text = match res.ok().and_then(|v| v["matches"].as_i64()) {
                Some(n) => {
                    let mut text = ctl.cat.tn("recurring.ruleReach", Some(n), &[]);
                    if n > own {
                        text = format!("{text} {}", ctl.cat.tn("recurring.ruleReachMore", Some(n - own), &[]));
                    }
                    text
                }
                None => String::new(),
            };
            ui.global::<RecurringState>().set_reach(text.into());
        });
    }

    /// Moves the payments, then makes the rule when asked. A rule that fails leaves the payments moved, and says so.
    fn category_save(self: &Rc<Self>, index: usize, rule: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (ids, name, category) = {
            let st = self.st.borrow();
            let Some(d) = &st.dialog else { return };
            (d.transaction_ids.clone(), d.name.clone(), d.category(index))
        };
        if ids.is_empty() {
            return;
        }
        let count = ids.len() as i64;
        ui.global::<RecurringState>().set_category_busy(true);
        self.op("transactions.categorize", json!({ "ids": ids, "categoryId": category }), move |p, res| {
            if let Err(e) = res {
                p.category_failed(&e, false);
                return;
            }
            match category.filter(|_| rule) {
                Some(category) => {
                    let input = json!({ "field": "counterparty", "pattern": name, "categoryId": category, "applyToExisting": true });
                    p.op("rules.create", input, move |p, res| p.category_done(res, count));
                }
                None => p.category_done(Ok(Value::Null), count),
            }
        });
    }

    fn category_done(self: &Rc<Self>, res: Res, count: i64) {
        let Some(ctl) = self.ctl() else { return };
        match res {
            Ok(_) => {
                ctl.toast("success", ctl.cat.tn("recurring.categoryDone", Some(count), &[]));
                self.close_category();
            }
            Err(e) => self.category_failed(&e, true),
        }
        // Also after a failed rule: the payments were moved, so the list is out of date.
        self.load();
    }

    /// `moved`: the payments were moved already, only the rule failed.
    fn category_failed(&self, e: &kb_service::AppError, moved: bool) {
        let Some(ctl) = self.ctl() else { return };
        let text = ctl.error_shown(e);
        ctl.toast("error", if moved { format!("{} {text}", ctl.cat.t("recurring.categoryPartial")) } else { text });
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<RecurringState>().set_category_busy(false);
        }
    }
}
