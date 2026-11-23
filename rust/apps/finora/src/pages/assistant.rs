//! The assistant panel (AssistantPanel.tsx): the conversation with its cards that ask for approval, the composer with send, stop
//! and the new conversation, the model under it, and the two states without a conversation. The service does the work: `assistant.send`
//! answers at once with the state of the conversation and everything after it arrives as `assistant.update` events carrying the whole
//! status, which this file puts on the screen. The panel and every button of the assistant are shown only while `assistantEnabled` is on
//! (the shell and the Overview look at it).
//!
//! Intentional differences from AssistantPanel.tsx:
//! - The formatting of an answer is by block: a heading is bold and a bullet has its dot; `**bold**` and `` `code` `` inside a line lose
//!   their marks (a Slint text has one style). The text of a message cannot be selected.
//! - The message box has two lines; Enter sends and Shift+Enter makes a new line. A message that could not be sent comes back into it.
//! - What the page shares with the message is built when the message is sent (not published while the page is open), from the same
//!   data the page shows, and the line above the box follows the page once a second.
//! - The new answer is announced through the "working" line and the errors; the text of an answer is read where it is in the list.
//! - The panel is 340 px wide, as in the renderer (the first Rust shell had 320).
mod picker;
mod rows;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use picker::{
    claude_efforts, claude_models, effort_level, effort_option, model_name, model_options, reasoning_level, reasoning_option,
    REASONING_LEVELS,
};

use crate::app::{s, with, Ctl};
use crate::pages::settings::transfer::call;
use crate::{App, AssistantPanelState, ChatRow, Ov, SettingsState, ShellState};
use kb_assistant::providers::preset_for;
use kb_service::AppError;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

/// What the panel keeps between two screens.
struct St {
    /// The last status the service told, `None` while it has not.
    status: Option<Value>,
    /// Why the status could not be read.
    failed: Option<String>,
    /// `settings.get`: the model chosen, whether the page is shared, whether numbers are hidden.
    settings: Value,
    /// The models the provider in use lists (for another provider than Claude), and whose they are.
    models: Vec<String>,
    models_for: String,
    /// The reasoning boxes the person opened.
    thinking_open: HashSet<String>,
    /// The person turned off the sharing of the open page for this conversation.
    share_off: bool,
    /// What the two lists under the message box mean: the ids behind their rows.
    model_ids: Vec<String>,
    extra_ids: Vec<String>,
}

thread_local! {
    static STATE: RefCell<St> = RefCell::new(St {
        status: None,
        failed: None,
        settings: Value::Null,
        models: Vec::new(),
        models_for: String::new(),
        thinking_open: HashSet::new(),
        share_off: false,
        model_ids: Vec::new(),
        extra_ids: Vec::new(),
    });
}

fn state<R>(f: impl FnOnce(&mut St) -> R) -> R {
    STATE.with(|st| f(&mut st.borrow_mut()))
}

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let st = ui.global::<AssistantPanelState>();
    st.on_opened(|| with(|c| c.assistant_opened()));
    st.on_refresh_share(|| with(|c| c.assistant_share_line()));
    st.on_send(|text| with(|c| c.assistant_send(text.trim().to_owned())));
    st.on_example(|i| {
        with(|c| {
            if let Some(text) = c.assistant_examples().get(i as usize) {
                c.assistant_send(text.clone());
            }
        })
    });
    st.on_stop(|| with(|c| c.assistant_act("assistant.stop", json!({}))));
    st.on_reset(|| with(|c| c.assistant_act("assistant.reset", json!({}))));
    st.on_confirm(|id, approve| with(|c| c.assistant_act("assistant.confirm", json!({ "id": id.as_str(), "approve": approve }))));
    st.on_open_settings(|| {
        with(|c| {
            if let Some(ui) = c.ui.upgrade() {
                ui.global::<SettingsState>().set_tab(4);
                c.go("settings");
            }
        })
    });
    st.on_toggle_share(|| {
        with(|c| {
            state(|st| st.share_off = !st.share_off);
            c.assistant_share_line();
        })
    });
    st.on_toggle_thinking(|id| {
        with(|c| {
            state(|st| {
                if !st.thinking_open.remove(id.as_str()) {
                    st.thinking_open.insert(id.to_string());
                }
            });
            c.assistant_render();
        })
    });
    st.on_model_chosen(|i| with(|c| c.assistant_choose(i as usize, false)));
    st.on_extra_chosen(|i| with(|c| c.assistant_choose(i as usize, true)));
}

/// The panel is set up: its title and the texts it has before anything is known.
pub fn show(ctl: &Ctl, _ui: &App) {
    ctl.assistant_render();
}

/// The data or the settings changed (also what the assistant changed itself): what the panel reads of them is read again.
pub fn on_data_changed(ctl: &Rc<Ctl>, _ui: &App) {
    if ctl.assistant_on() {
        ctl.assistant_read_settings();
    }
}

/// The app locks: the service has dropped the conversation (without an event), so the panel does too.
pub fn on_lock(ctl: &Ctl, _ui: &App) {
    state(|st| {
        st.status = None;
        st.failed = None;
        st.settings = Value::Null;
        st.models.clear();
        st.models_for.clear();
        st.thinking_open.clear();
        st.share_off = false;
    });
    if let Some(ui) = ctl.ui.upgrade() {
        ui.global::<AssistantPanelState>().set_text(s(""));
    }
    ctl.assistant_render();
}

/// The page was opened: the line about what it shares follows.
pub fn on_page(ctl: &Ctl, _ui: &App, _page: &str) {
    ctl.assistant_share_line();
}

/// An `assistant.update` of the service: the whole status.
pub(crate) fn on_update(ctl: &Ctl, status: &Value) {
    state(|st| {
        st.status = Some(status.clone());
        st.failed = None;
    });
    ctl.assistant_render();
    // The key's state and the provider in Settings follow.
    super::settings::assistant::status_changed(ctl, status);
}

/// The Overview's "review" button: the panel opens and the review of the month shown is asked for.
pub(crate) fn review(ctl: &Rc<Ctl>, year: i32, month: u32) {
    let Some(ui) = ctl.ui.upgrade() else { return };
    ui.global::<ShellState>().set_assistant_open(true);
    let label = crate::format::month_label(year, month);
    let iso = format!("{year:04}-{month:02}");
    ctl.assistant_send_text(ctl.cat.tv("overview.reviewPrompt", &[("month", &label), ("iso", &iso)]), None);
}

impl Ctl {
    fn assistant_on(&self) -> bool {
        self.ui.upgrade().is_some_and(|ui| ui.global::<ShellState>().get_assistant_enabled())
    }

    /// The assistant's name and company in the texts (Claude and Anthropic until the status says).
    fn assistant_names(&self) -> (String, String) {
        state(|st| match &st.status {
            Some(s) => (s["providerName"].as_str().unwrap_or("Claude").to_owned(), s["company"].as_str().unwrap_or("").to_owned()),
            None => ("Claude".to_owned(), "Anthropic".to_owned()),
        })
    }

    fn assistant_t(&self, key: &str) -> String {
        let (ai, company) = self.assistant_names();
        self.cat.tv(key, &[("ai", &ai), ("aiCompany", &company)])
    }

    fn assistant_examples(&self) -> Vec<String> {
        ["assistant.example1", "assistant.example2", "assistant.example3"].iter().map(|k| self.cat.t(k)).collect()
    }

    /// A refusal or failure of an operation in the person's language; the names of the assistant fill the texts.
    pub(crate) fn assistant_error(&self, e: &AppError) -> String {
        let (ai, company) = self.assistant_names();
        let key = format!("errors.{}", e.code.replace('.', "_"));
        let text = self.cat.tv(&key, &[("ai", &ai), ("aiCompany", &company)]);
        if text == key {
            e.message.clone()
        } else {
            text
        }
    }

    // ---- reading ----

    /// The panel is open: the state of the assistant, the settings and the models are read.
    fn assistant_opened(self: &Rc<Self>) {
        if !self.assistant_on() {
            return;
        }
        self.assistant_read_status();
        self.assistant_read_settings();
        self.assistant_share_line();
    }

    pub(crate) fn assistant_read_status(self: &Rc<Self>) {
        call(self, "assistant.status", json!({}), |c, _, res| match res {
            Ok(status) => on_update(c, &status),
            Err(e) => {
                state(|st| st.failed = Some(c.assistant_error(&e)));
                c.assistant_render();
            }
        });
    }

    fn assistant_read_settings(self: &Rc<Self>) {
        call(self, "settings.get", json!({}), |c, _, res| {
            if let Ok(settings) = res {
                state(|st| st.settings = settings);
                c.assistant_read_models();
                c.assistant_render();
            }
        });
    }

    /// The models another provider than Claude lists (quietly skipped when the list cannot be loaded).
    fn assistant_read_models(self: &Rc<Self>) {
        let (provider, known) = state(|st| (st.settings["aiProvider"].as_str().unwrap_or("anthropic").to_owned(), st.models_for.clone()));
        if provider == "anthropic" || provider == known {
            return;
        }
        call(self, "assistant.models", json!({}), move |c, _, res| {
            state(|st| {
                st.models = res
                    .ok()
                    .and_then(|v| v.as_array().map(|a| a.iter().filter_map(|m| m.as_str().map(str::to_owned)).collect()))
                    .unwrap_or_default();
                st.models_for = provider;
            });
            c.assistant_render();
        });
    }

    // ---- showing ----

    /// Puts the status on the screen.
    pub(crate) fn assistant_render(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let panel = ui.global::<AssistantPanelState>();
        let (ai, company) = self.assistant_names();
        let local = state(|st| st.status.as_ref().is_some_and(|s| s["company"].is_null()));
        panel.set_title(s(self.assistant_t("assistant.title")));
        panel.set_placeholder(s(self.assistant_t("assistant.placeholder")));
        panel.set_setup_body(s(self.cat.t("assistant.setupBody")));
        panel.set_setup_button(s(self.cat.t("assistant.setupButton")));
        panel.set_privacy(s(self.assistant_t(if local { "assistant.privacyLocal" } else { "assistant.privacy" })));
        panel.set_intro(s(self.assistant_t("assistant.intro")));
        panel.set_examples(ModelRc::new(VecModel::from(self.assistant_examples().into_iter().map(s).collect::<Vec<_>>())));
        let (status, failed, hide, open) = state(|st| {
            (st.status.clone(), st.failed.clone(), st.settings["hideAccountNumbers"].as_bool().unwrap_or(true), st.thinking_open.clone())
        });
        let Some(status) = status else {
            panel.set_mode(s(if failed.is_some() { "error" } else { "loading" }));
            panel.set_error(s(failed.unwrap_or_default()));
            panel.set_rows(ModelRc::default());
            panel.set_busy(false);
            panel.set_picker_visible(false);
            return;
        };
        panel.set_mode(s(if status["configured"] == true { "chat" } else { "setup" }));
        let look = rows::Look { cat: &self.cat, ai: &ai, company: &company, hide_numbers: hide, open: &open };
        let messages: Vec<ChatRow> = status["messages"].as_array().into_iter().flatten().map(|m| look.row(m)).collect();
        panel.set_rows(ModelRc::new(VecModel::from(messages)));
        let busy = status["busy"] == true;
        panel.set_busy(busy);
        let activity = &status["activity"];
        panel.set_waiting(activity["kind"] == "approval");
        panel.set_working(s(match activity["kind"].as_str() {
            Some("approval") => self.cat.t("assistant.waitingApproval"),
            Some("tool") => {
                let tool = activity["tool"].as_str().unwrap_or("");
                let key = format!("assistant.tool.{tool}");
                let name = self.cat.t(&key);
                let name = if name == key { tool.replace('_', " ") } else { name };
                self.cat.tv("assistant.thinkingTool", &[("ai", &ai), ("aiCompany", &company), ("tool", &name)])
            }
            _ => self.assistant_t("assistant.thinking"),
        }));
        self.assistant_picker(&ui, &status);
    }

    /// The model (and the effort or reasoning) under the message box, from the settings.
    fn assistant_picker(&self, ui: &App, status: &Value) {
        let panel = ui.global::<AssistantPanelState>();
        let (settings, loaded) = state(|st| (st.settings.clone(), st.models.clone()));
        let text = |k: &str| settings[k].as_str().unwrap_or("").to_owned();
        if settings.is_null() {
            panel.set_picker_visible(false);
            return;
        }
        let index = |ids: &[String], id: &str| ids.iter().position(|i| i == id).map_or(-1, |i| i as i32);
        let (model_ids, models, extra_ids, extras, extra_label, extra_hint);
        if status["provider"] == "anthropic" {
            let chosen = text("chatModel");
            model_ids = claude_models().into_iter().map(str::to_owned).collect::<Vec<_>>();
            models = model_ids.iter().map(|m| model_name(&self.cat, m)).collect::<Vec<_>>();
            extra_ids = claude_efforts(&chosen).into_iter().map(str::to_owned).collect::<Vec<_>>();
            extras = extra_ids.iter().map(|e| effort_option(&self.cat, e)).collect::<Vec<_>>();
            extra_label = self.cat.t("claude.effortLabel");
            extra_hint = String::new();
        } else {
            let preset = preset_for(status["provider"].as_str().unwrap_or(""), None);
            model_ids = model_options(&text("aiChatModel"), &loaded, preset.suggested_models);
            models = model_ids.clone();
            extra_ids = REASONING_LEVELS.into_iter().map(str::to_owned).collect::<Vec<_>>();
            extras = extra_ids.iter().map(|l| reasoning_option(&self.cat, l)).collect::<Vec<_>>();
            extra_label = self.cat.t("assistant.reasoningLabel");
            extra_hint = self.cat.t(if status["reasoningUnsupported"] == true {
                "assistant.reasoningUnsupported"
            } else {
                "assistant.reasoningHint"
            });
        }
        let native = status["provider"] == "anthropic";
        let (model_index, extra_index) = if native {
            (index(&model_ids, &text("chatModel")), index(&extra_ids, &text("chatEffort")))
        } else {
            (index(&model_ids, &text("aiChatModel")), index(&extra_ids, &text("aiReasoning")))
        };
        panel.set_picker_visible(!models.is_empty());
        panel.set_model_options(ModelRc::new(VecModel::from(models.into_iter().map(s).collect::<Vec<_>>())));
        panel.set_model_index(model_index);
        panel.set_extra_options(ModelRc::new(VecModel::from(extras.into_iter().map(s).collect::<Vec<_>>())));
        panel.set_extra_index(extra_index);
        panel.set_extra_label(s(extra_label));
        panel.set_extra_hint(s(extra_hint));
        state(|st| {
            st.model_ids = model_ids;
            st.extra_ids = extra_ids;
        });
    }

    /// The model or the effort was chosen under the message box.
    fn assistant_choose(self: &Rc<Self>, index: usize, extra: bool) {
        let (provider, id) = state(|st| {
            let ids = if extra { &st.extra_ids } else { &st.model_ids };
            (st.status.as_ref().map(|s| s["provider"].as_str().unwrap_or("").to_owned()), ids.get(index).cloned())
        });
        let (Some(provider), Some(id)) = (provider, id) else { return };
        let key = match (provider == "anthropic", extra) {
            (true, false) => "chatModel",
            (true, true) => "chatEffort",
            (false, false) => "aiChatModel",
            (false, true) => "aiReasoning",
        };
        self.assistant_configure(json!({ key: id }));
    }

    /// `assistant.configure`: the settings it answers are the new ones; a refusal puts the lists back as they were.
    fn assistant_configure(self: &Rc<Self>, patch: Value) {
        call(self, "assistant.configure", patch, |c, _, res| {
            match res {
                Ok(settings) => state(|st| st.settings = settings),
                Err(e) => c.toast("error", c.assistant_error(&e)),
            }
            c.assistant_render();
        });
    }

    // ---- what the page shares ----

    /// What the open page says about itself, or `None` for a page that says nothing, while the person allows it.
    fn assistant_page_context(&self) -> Option<Value> {
        let ui = self.ui.upgrade()?;
        if !state(|st| st.settings["pageContextEnabled"].as_bool().unwrap_or(false)) {
            return None;
        }
        let context = match ui.global::<ShellState>().get_page().as_str() {
            "overview" => {
                let ov = ui.global::<Ov>();
                Some(json!({
                    "page": "overview",
                    "filters": { "month": format!("{:04}-{:02}", ov.get_year(), ov.get_month()) },
                    "selectedIds": [],
                    "openId": null,
                    "rows": [],
                }))
            }
            "transactions" => super::transactions::page_context(),
            "budgets" => super::budgets::page_context(),
            "recurring" => super::recurring::page_context(),
            _ => None,
        }?;
        // What the service would refuse is not sent.
        kb_assistant::page_context::parse(&context).map(|_| context)
    }

    /// The line above the message box: what is shared, or that the sharing is paused.
    fn assistant_share_line(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let panel = ui.global::<AssistantPanelState>();
        let Some(context) = self.assistant_page_context() else {
            panel.set_share_visible(false);
            return;
        };
        let shared = !state(|st| st.share_off);
        let page = self.cat.t(&format!("nav.{}", context["page"].as_str().unwrap_or("overview")));
        let rows = context["rows"].as_array().map_or(0, Vec::len);
        let (ai, company) = self.assistant_names();
        let text = if !shared {
            self.cat.t("assistant.lookingPaused")
        } else if rows > 0 {
            self.cat.tn("assistant.lookingRows", Some(rows as i64), &[("page", &page), ("ai", &ai), ("aiCompany", &company)])
        } else {
            self.cat.tv("assistant.looking", &[("page", &page)])
        };
        panel.set_share_visible(true);
        panel.set_share_on(shared);
        panel.set_share_text(s(text));
    }

    // ---- doing ----

    /// A message from the box: sent with the page when that is allowed and on.
    fn assistant_send(self: &Rc<Self>, text: String) {
        if text.is_empty() || state(|st| st.status.as_ref().is_some_and(|s| s["busy"] == true)) {
            return;
        }
        let context = if state(|st| st.share_off) { None } else { self.assistant_page_context() };
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<AssistantPanelState>().set_text(s(""));
        }
        self.assistant_send_text(text, context);
    }

    pub(crate) fn assistant_send_text(self: &Rc<Self>, text: String, context: Option<Value>) {
        let mut input = json!({ "text": text });
        if let Some(context) = context {
            input["pageContext"] = context;
        }
        call(self, "assistant.send", input, move |c, ui, res| match res {
            Ok(status) => on_update(c, &status),
            Err(e) => {
                c.assistant_failed(&e);
                // What was typed comes back when nothing new was typed meanwhile.
                let panel = ui.global::<AssistantPanelState>();
                if panel.get_text().is_empty() {
                    panel.set_text(s(text));
                }
            }
        });
    }

    /// stop, new conversation, approve and decline: the answer is the new status.
    fn assistant_act(self: &Rc<Self>, op: &'static str, input: Value) {
        call(self, op, input, |c, _, res| match res {
            Ok(status) => on_update(c, &status),
            Err(e) => c.assistant_failed(&e),
        });
    }

    /// An operation of the assistant was refused: the person is told, and the status is read again when what was on the screen was
    /// out of date (a request that no longer waits, the assistant that was busy, one that is not set up or is switched off).
    fn assistant_failed(self: &Rc<Self>, e: &AppError) {
        self.toast("error", self.assistant_error(e));
        if matches!(
            e.code.as_str(),
            "assistant.busy" | "assistant.no_confirm" | "assistant.no_key" | "assistant.bad_url" | "assistant.no_model"
        ) {
            self.assistant_read_status();
        }
    }
}
