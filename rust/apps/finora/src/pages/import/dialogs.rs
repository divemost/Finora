//! The dialogs of the page: one row (date, amount, category) and the columns of the file.
use super::{ordered, strings, with_page, Page};
use crate::app::s;
use crate::{App, ImportState};
use kb_ui::amount::{format_amount, parse_amount};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

/// The fields of the column list, in the order of `MappingModal.tsx`.
const FIELDS: [&str; 13] = [
    "bookingDate",
    "amount",
    "debit",
    "credit",
    "direction",
    "counterpartyName",
    "counterpartyIban",
    "communication",
    "valueDate",
    "currency",
    "bankReference",
    "status",
    "balance",
];
const DATE_ORDERS: [&str; 3] = ["DMY", "YMD", "MDY"];
const DECIMALS: [&str; 2] = [",", "."];

struct RowEdit {
    index: i64,
    date: Option<String>,
    cents: Option<i64>,
    category: Option<i64>,
    /// The ids behind the category list (index 0 is "uncategorised").
    cats: Vec<Option<i64>>,
}

#[derive(Default)]
pub(crate) struct Dialogs {
    row: Option<RowEdit>,
    mapping: Option<Value>,
    generation: i32,
}

pub fn wire(ui: &App) {
    let t = ui.global::<ImportState>();
    t.on_amount_ok(|text| {
        let mut ok = false;
        with_page(|p| ok = parse_amount(&text, &p.amount_format()).is_some());
        ok
    });
    t.on_row_save(|date, amount, cat| with_page(|p| p.save_row(&date, &amount, cat as usize)));
    t.on_row_close(|| with_page(|p| p.close_row()));
    t.on_columns_clicked(|| with_page(|p| p.open_columns()));
    t.on_map_field(|field, choice| {
        with_page(|p| {
            p.edit_mapping(|m| {
                let columns = &mut m["columns"];
                match (FIELDS.get(field as usize), choice) {
                    (Some(key), 0) => {
                        columns.as_object_mut().map(|c| c.remove(*key));
                    }
                    (Some(key), c) => columns[*key] = json!(c - 1),
                    _ => {}
                }
            })
        })
    });
    t.on_map_desc_toggled(|col, on| {
        with_page(|p| {
            p.edit_mapping(|m| {
                let mut list: Vec<i64> = m["columns"]["description"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
                list.retain(|c| *c != i64::from(col));
                if on {
                    list.push(i64::from(col));
                    list.sort_unstable();
                }
                m["columns"]["description"] = json!(list);
            })
        })
    });
    t.on_map_date_order_picked(|i| {
        with_page(|p| p.edit_mapping(|m| m["dateOrder"] = json!(DATE_ORDERS.get(i as usize).unwrap_or(&"DMY"))))
    });
    t.on_map_decimal_picked(|i| with_page(|p| p.edit_mapping(|m| m["decimal"] = json!(DECIMALS.get(i as usize).unwrap_or(&",")))));
    t.on_map_invert_toggled(|on| with_page(|p| p.edit_mapping(|m| m["invertSign"] = json!(on))));
    t.on_map_reset(|| with_page(|p| p.show_columns()));
    t.on_map_apply(|| with_page(|p| p.apply_columns()));
    t.on_map_close(|| with_page(|p| p.close_columns()));
}

/// The mapping `MappingModal.tsx` starts with when the file has none.
fn default_mapping() -> Value {
    json!({ "delimiter": ";", "headerRow": 0, "dateOrder": "DMY", "decimal": ",", "invertSign": false, "columns": { "bookingDate": 0, "amount": 1, "description": [] } })
}

impl Page {
    // ---- the row ----

    pub(crate) fn open_row(self: &Rc<Self>, table_row: usize) {
        let (Some(ui), Some(cat)) = (self.ui.upgrade(), self.cat()) else { return };
        let Some(row) = self.row_at(table_row as i32) else { return };
        let fmt = self.amount_format();
        let (cats, names) = {
            let st = self.st.borrow();
            let mut cats = vec![None];
            let mut names = vec![cat.t("transactions.uncategorized")];
            for c in ordered(&st.categories).filter(|c| !c.archived || Some(c.id) == row.category_id) {
                cats.push(Some(c.id));
                names.push(c.name.clone());
            }
            (cats, names)
        };
        let title = match (row.booking_date.is_none(), row.amount_cents.is_none()) {
            (true, false) => "import.fixDateTitle",
            (false, true) => "import.fixAmountTitle",
            _ => "transactions.edit",
        };
        let state = ui.global::<ImportState>();
        state.set_row_title(s(cat.t(title)));
        state.set_row_date(s(row.booking_date.clone().unwrap_or_default()));
        state.set_row_amount(s(row.amount_cents.map(|c| format_amount(c, &fmt)).unwrap_or_default()));
        state.set_row_category(cats.iter().position(|c| c.is_some() && *c == row.category_id).unwrap_or(0) as i32);
        state.set_row_categories(strings(names));
        state.set_row_busy(false);
        self.st.borrow_mut().dialogs.row =
            Some(RowEdit { index: row.index, date: row.booking_date, cents: row.amount_cents, category: row.category_id, cats });
        state.set_row_open(true);
    }

    fn close_row(&self) {
        self.st.borrow_mut().dialogs.row = None;
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<ImportState>().set_row_open(false);
        }
    }

    fn save_row(self: &Rc<Self>, date: &str, amount: &str, category: usize) {
        let Some(cents) = parse_amount(amount, &self.amount_format()) else { return };
        let change = {
            let st = self.st.borrow();
            let Some(edit) = st.dialogs.row.as_ref() else { return };
            let mut change = json!({ "index": edit.index });
            if !date.is_empty() && edit.date.as_deref() != Some(date) {
                change["bookingDate"] = json!(date);
            }
            if edit.cents != Some(cents) {
                change["amountCents"] = json!(cents);
            }
            let picked = edit.cats.get(category).copied().flatten();
            if picked != edit.category {
                change["categoryId"] = json!(picked);
            }
            change
        };
        let changes = if change.as_object().is_some_and(|c| c.len() > 1) { vec![change] } else { Vec::new() };
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<ImportState>().set_row_busy(true);
        }
        self.update_rows(changes, |p, ok| {
            if ok {
                p.close_row();
            } else if let Some(ui) = p.ui.upgrade() {
                ui.global::<ImportState>().set_row_busy(false);
            }
        });
    }

    // ---- the columns ----

    /// Opens the dialog on the mapping of the open import (or the default one).
    pub(crate) fn open_columns(self: &Rc<Self>) {
        let mapping = self.st.borrow().preview.as_ref().map(|p| p.mapping.clone().unwrap_or_else(default_mapping));
        let Some(mapping) = mapping else { return };
        self.st.borrow_mut().dialogs.mapping = Some(mapping);
        self.show_columns();
    }

    /// The dialog starts again from the mapping of the import (Reset, and the first time).
    pub(crate) fn show_columns(self: &Rc<Self>) {
        let (Some(ui), Some(style)) = (self.ui.upgrade(), self.style()) else { return };
        let (mapping, names, choices, headers) = {
            let st = self.st.borrow();
            let Some(p) = st.preview.as_ref() else { return };
            let mapping = p.mapping.clone().unwrap_or_else(default_mapping);
            let names: Vec<String> = FIELDS.iter().map(|f| style.cat.t(&format!("import.field.{f}"))).collect();
            let mut choices = vec![style.cat.t("import.none")];
            choices.extend((0..p.headers.len()).map(|i| style.column(p, i)));
            let headers: Vec<String> = (0..p.headers.len())
                .map(|i| {
                    Some(p.headers[i].clone())
                        .filter(|h| !h.is_empty())
                        .unwrap_or_else(|| style.cat.tv("import.column", &[("n", &(i + 1).to_string())]))
                })
                .collect();
            (mapping, names, choices, headers)
        };
        self.st.borrow_mut().dialogs.mapping = Some(mapping);
        let state = ui.global::<ImportState>();
        state.set_map_fields(strings(names));
        state.set_map_choices(strings(choices));
        state.set_map_headers(strings(headers));
        state.set_map_busy(false);
        self.mapping_shown();
        let generation = {
            let mut st = self.st.borrow_mut();
            st.dialogs.generation += 1;
            st.dialogs.generation
        };
        // A new model makes the dialog start again with these values.
        state.set_map_instance(ModelRc::new(VecModel::from(vec![generation])));
    }

    /// The values of the dialog's controls from the draft.
    fn mapping_shown(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = self.st.borrow();
        let (Some(m), Some(p)) = (st.dialogs.mapping.as_ref(), st.preview.as_ref()) else { return };
        let state = ui.global::<ImportState>();
        let values: Vec<i32> = FIELDS.iter().map(|f| m["columns"][*f].as_i64().map_or(0, |c| c as i32 + 1)).collect();
        state.set_map_values(ModelRc::new(VecModel::from(values)));
        let described: Vec<i64> = m["columns"]["description"].as_array().into_iter().flatten().filter_map(Value::as_i64).collect();
        let desc: Vec<bool> = (0..p.headers.len()).map(|i| described.contains(&(i as i64))).collect();
        state.set_map_desc(ModelRc::new(VecModel::from(desc)));
        state.set_map_date_order(DATE_ORDERS.iter().position(|d| m["dateOrder"] == *d).unwrap_or(0) as i32);
        state.set_map_decimal(DECIMALS.iter().position(|d| m["decimal"] == *d).unwrap_or(0) as i32);
        state.set_map_invert(m["invertSign"] == true);
        state.set_map_valid(m["columns"]["bookingDate"].is_i64());
    }

    fn edit_mapping(&self, change: impl FnOnce(&mut Value)) {
        if let Some(m) = self.st.borrow_mut().dialogs.mapping.as_mut() {
            change(m);
        }
        if let Some(ui) = self.ui.upgrade() {
            // Only what the dialog does not hold itself: whether Apply is possible.
            let valid = self.st.borrow().dialogs.mapping.as_ref().is_some_and(|m| m["columns"]["bookingDate"].is_i64());
            ui.global::<ImportState>().set_map_valid(valid);
        }
    }

    fn close_columns(&self) {
        self.st.borrow_mut().dialogs.mapping = None;
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<ImportState>().set_map_instance(ModelRc::new(VecModel::from(Vec::<i32>::new())));
        }
    }

    fn apply_columns(self: &Rc<Self>) {
        let (Some(ui), Some(mapping)) = (self.ui.upgrade(), self.st.borrow().dialogs.mapping.clone()) else { return };
        let Some(session) = self.st.borrow().preview.as_ref().map(|p| p.session_id.clone()) else { return };
        ui.global::<ImportState>().set_map_busy(true);
        self.op("import.remap", json!({ "sessionId": session, "mapping": mapping }), |p, res| {
            let Some(ui) = p.ui.upgrade() else { return };
            ui.global::<ImportState>().set_map_busy(false);
            match res.map(|v| super::Preview::from_json(&v)) {
                Ok(Some(preview)) => {
                    p.adopt(Some(preview), false);
                    p.close_columns();
                }
                Ok(None) => p.toast_error(&kb_service::AppError::failed()),
                Err(e) => p.toast_error(&e),
            }
        });
    }
}
