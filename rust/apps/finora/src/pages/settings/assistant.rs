//! Settings -> Assistant (SettingsClaude.tsx, ModelPicker.tsx): the switch for the whole assistant, the provider with its address, API
//! key and models, the page the assistant may look at, and what it may do by itself. The Claude apps (MCP) are in `assistant/mcp.rs`.
//! The service does the work (`assistant.*`, `settings.update`); this file turns the settings into rows and the person's choices
//! back into operations. The API key is a secret: it lives in the field of its dialog only, goes to `assistant.setKey` and is
//! wiped from the field when the answer is here (or the dialog closes, or the app locks); it is never logged and never in a toast.
//!
//! Intentional differences from SettingsClaude.tsx:
//! - A model is picked from a list with a last row that lets the person type a name; the renderer's combobox filters as you type.
//! - A wrong key or a failing address is said inside its dialog, not in a toast (the dialog stays open, as in the renderer).
//! - The model lists are asked for with the reload button only, as in the renderer; a list stays for a minute.
//! - "Claude Desktop was removed again" (the warning after Claude Desktop rewrote its settings) is not shown.
mod mcp;
#[cfg(test)]
mod tests;

use super::transfer::call;
use crate::app::{s, with, Ctl};
use crate::pages::assistant::{claude_efforts, claude_models, effort_level, model_name, model_options, reasoning_level, REASONING_LEVELS};
use crate::pages::transactions::strings;
use crate::{AiRow, App, AssistantSettingsState, ShellState};
use kb_assistant::permissions::PERMISSION_KINDS;
use kb_assistant::providers::{custom_providers, is_custom_id, preset_for, provider_gap, resolve_provider, Gap};
use kb_assistant::Secret;
use kb_i18n::Catalog;
use serde_json::{json, Map, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// `PROVIDER_IDS`: the built-in providers in the order of the list.
const BUILTIN: [&str; 10] =
    ["anthropic", "mistral", "groq", "deepseek", "ollama", "lmstudio", "openrouter", "together", "fireworks", "gemini"];
/// `PERMISSION_MODES`.
const MODES: [&str; 4] = ["ask", "smart", "trust", "custom"];
/// The changes of more than this many transactions always ask (`BULK_LIMIT`).
const BULK_LIMIT: usize = kb_assistant::permissions::BULK_LIMIT;
/// A model list that was loaded stays for this long when the person comes back to its provider.
const MODELS_KEPT: Duration = Duration::from_secs(60);

/// The values behind the rows with a list, by the key of the row.
type Choices = Vec<(String, Vec<String>)>;

/// What the model line says about the list.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Found {
    Nothing,
    Count(usize),
    Failed(String),
}

struct St {
    settings: Value,
    /// `assistant.status`: the key hint and the provider in use.
    status: Value,
    /// The values behind the rows of the lists, by the key of the row.
    choices: Vec<(String, Vec<String>)>,
    provider_ids: Vec<String>,
    models: Vec<String>,
    found: Found,
    loading: bool,
    /// The provider (and address) the list on screen belongs to, the lists loaded before and a counter of the requests.
    models_key: String,
    kept: HashMap<String, (Vec<String>, Instant)>,
    request: u64,
    /// The provider the key dialog is for.
    key_for: String,
}

thread_local! {
    static STATE: RefCell<St> = RefCell::new(St {
        settings: Value::Null,
        status: Value::Null,
        choices: Vec::new(),
        provider_ids: Vec::new(),
        models: Vec::new(),
        found: Found::Nothing,
        loading: false,
        models_key: String::new(),
        kept: HashMap::new(),
        request: 0,
        key_for: String::new(),
    });
}

fn state<R>(f: impl FnOnce(&mut St) -> R) -> R {
    STATE.with(|st| f(&mut st.borrow_mut()))
}

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let st = ui.global::<AssistantSettingsState>();
    st.on_enabled_toggled(|on| with(|c| c.ai_set_enabled(on)));
    st.on_row_select(|key, i| with(|c| c.ai_select(&key, i as usize)));
    st.on_row_switch(|key, on| with(|c| c.ai_switch(&key, on)));
    st.on_row_text(|key, text| with(|c| c.ai_text(&key, text.trim())));
    st.on_row_reload(|key| with(|c| c.ai_load_models(&key)));
    st.on_key_clicked(|| with(|c| c.ai_key_open()));
    st.on_key_clear(|| with(|c| c.ai_key_clear()));
    st.on_key_submit(|| with(|c| c.ai_key_submit()));
    st.on_key_cancel(|| with(|c| c.ai_key_close()));
    st.on_get_key(|| with(|c| c.ai_get_key()));
    st.on_remove_clicked(|| with(|c| c.ai_remove_ask()));
    st.on_remove_confirmed(|| with(|c| c.ai_remove_confirmed()));
    st.on_add_submit(|| with(|c| c.ai_add_submit()));
    st.on_add_cancel(|| with(|c| c.ai_add_close()));
    mcp::wire(ui);
}

/// The tab is opened: the settings and the state of the assistant are read.
pub fn show(ctl: &Ctl, ui: &App) {
    ui.global::<AssistantSettingsState>().set_description(s(ctl.cat.t("ai.hint")));
    with(|c| c.ai_read());
}

/// Something changed while Settings is open (also the switch of the assistant, from the tray or another window): read again.
pub fn on_data_changed(ctl: &Rc<Ctl>, ui: &App) {
    if ui.global::<ShellState>().get_page() == "settings" {
        ctl.ai_read();
    }
}

/// The app locks: what was typed for a key is dropped, the dialogs close.
pub fn on_lock(ui: &App) {
    ai_wipe(ui);
    let st = ui.global::<AssistantSettingsState>();
    st.set_key_open(false);
    st.set_add_open(false);
    st.set_remove_open(false);
    mcp::on_lock(ui);
    state(|st| {
        st.settings = Value::Null;
        st.status = Value::Null;
        st.models.clear();
        st.kept.clear();
        st.found = Found::Nothing;
    });
}

/// What the key dialogs hold is dropped.
fn ai_wipe(ui: &App) {
    let st = ui.global::<AssistantSettingsState>();
    st.set_key(s(""));
    st.set_add_key(s(""));
}

/// The status of the assistant changed (a key was set or removed, the provider changed): the rows follow.
pub(crate) fn status_changed(ctl: &Ctl, status: &Value) {
    state(|st| st.status = status.clone());
    ctl.ai_render();
}

// ---- what the rows say, apart from the screen ----

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_owned()
}

fn row(kind: &str, key: &str, label: String, hint: String) -> AiRow {
    AiRow {
        kind: kind.into(),
        key: key.into(),
        label: label.into(),
        hint: hint.into(),
        enabled: true,
        index: -1,
        type_index: -1,
        ..AiRow::default()
    }
}

/// The provider's name in the list: "Ollama · on your computer" for the ones that run here.
fn provider_name(cat: &Catalog, id: &str, name: Option<&str>) -> String {
    let preset = preset_for(id, name);
    if !is_custom_id(id) && preset.company.is_none() {
        format!("{} · {}", preset.name, cat.t("ai.local"))
    } else {
        preset.name
    }
}

/// What the screen shows of the provider: its list, its lines and the keys behind the rows.
struct Look<'a> {
    cat: &'a Catalog,
    settings: &'a Value,
    status: &'a Value,
    models: &'a [String],
    found: &'a Found,
    loading: bool,
}

/// The rows of the provider card, the values behind the rows with a list, and the ids of the provider list.
fn provider_rows(l: &Look) -> (Vec<AiRow>, Choices, Vec<String>) {
    let (cat, settings) = (l.cat, l.settings);
    let id = settings["aiProvider"].as_str().unwrap_or("anthropic").to_owned();
    let saved_name = settings["aiProviders"][id.as_str()]["name"].as_str();
    let preset = preset_for(&id, saved_name);
    let native = id == "anthropic";
    let custom = is_custom_id(&id);
    let key_hint = (l.status["provider"] == id.as_str()).then(|| l.status["keyHint"].as_str()).flatten().filter(|h| !h.is_empty());
    let resolved = settings.as_object().map(|o| resolve_provider(o, None));
    let gap = match (&resolved, native) {
        (Some(r), false) => provider_gap(r, key_hint.map(|h| Secret::new(h.to_owned())).as_ref()),
        _ => None,
    };
    let warn = |g: Gap| {
        if gap == Some(g) {
            cat.tv(
                match g {
                    Gap::Key => "ai.gap.key",
                    Gap::Url => "ai.gap.url",
                    Gap::Model => "ai.gap.model",
                },
                &[("name", &preset.name)],
            )
        } else {
            String::new()
        }
    };
    let mut rows: Vec<AiRow> = Vec::new();
    let mut choices: Vec<(String, Vec<String>)> = Vec::new();

    // The provider.
    let mut ids: Vec<String> = BUILTIN.iter().map(|b| (*b).to_owned()).collect();
    let mut names: Vec<String> = BUILTIN.iter().map(|b| provider_name(cat, b, None)).collect();
    for p in custom_providers(settings.as_object().unwrap_or(&Map::new())) {
        names.push(p.name);
        ids.push(p.id);
    }
    names.push(cat.t("ai.addProvider"));
    let mut r = row(
        "select",
        "provider",
        cat.t("ai.provider"),
        match preset.company {
            Some(company) => cat.tv("ai.providerCloud", &[("company", company)]),
            None => cat.t("ai.providerLocal"),
        },
    );
    r.width = 256.0;
    r.index = ids.iter().position(|i| *i == id).map_or(-1, |i| i as i32);
    r.options = strings(names);
    rows.push(r);

    if custom {
        let mut r = row("name", "name", cat.t("ai.providerName"), cat.t("ai.providerNameHint"));
        r.width = 256.0;
        r.value = saved_name.unwrap_or(&preset.name).into();
        rows.push(r);
    }
    if preset.editable_url {
        let hint = if custom { cat.t("ai.baseUrlCustomHint") } else { cat.tv("ai.baseUrlLocalHint", &[("url", preset.base_url)]) };
        let mut r = row("text", "url", cat.t("ai.baseUrl"), hint);
        r.warn = warn(Gap::Url).into();
        r.width = 288.0;
        r.placeholder = if preset.base_url.is_empty() { "https://…/v1".into() } else { preset.base_url.into() };
        r.value = text(settings, "aiBaseUrl").into();
        rows.push(r);
    }
    if preset.needs_key || custom {
        let hint = if native {
            cat.t("claude.apiKeyHint")
        } else if preset.needs_key {
            cat.tv("ai.keyHint", &[("name", &preset.name)])
        } else {
            cat.t("ai.keyOptional")
        };
        let mut r = row("key", "key", cat.t("claude.apiKey"), hint);
        if !native {
            r.warn = warn(Gap::Key).into();
        }
        r.checked = key_hint.is_some();
        r.value = match key_hint {
            Some(h) => cat.tv("claude.keySet", &[("hint", h)]),
            None => cat.t("claude.keyNotSet"),
        }
        .into();
        r.action = cat.t(if key_hint.is_some() { "claude.replaceKey" } else { "claude.addKey" }).into();
        rows.push(r);
    }

    // The models.
    let pdf_model = resolved.as_ref().map_or(String::new(), |r| r.pdf_model.clone());
    let list_status = |no_list: bool| -> (String, bool) {
        match l.found {
            Found::Failed(why) => (why.clone(), true),
            _ if no_list => (cat.t("ai.noModelList"), false),
            Found::Count(n) => (cat.tn("ai.modelsLoaded", Some(*n as i64), &[]), false),
            Found::Nothing if !l.models.is_empty() => (String::new(), false),
            Found::Nothing => (cat.t("ai.reloadHint"), false),
        }
    };
    let loaded: Vec<String> = if native { claude_models().into_iter().map(str::to_owned).collect() } else { l.models.to_vec() };
    let model_row = |key: &str,
                     label: String,
                     hint: String,
                     warn: String,
                     value: String,
                     placeholder: String,
                     empty: Option<String>,
                     choices: &mut Vec<(String, Vec<String>)>| {
        let suggested = preset.suggested_models;
        let no_list = loaded.is_empty() && suggested.is_empty();
        let mut values: Vec<String> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        if let Some(empty) = &empty {
            values.push(String::new());
            names.push(empty.clone());
        }
        if !no_list {
            for m in model_options(&value, &loaded, suggested) {
                values.push(m.clone());
                names.push(m);
            }
        }
        let mut r = row("model", key, label, hint);
        r.warn = warn.into();
        r.value = value.clone().into();
        r.placeholder = empty.clone().unwrap_or(placeholder).into();
        r.index = values.iter().position(|v| *v == value).map_or(-1, |i| i as i32);
        r.type_index = names.len() as i32;
        if !no_list {
            names.push(cat.t("ai.typeModel"));
            r.options = strings(names);
        }
        if !native {
            let (status, bad) = list_status(no_list && !matches!(l.found, Found::Failed(_)));
            r.status = status.into();
            r.status_bad = bad;
        }
        r.loading = l.loading;
        choices.push((key.to_owned(), values));
        r
    };
    let select = |key: &str,
                  label: String,
                  hint: String,
                  sub: bool,
                  width: f32,
                  values: Vec<String>,
                  names: Vec<String>,
                  current: &str,
                  choices: &mut Vec<(String, Vec<String>)>| {
        let mut r = row("select", key, label, hint);
        r.sub = sub;
        r.width = width;
        r.index = values.iter().position(|v| v == current).map_or(-1, |i| i as i32);
        r.options = strings(names);
        choices.push((key.to_owned(), values));
        r
    };
    let efforts = |cat: &Catalog, model: &str| -> (Vec<String>, Vec<String>) {
        let values: Vec<String> = claude_efforts(model).into_iter().map(str::to_owned).collect();
        let names = values.iter().map(|e| effort_level(cat, e)).collect();
        (values, names)
    };
    let reasoning = |cat: &Catalog| -> (Vec<String>, Vec<String>) {
        (REASONING_LEVELS.iter().map(|l| (*l).to_owned()).collect(), REASONING_LEVELS.iter().map(|l| reasoning_level(cat, l)).collect())
    };
    let pdf_label = if pdf_model.is_empty() {
        cat.tv("ai.defaultModel", &[("model", "")])
    } else if native {
        cat.tv("ai.defaultModel", &[("model", &model_name(cat, &pdf_model))])
    } else {
        cat.tv("ai.defaultModel", &[("model", &pdf_model)])
    };
    let pdf_hint = cat.t("ai.pdfDesc");
    if native {
        let models: Vec<String> = claude_models().into_iter().map(str::to_owned).collect();
        let names: Vec<String> = models.iter().map(|m| model_name(cat, m)).collect();
        let (chat, csv) = (text(settings, "chatModel"), text(settings, "csvModel"));
        rows.push(select(
            "chatModel",
            cat.t("claude.chat"),
            cat.t("claude.chatHint"),
            false,
            208.0,
            models.clone(),
            names.clone(),
            &chat,
            &mut choices,
        ));
        let (v, n) = efforts(cat, &chat);
        rows.push(select(
            "chatEffort",
            cat.t("claude.effortLabel"),
            String::new(),
            true,
            160.0,
            v,
            n,
            &text(settings, "chatEffort"),
            &mut choices,
        ));
        rows.push(select("csvModel", cat.t("claude.csv"), cat.t("claude.csvHint"), false, 208.0, models, names, &csv, &mut choices));
        let (v, n) = efforts(cat, &csv);
        rows.push(select(
            "csvEffort",
            cat.t("claude.effortLabel"),
            String::new(),
            true,
            160.0,
            v,
            n,
            &text(settings, "csvEffort"),
            &mut choices,
        ));
        rows.push(model_row(
            "aiPdfModel",
            cat.t("ai.pdfTitle"),
            pdf_hint,
            String::new(),
            text(settings, "aiPdfModel"),
            String::new(),
            Some(pdf_label),
            &mut choices,
        ));
        rows.push(row("note", "note", String::new(), cat.t("claude.privacy")));
    } else {
        let first = preset.suggested_models.first().copied().unwrap_or("");
        let chat = text(settings, "aiChatModel");
        let warn_model = warn(Gap::Model);
        rows.push(model_row(
            "aiChatModel",
            cat.t("ai.chatTitle"),
            cat.t("ai.chatDesc"),
            warn_model.clone(),
            chat.clone(),
            first.to_owned(),
            None,
            &mut choices,
        ));
        let (v, n) = reasoning(cat);
        rows.push(select(
            "aiReasoning",
            cat.t("assistant.reasoningLabel"),
            cat.t("assistant.reasoningHint"),
            true,
            160.0,
            v,
            n,
            &text(settings, "aiReasoning"),
            &mut choices,
        ));
        let same = cat.tv("ai.sameAsChat", &[("model", if chat.is_empty() { first } else { &chat })]);
        rows.push(model_row(
            "aiCsvModel",
            cat.t("ai.fileTitle"),
            cat.t("ai.fileDesc"),
            String::new(),
            text(settings, "aiCsvModel"),
            String::new(),
            Some(same),
            &mut choices,
        ));
        let (v, n) = reasoning(cat);
        rows.push(select(
            "aiCsvReasoning",
            cat.t("assistant.reasoningLabel"),
            cat.t("assistant.reasoningHint"),
            true,
            160.0,
            v,
            n,
            &text(settings, "aiCsvReasoning"),
            &mut choices,
        ));
        let warn_pdf = if pdf_model.is_empty() { warn_model } else { String::new() };
        rows.push(model_row(
            "aiPdfModel",
            cat.t("ai.pdfTitle"),
            pdf_hint,
            warn_pdf,
            text(settings, "aiPdfModel"),
            String::new(),
            Some(pdf_label),
            &mut choices,
        ));
        rows.push(row("note", "note", String::new(), cat.t("ai.note")));
    }
    let mut r = row("switch", "pageContext", cat.t("assistant.pageContext"), cat.t("assistant.pageContextHint"));
    r.checked = settings["pageContextEnabled"].as_bool().unwrap_or(false);
    rows.push(r);
    (rows, choices, ids)
}

/// The rows of the permissions card, with the values behind them.
fn permission_rows(cat: &Catalog, settings: &Value) -> (Vec<AiRow>, Choices) {
    let p = &settings["permissions"];
    let mode = p["mode"].as_str().filter(|m| MODES.contains(m)).unwrap_or("ask");
    let effective = effective_rules(p);
    let mut rows = Vec::new();
    let mut choices = Vec::new();
    let mut r = row(
        "select",
        "mode",
        cat.t("permissions.mode"),
        cat.tv(&format!("permissions.modeHint.{mode}"), &[("limit", &BULK_LIMIT.to_string())]),
    );
    r.width = 256.0;
    r.index = MODES.iter().position(|m| *m == mode).map_or(-1, |i| i as i32);
    r.options = strings(MODES.iter().map(|m| cat.t(&format!("permissions.modes.{m}"))));
    choices.push(("mode".to_owned(), MODES.iter().map(|m| (*m).to_owned()).collect()));
    rows.push(r);
    if mode == "trust" {
        rows.push(row("note", "note", String::new(), cat.t("permissions.trustNote")));
    }
    for (kind, _, _) in PERMISSION_KINDS {
        let key = format!("kind.{kind}");
        let mut r = row("select", &key, cat.t(&format!("permissions.kind.{kind}")), cat.t(&format!("permissions.kindHint.{kind}")));
        r.width = 192.0;
        r.enabled = mode == "custom";
        let current = effective.iter().find(|(k, _)| k == kind).map_or("ask", |(_, v)| v.as_str());
        r.index = i32::from(current == "allow");
        r.options = strings([cat.t("permissions.ask"), cat.t("permissions.allow")]);
        choices.push((key, vec!["ask".to_owned(), "allow".to_owned()]));
        rows.push(r);
    }
    let mut r = row("switch", "mcpAlwaysAsk", cat.t("permissions.mcp"), cat.t("permissions.mcpHint"));
    r.checked = p["mcpAlwaysAsk"].as_bool().unwrap_or(true);
    rows.push(r);
    (rows, choices)
}

/// What a mode allows (`presetRules`): ask = nothing, smart = the low-risk kinds, trust = everything; "custom" starts from "ask"
/// and takes what the person set.
fn effective_rules(p: &Value) -> Vec<(String, String)> {
    let mode = p["mode"].as_str().unwrap_or("ask");
    PERMISSION_KINDS
        .iter()
        .map(|(kind, _, high)| {
            let preset = if mode == "trust" || (mode == "smart" && !high) { "allow" } else { "ask" };
            let rule = if mode == "custom" {
                p["rules"][*kind].as_str().filter(|r| ["ask", "allow"].contains(r)).unwrap_or("ask")
            } else {
                preset
            };
            ((*kind).to_owned(), rule.to_owned())
        })
        .collect()
}

/// The permissions the person's choice makes (`save` of PermissionsSection): a kind turns the mode to "custom"; "custom" starts
/// from what the mode before allowed.
fn next_permissions(p: &Value, change: &str, value: &str) -> Value {
    let rules: Map<String, Value> = effective_rules(p).into_iter().map(|(k, v)| (k, Value::String(v))).collect();
    let mut mode = p["mode"].as_str().unwrap_or("ask").to_owned();
    let mut shown = rules.clone();
    let mut always_ask = p["mcpAlwaysAsk"].as_bool().unwrap_or(true);
    let mut stored = p["rules"].as_object().cloned().unwrap_or_default();
    match change {
        "mode" => {
            mode = value.to_owned();
            if mode == "custom" {
                stored = shown;
            }
        }
        "mcpAlwaysAsk" => always_ask = value == "true",
        kind => {
            mode = "custom".to_owned();
            shown.insert(kind.to_owned(), Value::String(value.to_owned()));
            stored = shown;
        }
    }
    json!({ "mode": mode, "rules": stored, "mcpAlwaysAsk": always_ask })
}

// ---- the screen ----

impl Ctl {
    /// The settings and the status are read; what the rows need is then drawn.
    pub(crate) fn ai_read(self: &Rc<Self>) {
        call(self, "settings.get", json!({}), |c, ui, res| {
            if let Ok(settings) = res {
                let st = ui.global::<AssistantSettingsState>();
                st.set_enabled(settings["assistantEnabled"].as_bool().unwrap_or(true));
                st.set_loaded(true);
                let mcp_on = settings["mcpEnabled"].as_bool().unwrap_or(false);
                state(|st| st.settings = settings);
                c.ai_render();
                mcp::read(c, mcp_on);
            }
        });
        call(self, "assistant.status", json!({}), |c, _, res| {
            // Switched off: the status is refused, and the rows are those of nothing set up.
            state(|st| st.status = res.unwrap_or(Value::Null));
            c.ai_render();
        });
    }

    pub(crate) fn ai_render(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let settings = state(|st| st.settings.clone());
        if settings.is_null() {
            return;
        }
        // The list belongs to a provider and its address: another one is not shown.
        let key = format!("{}|{}", settings["aiProvider"].as_str().unwrap_or(""), settings["aiBaseUrl"].as_str().unwrap_or(""));
        state(|st| {
            if st.models_key != key {
                st.request += 1;
                st.loading = false;
                st.models_key = key.clone();
                let kept = st.kept.get(&key).filter(|(_, at)| at.elapsed() < MODELS_KEPT).map(|(list, _)| list.clone());
                st.found = kept.as_ref().map_or(Found::Nothing, |l| Found::Count(l.len()));
                st.models = kept.unwrap_or_default();
            }
        });
        let (status, models, found, loading) = state(|st| (st.status.clone(), st.models.clone(), st.found.clone(), st.loading));
        let look = Look { cat: &self.cat, settings: &settings, status: &status, models: &models, found: &found, loading };
        let (provider, mut choices, ids) = provider_rows(&look);
        let (permissions, more) = permission_rows(&self.cat, &settings);
        choices.extend(more);
        state(|st| {
            st.choices = choices;
            st.provider_ids = ids;
        });
        let st = ui.global::<AssistantSettingsState>();
        st.set_provider_rows(ModelRc::new(VecModel::from(provider)));
        st.set_permission_rows(ModelRc::new(VecModel::from(permissions)));
    }

    /// `assistant.configure` with a patch: the settings it answers are the new ones; a refusal is said and the rows go back.
    fn ai_configure(self: &Rc<Self>, patch: Value) {
        call(self, "assistant.configure", patch, |c, _, res| {
            match res {
                Ok(settings) => state(|st| st.settings = settings),
                Err(e) => c.toast("error", c.assistant_error(&e)),
            }
            c.ai_render();
            // The panel's model and the key's state follow.
            c.assistant_read_status();
        });
    }

    /// An answer that is the new settings (`assistant.addProvider`, `renameProvider`, `removeProvider`).
    fn ai_settings_answer(self: &Rc<Self>, op: &'static str, input: Value) {
        call(self, op, input, |c, _, res| {
            match res {
                Ok(settings) => state(|st| st.settings = settings),
                Err(e) => c.toast("error", c.assistant_error(&e)),
            }
            c.ai_render();
            c.assistant_read_status();
        });
    }

    fn ai_set_enabled(self: &Rc<Self>, on: bool) {
        call(self, "settings.update", json!({ "assistantEnabled": on }), move |c, ui, res| match res {
            Ok(settings) => {
                state(|st| st.settings = settings);
                c.ai_read();
            }
            Err(e) => {
                ui.global::<AssistantSettingsState>().set_enabled(!on);
                c.toast("error", c.err_text(&e));
            }
        });
    }

    /// A choice in a list of the provider or permissions card.
    fn ai_select(self: &Rc<Self>, key: &str, index: usize) {
        let (value, settings, providers) = state(|st| {
            (
                st.choices.iter().find(|(k, _)| k == key).and_then(|(_, v)| v.get(index).cloned()),
                st.settings.clone(),
                st.provider_ids.clone(),
            )
        });
        match key {
            // The last row of the provider list adds a provider.
            "provider" if index == providers.len() => {
                if let Some(ui) = self.ui.upgrade() {
                    let st = ui.global::<AssistantSettingsState>();
                    st.set_add_name(s(""));
                    st.set_add_url(s(""));
                    st.set_add_chat(s(""));
                    st.set_add_csv(s(""));
                    st.set_add_key(s(""));
                    st.set_add_error(s(""));
                    st.set_add_open(true);
                }
                self.ai_render();
            }
            "provider" => {
                if let Some(id) = providers.get(index) {
                    self.ai_configure(json!({ "aiProvider": id }));
                }
            }
            "mode" => {
                if let Some(mode) = value {
                    self.ai_configure(json!({ "permissions": next_permissions(&settings["permissions"], "mode", &mode) }));
                }
            }
            k if k.starts_with("kind.") => {
                if let Some(rule) = value {
                    self.ai_configure(json!({ "permissions": next_permissions(&settings["permissions"], &k["kind.".len()..], &rule) }));
                }
            }
            k => {
                if let Some(value) = value {
                    self.ai_configure(json!({ k: value }));
                }
            }
        }
    }

    fn ai_switch(self: &Rc<Self>, key: &str, on: bool) {
        match key {
            "pageContext" => self.ai_configure(json!({ "pageContextEnabled": on })),
            "mcpAlwaysAsk" => {
                let settings = state(|st| st.settings.clone());
                self.ai_configure(json!({ "permissions": next_permissions(&settings["permissions"], "mcpAlwaysAsk", &on.to_string()) }));
            }
            _ => {}
        }
    }

    /// A field that saves when it loses focus or on Enter: only what changed goes to the service.
    fn ai_text(self: &Rc<Self>, key: &str, typed: &str) {
        let settings = state(|st| st.settings.clone());
        let id = settings["aiProvider"].as_str().unwrap_or("anthropic").to_owned();
        match key {
            "name" => {
                let saved = preset_for(&id, settings["aiProviders"][id.as_str()]["name"].as_str()).name;
                if !typed.is_empty() && typed != saved {
                    self.ai_settings_answer("assistant.renameProvider", json!({ "id": id, "name": typed }));
                }
            }
            "url" if typed != text(&settings, "aiBaseUrl") => {
                self.ai_configure(json!({ "aiBaseUrl": if typed.is_empty() { Value::Null } else { json!(typed) } }));
            }
            // A model typed by hand: an empty text is "the default", which the first two fields (chat) do not have.
            k @ ("aiChatModel" | "aiCsvModel" | "aiPdfModel")
                if typed != text(&settings, k) && (!typed.is_empty() || k != "aiChatModel") =>
            {
                self.ai_configure(json!({ k: typed }));
            }
            _ => {}
        }
    }

    /// The reload button of a model list: always asks the provider.
    fn ai_load_models(self: &Rc<Self>, _key: &str) {
        let (request, models_key) = state(|st| {
            st.request += 1;
            st.loading = true;
            (st.request, st.models_key.clone())
        });
        self.ai_render();
        call(self, "assistant.models", json!({}), move |c, _, res| {
            // A list that arrives after switching to another provider is not shown.
            if state(|st| st.request != request) {
                return;
            }
            state(|st| {
                st.loading = false;
                match res {
                    Ok(list) => {
                        let list: Vec<String> =
                            list.as_array().into_iter().flatten().filter_map(|m| m.as_str().map(str::to_owned)).collect();
                        st.found = Found::Count(list.len());
                        st.kept.insert(models_key, (list.clone(), Instant::now()));
                        st.models = list;
                    }
                    Err(e) => st.found = Found::Failed(c.assistant_error(&e)),
                }
            });
            c.ai_render();
        });
    }

    // ---- the key ----

    fn ai_key_provider(&self) -> (String, String) {
        let settings = state(|st| st.settings.clone());
        let id = settings["aiProvider"].as_str().unwrap_or("anthropic").to_owned();
        let name = preset_for(&id, settings["aiProviders"][id.as_str()]["name"].as_str()).name;
        (id, name)
    }

    fn ai_key_open(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (id, name) = self.ai_key_provider();
        let st = ui.global::<AssistantSettingsState>();
        st.set_key_title(s(self.cat.tv("ai.addKeyFor", &[("name", &name)])));
        st.set_key_help(s(if id == "anthropic" { self.cat.t("claude.keyHelp") } else { self.cat.tv("ai.keyHelp", &[("name", &name)]) }));
        st.set_key_placeholder(s(key_placeholder(&id)));
        st.set_key_link(s(if key_url(&id).is_some() { self.cat.tv("ai.getKey", &[("name", &name)]) } else { String::new() }));
        st.set_key(s(""));
        st.set_key_error(s(""));
        st.set_key_busy(false);
        st.set_key_open(true);
        state(|st| st.key_for = id);
    }

    fn ai_key_close(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ai_wipe(&ui);
            let st = ui.global::<AssistantSettingsState>();
            st.set_key_open(false);
            st.set_key_busy(false);
        }
    }

    /// The key goes to the service; the field is empty as soon as the answer is here (whatever it is).
    fn ai_key_submit(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<AssistantSettingsState>();
        if st.get_key_busy() || st.get_key().trim().is_empty() {
            return;
        }
        st.set_key_busy(true);
        st.set_key_error(s(""));
        let provider = state(|st| st.key_for.clone());
        let input = json!({ "apiKey": st.get_key().as_str(), "provider": provider });
        call(self, "assistant.setKey", input, |c, ui, res| {
            let st = ui.global::<AssistantSettingsState>();
            st.set_key_busy(false);
            st.set_key(s(""));
            match res {
                Ok(status) => {
                    st.set_key_open(false);
                    c.toast("info", c.cat.t("claude.keySaved"));
                    crate::pages::assistant::on_update(c, &status);
                }
                Err(e) => st.set_key_error(s(c.assistant_error(&e))),
            }
        });
    }

    fn ai_get_key(&self) {
        let id = state(|st| st.key_for.clone());
        if let Some(url) = key_url(&id) {
            if !crate::pages::settings::about::open_url(url) {
                self.toast("error", self.cat.t("native.about.noticesFailed"));
            }
        }
    }

    fn ai_key_clear(self: &Rc<Self>) {
        call(self, "assistant.clearKey", json!({}), |c, _, res| match res {
            Ok(status) => crate::pages::assistant::on_update(c, &status),
            Err(e) => c.toast("error", c.assistant_error(&e)),
        });
    }

    // ---- providers ----

    fn ai_add_close(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ai_wipe(&ui);
            let st = ui.global::<AssistantSettingsState>();
            st.set_add_open(false);
            st.set_add_busy(false);
        }
    }

    /// A new provider; its key (if one was typed) is checked once the provider exists, as in the renderer.
    fn ai_add_submit(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<AssistantSettingsState>();
        let (name, url, chat) =
            (st.get_add_name().trim().to_owned(), st.get_add_url().trim().to_owned(), st.get_add_chat().trim().to_owned());
        if st.get_add_busy() || name.is_empty() || url.is_empty() || chat.is_empty() {
            return;
        }
        st.set_add_busy(true);
        st.set_add_error(s(""));
        let key = st.get_add_key().trim().to_owned();
        let input = json!({ "name": name, "baseUrl": url, "chatModel": chat, "csvModel": st.get_add_csv().trim() });
        call(self, "assistant.addProvider", input, move |c, ui, res| {
            let st = ui.global::<AssistantSettingsState>();
            st.set_add_busy(false);
            st.set_add_key(s(""));
            match res {
                Ok(settings) => {
                    let provider = settings["aiProvider"].as_str().unwrap_or("").to_owned();
                    st.set_add_open(false);
                    state(|st| st.settings = settings);
                    c.ai_render();
                    c.assistant_read_status();
                    if !key.is_empty() {
                        call(c, "assistant.setKey", json!({ "apiKey": key, "provider": provider }), |c, _, res| match res {
                            Ok(status) => crate::pages::assistant::on_update(c, &status),
                            Err(e) => c.toast("error", c.assistant_error(&e)),
                        });
                    }
                }
                Err(e) => st.set_add_error(s(c.assistant_error(&e))),
            }
        });
    }

    fn ai_remove_ask(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (_, name) = self.ai_key_provider();
        let st = ui.global::<AssistantSettingsState>();
        st.set_remove_title(s(self.cat.tv("ai.removeTitle", &[("name", &name)])));
        st.set_remove_open(true);
    }

    fn ai_remove_confirmed(self: &Rc<Self>) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<AssistantSettingsState>().set_remove_open(false);
        }
        let (id, _) = self.ai_key_provider();
        self.ai_settings_answer("assistant.removeProvider", json!({ "id": id }));
    }
}

/// `keyPlaceholder` of the presets.
fn key_placeholder(id: &str) -> &'static str {
    match id {
        "anthropic" => "sk-ant-…",
        "groq" => "gsk_…",
        "deepseek" => "sk-…",
        "openrouter" => "sk-or-…",
        "fireworks" => "fw_…",
        _ => "",
    }
}

/// `keyUrl` of the presets: where the person creates a key.
fn key_url(id: &str) -> Option<&'static str> {
    Some(match id {
        "anthropic" => "https://console.anthropic.com/settings/keys",
        "mistral" => "https://console.mistral.ai/api-keys",
        "groq" => "https://console.groq.com/keys",
        "deepseek" => "https://platform.deepseek.com/api_keys",
        "openrouter" => "https://openrouter.ai/settings/keys",
        "together" => "https://api.together.ai/settings/api-keys",
        "fireworks" => "https://fireworks.ai/account/api-keys",
        "gemini" => "https://aistudio.google.com/apikey",
        _ => return None,
    })
}
