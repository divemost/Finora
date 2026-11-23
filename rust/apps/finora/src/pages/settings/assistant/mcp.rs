//! The Claude apps of Settings -> Assistant (McpRows of SettingsClaude.tsx, ClaudeApps.tsx): the switch for Claude Desktop and Claude
//! Code connected over MCP, whether Kasboek is added to each of them, and the buttons that add or remove it (`mcp.setupStatus`,
//! `mcp.desktopRunning/desktopAdd/desktopRemove`, `mcp.codeAdd/codeRemove`). Adding to Claude Desktop asks first, and says so while
//! Claude Desktop is still open (it would undo the change when it quits).
//!
//! Not here yet (batch M2): when each app last reached Kasboek (`mcp.clients`) and the approval of the changes they ask for
//! (`mcp.respond`, the request dialog); the card says so with the "not available" text. "Copy" of the manual setup is the text
//! selected by hand (Slint has no clipboard here).
use super::state as super_state;
use crate::app::{s, with, Ctl};
use crate::pages::settings::transfer::call;
use crate::{App, AssistantSettingsState, McpApp};
use serde_json::{json, Value};
use slint::{ComponentHandle, Timer, TimerMode};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

/// How often Claude Desktop is looked for while the question to add Kasboek is open.
const POLL: Duration = Duration::from_millis(2500);

struct St {
    status: Value,
    /// Claude Desktop is running (only asked while the question is open).
    running: bool,
}

thread_local! {
    static STATE: RefCell<St> = const { RefCell::new(St { status: Value::Null, running: false }) };
    static TIMER: Timer = Timer::default();
}

fn state<R>(f: impl FnOnce(&mut St) -> R) -> R {
    STATE.with(|st| f(&mut st.borrow_mut()))
}

pub(super) fn wire(ui: &App) {
    let st = ui.global::<AssistantSettingsState>();
    st.on_mcp_toggled(|on| with(|c| c.mcp_toggle(on)));
    st.on_desktop_clicked(|which| with(|c| c.mcp_desktop_ask(which.as_str())));
    st.on_code_clicked(|which| {
        with(|c| match which.as_str() {
            "remove" => c.mcp_act("mcp.codeRemove", "mcp.removedCode"),
            _ => c.mcp_act("mcp.codeAdd", "mcp.codeAdded"),
        })
    });
    st.on_desktop_confirmed(|| {
        with(|c| {
            if c.mcp_dialog() == "remove" {
                c.mcp_act("mcp.desktopRemove", "mcp.removedDesktop");
            } else {
                c.mcp_act("mcp.desktopAdd", "mcp.addedDesktop");
            }
        })
    });
    st.on_desktop_cancel(|| with(|c| c.mcp_close_dialog()));
}

/// The tab is opened: when the switch is on, the state of the two apps is read.
pub(super) fn read(ctl: &Rc<Ctl>, enabled: bool) {
    let Some(ui) = ctl.ui.upgrade() else { return };
    ui.global::<AssistantSettingsState>().set_mcp_enabled(enabled);
    if enabled {
        ctl.mcp_read();
    } else {
        ui.global::<AssistantSettingsState>().set_mcp_visible(false);
    }
}

/// The app locks: the dialog closes and the state is forgotten.
pub(super) fn on_lock(ui: &App) {
    TIMER.with(Timer::stop);
    let st = ui.global::<AssistantSettingsState>();
    st.set_desktop_dialog(s(""));
    st.set_mcp_visible(false);
    state(|st| *st = St { status: Value::Null, running: false });
}

fn app(label: String, hint: String, entry: &Value, state_key: &str, cat: &kb_i18n::Catalog, add: &str, update: &str) -> McpApp {
    if entry.is_null() {
        return McpApp { label: label.into(), hint: hint.into(), available: false, ..McpApp::default() };
    }
    let current = entry[state_key].as_str().unwrap_or("absent");
    McpApp {
        label: label.into(),
        hint: hint.into(),
        available: true,
        state_text: cat.t(&format!("mcp.state.{current}")).into(),
        tone: match current {
            "current" => "accent",
            "outdated" => "warning",
            _ => "neutral",
        }
        .into(),
        add_text: cat.t(if current == "outdated" { update } else { add }).into(),
        add_visible: current != "current",
        remove_visible: current != "absent",
    }
}

/// `quote` of McpRows: a path with spaces is put in quotes.
fn quote(part: &str) -> String {
    if part.chars().any(char::is_whitespace) {
        format!("\"{part}\"")
    } else {
        part.to_owned()
    }
}

/// The entry for the settings file of Claude Desktop, and the command for Claude Code, as the manual setup shows them.
pub(super) fn manual(entry: &Value) -> (String, String) {
    let json = serde_json::to_string_pretty(&json!({ "mcpServers": { "kasboek": entry } })).unwrap_or_default();
    let parts = std::iter::once(entry["command"].as_str().unwrap_or(""))
        .chain(entry["args"].as_array().into_iter().flatten().filter_map(Value::as_str));
    let command = format!("claude mcp add --scope user kasboek -- {}", parts.map(quote).collect::<Vec<_>>().join(" "));
    (json, command)
}

impl Ctl {
    fn mcp_dialog(&self) -> String {
        self.ui.upgrade().map(|ui| ui.global::<AssistantSettingsState>().get_desktop_dialog().to_string()).unwrap_or_default()
    }

    fn mcp_read(self: &Rc<Self>) {
        call(self, "mcp.setupStatus", json!({}), |c, _, res| {
            if let Ok(status) = res {
                state(|st| st.status = status);
                c.mcp_render();
            }
        });
    }

    fn mcp_render(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let status = state(|st| st.status.clone());
        let st = ui.global::<AssistantSettingsState>();
        if status.is_null() {
            st.set_mcp_visible(false);
            return;
        }
        let cat = &self.cat;
        let path = |v: &Value| v.as_str().unwrap_or("").to_owned();
        let desktop = &status["desktop"];
        let code = &status["code"];
        st.set_desktop(app(
            cat.t("mcp.desktopLabel"),
            if desktop.is_null() { cat.t("mcp.desktopUnavailable") } else { path(&desktop["configPath"]) },
            desktop,
            "state",
            cat,
            "mcp.addDesktop",
            "mcp.update",
        ));
        st.set_code(app(
            cat.t("mcp.codeLabel"),
            if code.is_null() { cat.t("mcp.codeNotFound") } else { path(&code["path"]) },
            code,
            "state",
            cat,
            "mcp.addCode",
            "mcp.update",
        ));
        st.set_mcp_warning(s(if status["helperFound"] == false { cat.t("mcp.helperMissing") } else { String::new() }));
        st.set_mcp_bridge(s(match status["bridgeError"].as_str() {
            Some(e) => cat.tv("mcp.bridgeError", &[("error", e)]),
            None => String::new(),
        }));
        st.set_mcp_pending(s(cat.tv("native.opNotPorted", &[("op", "mcp.clients, mcp.respond")])));
        st.set_mcp_note(s(cat.t("mcp.note")));
        let (entry, command) = manual(&status["entry"]);
        st.set_manual_desktop(s(entry));
        st.set_manual_code(s(command));
        st.set_mcp_visible(true);
    }

    /// The switch "Claude Desktop & Claude Code (MCP)".
    fn mcp_toggle(self: &Rc<Self>, on: bool) {
        call(self, "assistant.configure", json!({ "mcpEnabled": on }), move |c, ui, res| match res {
            Ok(settings) => {
                super_state(|st| st.settings = settings);
                read(c, on);
            }
            Err(e) => {
                ui.global::<AssistantSettingsState>().set_mcp_enabled(!on);
                c.toast("error", c.assistant_error(&e));
            }
        });
    }

    /// The question before Kasboek is added to Claude Desktop or taken out.
    fn mcp_desktop_ask(self: &Rc<Self>, which: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let status = state(|st| st.status.clone());
        let cat = &self.cat;
        let add = which != "remove";
        let st = ui.global::<AssistantSettingsState>();
        st.set_desktop_title(s(cat.t(if add { "mcp.addTitle" } else { "mcp.removeTitle" })));
        st.set_desktop_body(s(cat.t(if add { "mcp.addBody" } else { "mcp.removeBody" })));
        st.set_desktop_path(s(status["desktop"]["configPath"].as_str().unwrap_or("")));
        st.set_desktop_entry(s(if add {
            serde_json::to_string_pretty(&json!({ "kasboek": status["entry"] })).unwrap_or_default()
        } else {
            String::new()
        }));
        st.set_desktop_busy(false);
        state(|st| st.running = false);
        self.mcp_running_text(&ui, add);
        st.set_desktop_dialog(s(if add { "add" } else { "remove" }));
        if add {
            self.mcp_check_running();
            TIMER.with(|t| t.start(TimerMode::Repeated, POLL, || with(|c| c.mcp_check_running())));
        }
    }

    /// Whether Claude Desktop is open: the warning and the text of the button follow.
    fn mcp_check_running(self: &Rc<Self>) {
        call(self, "mcp.desktopRunning", json!({}), |c, ui, res| {
            let running = res.is_ok_and(|v| v["running"] == true);
            if c.mcp_dialog() == "add" {
                state(|st| st.running = running);
                c.mcp_running_text(ui, true);
            }
        });
    }

    fn mcp_running_text(&self, ui: &App, add: bool) {
        let running = state(|st| st.running) && add;
        let st = ui.global::<AssistantSettingsState>();
        st.set_desktop_running(s(if running { self.cat.t("mcp.desktopOpen") } else { String::new() }));
        st.set_desktop_confirm(s(self.cat.t(if !add {
            "mcp.remove"
        } else if running {
            "mcp.addAnyway"
        } else {
            "mcp.confirmAdd"
        })));
    }

    fn mcp_close_dialog(&self) {
        TIMER.with(Timer::stop);
        if let Some(ui) = self.ui.upgrade() {
            let st = ui.global::<AssistantSettingsState>();
            st.set_desktop_dialog(s(""));
            st.set_desktop_busy(false);
        }
    }

    /// One of the buttons that change a file of a Claude app: the person is told what happened and the state is read again.
    fn mcp_act(self: &Rc<Self>, op: &'static str, done: &'static str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<AssistantSettingsState>();
        st.set_desktop_busy(true);
        st.set_mcp_busy(true);
        call(self, op, json!({}), move |c, ui, res| {
            let st = ui.global::<AssistantSettingsState>();
            st.set_mcp_busy(false);
            match res {
                Ok(_) => c.toast("info", c.cat.t(done)),
                Err(e) => c.toast("error", c.err_text(&e)),
            }
            c.mcp_close_dialog();
            c.mcp_read();
        });
    }
}
