//! The categories dialog: the list (rename, archive or restore) and the form that adds one. The name prompt of a rename replaces
//! the list while it is open, so that Escape only closes one of them.
use super::{with_page, Page};
use crate::app::s;
use crate::{App, BudgetsState, CategoryItem};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

/// The kinds of the "Type" list, in its order.
pub(crate) const KINDS: [&str; 3] = ["expense", "income", "transfer"];

#[derive(Debug, Clone)]
pub(crate) struct Category {
    pub id: i64,
    pub name: String,
    pub kind: String,
    pub archived: bool,
}

pub(crate) fn parse(v: &Value) -> Vec<Category> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some(Category {
                id: c["id"].as_i64()?,
                name: c["name"].as_str()?.into(),
                kind: c["kind"].as_str()?.into(),
                archived: c["archived"] == true,
            })
        })
        .collect()
}

pub(super) fn wire(ui: &App) {
    let b = ui.global::<BudgetsState>();
    b.on_category_add(|name, kind| with_page(|p| p.add_category(&name, kind as usize)));
    b.on_category_rename(|i| with_page(|p| p.ask_rename(i as usize)));
    b.on_category_toggle(|i| with_page(|p| p.toggle_category(i as usize)));
    b.on_rename_submit(|name| with_page(|p| p.rename_category(&name)));
    b.on_rename_cancel(|| {
        with_page(|p| {
            p.st.borrow_mut().rename = None;
            p.set_dialog("categories");
        })
    });
}

impl Page {
    /// Reads the categories; `then` runs when they are in.
    pub(super) fn load_categories(self: &Rc<Self>, then: impl FnOnce(&Rc<Page>) + Send + 'static) {
        self.op("categories.list", json!({}), move |p, res| match res {
            Ok(v) => {
                p.categories_in(&v);
                then(p);
            }
            Err(e) => p.toast_error(&e),
        });
    }

    fn categories_in(&self, v: &Value) {
        self.st.borrow_mut().categories = parse(v);
        self.show_categories();
    }

    pub(super) fn open_categories(self: &Rc<Self>) {
        self.load_categories(|p| p.set_dialog("categories"));
    }

    fn show_categories(&self) {
        let (Some(ui), Some(cat)) = (self.ui.upgrade(), self.cat()) else { return };
        let items: Vec<CategoryItem> = self
            .st
            .borrow()
            .categories
            .iter()
            .map(|c| CategoryItem {
                name: s(&c.name),
                kind: s(cat.t(&format!("categories.kind.{}", c.kind))),
                archived: c.archived,
                archived_tag: s(cat.t("native.budgets.archivedTag")),
                archive_text: s(cat.t(if c.archived { "budgets.restore" } else { "budgets.archive" })),
                owner: s(&c.name),
            })
            .collect();
        ui.global::<BudgetsState>().set_categories(ModelRc::new(VecModel::from(items)));
    }

    fn add_category(self: &Rc<Self>, name: &str, kind: usize) {
        let (name, Some(kind)) = (name.trim(), KINDS.get(kind)) else { return };
        if name.is_empty() {
            return;
        }
        self.op("categories.create", json!({ "name": name, "kind": kind }), |p, res| match res {
            Ok(v) => {
                p.categories_in(&v);
                if let Some(ui) = p.ui.upgrade() {
                    ui.global::<BudgetsState>().set_new_name("".into());
                }
            }
            Err(e) => p.toast_error(&e),
        });
    }

    fn ask_rename(&self, row: usize) {
        let Some(ui) = self.ui.upgrade() else { return };
        let Some((id, name)) = self.st.borrow().categories.get(row).map(|c| (c.id, c.name.clone())) else { return };
        self.st.borrow_mut().rename = Some(id);
        let state = ui.global::<BudgetsState>();
        state.set_rename_start(s(&name));
        self.set_dialog("rename");
    }

    fn rename_category(self: &Rc<Self>, name: &str) {
        let Some(id) = self.st.borrow().rename else { return };
        let name = name.trim().to_owned();
        let unchanged = self.st.borrow().categories.iter().any(|c| c.id == id && c.name == name);
        if name.is_empty() || unchanged {
            self.st.borrow_mut().rename = None;
            self.set_dialog("categories");
            return;
        }
        self.op("categories.update", json!({ "id": id, "name": name }), |p, res| match res {
            Ok(v) => {
                p.st.borrow_mut().rename = None;
                p.categories_in(&v);
                p.set_dialog("categories");
            }
            Err(e) => p.toast_error(&e),
        });
    }

    fn toggle_category(self: &Rc<Self>, row: usize) {
        let Some((id, archived)) = self.st.borrow().categories.get(row).map(|c| (c.id, c.archived)) else { return };
        self.op("categories.update", json!({ "id": id, "archived": !archived }), |p, res| match res {
            Ok(v) => p.categories_in(&v),
            Err(e) => p.toast_error(&e),
        });
    }
}
