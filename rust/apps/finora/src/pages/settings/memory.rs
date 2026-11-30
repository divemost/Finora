//! Settings -> Memory: what the assistant remembers between conversations: the switch, the items (change, forget one, forget all)
//! and the field to add one (`memory.*`). An item that looks like an account or card number is refused by the operation; the page
//! says so in the person's language. Numbers in the items are masked while "hide numbers" is on, until the eye is held.
use super::transfer::call;
use crate::app::{s, with, Ctl};
use crate::view::Res;
use crate::{App, MemoryRow, MemoryState};
use kb_i18n::Catalog;
use kb_rules::mask::mask_numbers;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;

struct State {
    items: Vec<Value>,
    limit: u64,
    /// The assistant's name in the texts ("Claude" until `assistant.status` says).
    name: String,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State { items: Vec::new(), limit: 0, name: "Claude".into() });
}

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let st = ui.global::<MemoryState>();
    st.on_toggled(|on| with(|c| c.memory_act("memory.setEnabled", json!({ "enabled": on }), |_, _| {})));
    st.on_add(|| with(|c| c.memory_add()));
    st.on_edit(|i| with(|c| c.memory_edit(i as usize)));
    st.on_save_edit(|| with(|c| c.memory_save_edit()));
    st.on_cancel_edit(|| with(|c| c.memory_end_edit()));
    st.on_forget(|i| with(|c| c.memory_forget(i as usize)));
    st.on_forget_all(|| with(|c| c.memory_forget_all_ask()));
    st.on_forget_all_confirmed(|| {
        with(|c| c.memory_act("memory.forgetAll", json!({}), |c, ui| c.memory_close_ask(ui)));
    });
}

/// The page is opened: the memory, the assistant's name and the hide-numbers setting are read.
pub fn show(ctl: &Ctl, _ui: &App) {
    call(ctl, "memory.list", json!({}), |c, ui, res| {
        if let Ok(state) = res {
            c.memory_loaded(ui, &state);
        }
    });
    call(ctl, "assistant.status", json!({}), |c, ui, res| {
        if let Ok(status) = res {
            STATE.with(|st| st.borrow_mut().name = status["providerName"].as_str().unwrap_or("Claude").to_owned());
            c.render_memory(ui);
        }
    });
    call(ctl, "settings.get", json!({}), |_, ui, res| {
        if let Ok(settings) = res {
            ui.global::<MemoryState>().set_hide_numbers(settings["hideAccountNumbers"].as_bool().unwrap_or(true));
        }
    });
}

pub fn on_data_changed(ctl: &Rc<Ctl>, ui: &App) {
    show(ctl, ui);
}

/// The text of an item for the screen reader and the eye: its numbers masked, at most 60 characters.
fn short(text: &str) -> String {
    mask_numbers(text).chars().take(60).collect()
}

/// One item as the list shows it.
fn row_of(cat: &Catalog, name: &str, item: &Value) -> MemoryRow {
    let text = item["text"].as_str().unwrap_or("");
    MemoryRow {
        text: s(text),
        masked: s(mask_numbers(text)),
        by: s(if item["source"] == "assistant" { cat.tv("memory.byAssistant", &[("name", name)]) } else { cat.t("memory.byYou") }),
        eye_label: s(cat.tv("settings.holdToShowNumberOf", &[("name", &short(text))])),
    }
}

impl Ctl {
    fn memory_loaded(&self, ui: &App, state: &Value) {
        STATE.with(|st| {
            let mut st = st.borrow_mut();
            st.items = state["items"].as_array().cloned().unwrap_or_default();
            st.limit = state["limit"].as_u64().unwrap_or(0);
        });
        ui.global::<MemoryState>().set_enabled(state["enabled"].as_bool().unwrap_or(false));
        self.render_memory(ui);
    }

    fn render_memory(&self, ui: &App) {
        let st = ui.global::<MemoryState>();
        let (rows, count, limit, name) = STATE.with(|state| {
            let state = state.borrow();
            let rows: Vec<MemoryRow> = state.items.iter().map(|m| row_of(&self.cat, &state.name, m)).collect();
            (rows, state.items.len(), state.limit, state.name.clone())
        });
        let full = limit > 0 && count as u64 >= limit;
        st.set_description(s(self.cat.tv("memory.hint", &[("name", &name)])));
        st.set_count_text(s(self.cat.tv("memory.items", &[("count", &count.to_string()), ("limit", &limit.to_string())])));
        st.set_placeholder(s(self.cat.t(if full { "memory.full" } else { "memory.placeholder" })));
        st.set_full(full);
        st.set_rows(ModelRc::new(VecModel::from(rows)));
    }

    /// Runs one of the operations that answer with the state of the memory; `after` runs when it worked. A refusal of a text that
    /// looks like a number is said in the person's language, any other as the core says it.
    fn memory_act(self: &Rc<Self>, op: &'static str, input: Value, after: impl FnOnce(&Rc<Ctl>, &App) + Send + 'static) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<MemoryState>().set_busy(true);
        call(self, op, input, move |c, ui, res: Res| {
            ui.global::<MemoryState>().set_busy(false);
            match res {
                Ok(state) => {
                    c.memory_loaded(ui, &state);
                    after(c, ui);
                }
                Err(e) => {
                    c.toast("error", if e.code == "memory.sensitive" { c.cat.t("memory.refused") } else { c.error_shown(&e) });
                    // The switch goes back to what is saved.
                    c.reload_memory_state();
                }
            }
        });
    }

    fn reload_memory_state(&self) {
        call(self, "memory.list", json!({}), |c, ui, res| {
            if let Ok(state) = res {
                c.memory_loaded(ui, &state);
            }
        });
    }

    fn memory_add(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let text = ui.global::<MemoryState>().get_new_text().trim().to_owned();
        if text.is_empty() {
            return;
        }
        self.memory_act("memory.add", json!({ "text": text }), |_, ui| ui.global::<MemoryState>().set_new_text(s("")));
    }

    fn memory_edit(&self, index: usize) {
        let Some(ui) = self.ui.upgrade() else { return };
        let text = STATE.with(|st| st.borrow().items.get(index).and_then(|m| m["text"].as_str().map(str::to_owned)));
        if let Some(text) = text {
            let st = ui.global::<MemoryState>();
            st.set_edit_text(s(text));
            st.set_editing(index as i32);
        }
    }

    fn memory_end_edit(&self) {
        if let Some(ui) = self.ui.upgrade() {
            let st = ui.global::<MemoryState>();
            st.set_editing(-1);
            st.set_edit_text(s(""));
        }
    }

    fn memory_save_edit(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<MemoryState>();
        let text = st.get_edit_text().trim().to_owned();
        let id = STATE.with(|state| state.borrow().items.get(st.get_editing().max(0) as usize).and_then(|m| m["id"].as_i64()));
        let (Some(id), false) = (id, text.is_empty()) else { return };
        self.memory_act("memory.update", json!({ "id": id, "text": text }), |c, _| c.memory_end_edit());
    }

    fn memory_forget(self: &Rc<Self>, index: usize) {
        let id = STATE.with(|st| st.borrow().items.get(index).and_then(|m| m["id"].as_i64()));
        if let Some(id) = id {
            self.memory_act("memory.forget", json!({ "ids": [id] }), |_, _| {});
        }
    }

    fn memory_forget_all_ask(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let count = STATE.with(|st| st.borrow().items.len());
        let st = ui.global::<MemoryState>();
        st.set_forget_all_text(s(self.cat.tv("memory.forgetAllText", &[("count", &count.to_string())])));
        st.set_forget_all_open(true);
    }

    fn memory_close_ask(&self, ui: &App) {
        ui.global::<MemoryState>().set_forget_all_open(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_item_with_a_number_is_masked_until_the_eye_is_held() {
        let cat = Catalog::new("en");
        let row = row_of(&cat, "Claude", &json!({ "text": "Pay BE68 5390 0754 7034 monthly", "source": "assistant" }));
        assert_eq!(row.text, "Pay BE68 5390 0754 7034 monthly");
        assert_ne!(row.masked, row.text);
        assert!(!row.masked.contains("5390 0754"), "{}", row.masked);
        assert_eq!(row.by, "Saved by Claude");
        assert!(row.eye_label.contains("Pay") && !row.eye_label.contains("5390 0754"), "{}", row.eye_label);
        let plain = row_of(&cat, "Claude", &json!({ "text": "I get paid on the 25th", "source": "person" }));
        assert_eq!((plain.masked.as_str(), plain.by.as_str()), ("I get paid on the 25th", "Added by you"));
    }
}
