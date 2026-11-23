//! Which AI provider is in use, what is remembered per provider and what is still missing before one can answer
//! (src/shared/ai-providers.ts, src/shared/ai-provider-store.ts and src/main/assistant/provider.ts). The presets and the address
//! checks are those of `kb-core`'s `insight_plan` (the preview of the tips uses them too); this file adds the store.
//!
//! The flat settings (`aiProvider`, `aiBaseUrl`, `aiChatModel`, `aiCsvModel`, `aiPdfModel`) are the values of the provider in
//! use; every other provider's values wait in `aiProviders` until it is chosen again. Switching saves the old values and restores
//! the new ones. The functions here take the settings as the JSON object `settings.get` returns and give a patch (a JSON object
//! of settings) back: writing it is the caller's job. Key order is kept, because the stored JSON is compared with the original's.
use crate::secret::{key_name, Secret};
pub use kb_core::insight_plan::{check_base_url, is_custom_id, is_local_host, key_required, preset_for, Preset};
use serde_json::{Map, Value};

pub mod claude;
pub mod claude_chat;
pub mod json_call;
pub mod openai;
pub mod openai_chat;

/// The model that reads PDF statements for Claude unless another is chosen (`CLAUDE_PDF_MODEL`).
pub const CLAUDE_PDF_MODEL: &str = "claude-haiku-5-5";
/// The name of a custom provider the person did not name (`CUSTOM_PRESET.name`).
const CUSTOM_NAME: &str = "Other (OpenAI-compatible)";

/// `ASSISTANT_MODELS` of src/shared/types.ts: the models Claude is offered with.
pub const ASSISTANT_MODELS: [&str; 4] = ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"];

/// `isProviderId`: a built-in provider, or `custom` / `custom-` and up to 40 lower-case letters and digits.
pub fn is_provider_id(id: &str) -> bool {
    if let Some(rest) = id.strip_prefix("custom") {
        return rest.is_empty()
            || rest
                .strip_prefix('-')
                .is_some_and(|r| (1..=40).contains(&r.len()) && r.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    }
    preset_for(id, None).id == id
}

/// What a call to a provider needs, apart from its key (`ResolvedProvider`).
#[derive(Debug, Clone)]
pub struct Resolved {
    pub preset: Preset,
    pub base_url: String,
    pub chat_model: String,
    pub csv_model: String,
    /// The model that reads PDF statements.
    pub pdf_model: String,
    /// The model that words the tips on the Overview: the cheapest for Claude, else the model for reading files.
    pub insights_model: String,
}

/// A provider with its key (`ActiveProvider`).
#[derive(Debug, Clone)]
pub struct ActiveProvider {
    pub resolved: Resolved,
    pub key: Option<Secret>,
}

impl ActiveProvider {
    pub fn preset(&self) -> &Preset {
        &self.resolved.preset
    }

    pub fn base_url(&self) -> &str {
        &self.resolved.base_url
    }

    /// `isConfigured`.
    pub fn is_configured(&self) -> bool {
        provider_gap(&self.resolved, self.key.as_ref()).is_none()
    }

    /// `shownAddress`: where requests go, as shown in the dialogs where the person agrees: only the host of an online provider
    /// (its address is fixed), the whole address of one the person can point anywhere, so that a changed address is visible.
    pub fn shown_address(&self) -> String {
        let (preset, base) = (&self.resolved.preset, &self.resolved.base_url);
        if preset.editable_url {
            return base.clone();
        }
        match url_host(base) {
            Some(host) => host,
            None => base.clone(),
        }
    }
}

/// `new URL(x).host`: host and port.
fn url_host(address: &str) -> Option<String> {
    let u = url::Url::parse(address).ok()?;
    let host = u.host_str()?;
    Some(u.port().map_or_else(|| host.to_owned(), |p| format!("{host}:{p}")))
}

fn str_of(v: Option<&Value>) -> Option<&str> {
    v.and_then(Value::as_str)
}

fn saved<'a>(settings: &'a Map<String, Value>, id: &str) -> Option<&'a Map<String, Value>> {
    settings.get("aiProviders")?.get(id)?.as_object()
}

/// The values of one provider: the flat ones when it is in use, else what was saved (or the starting values).
fn values_of(settings: &Map<String, Value>, id: &str) -> (Option<String>, String, String, String) {
    let text = |key: &str| str_of(settings.get(key)).unwrap_or("").to_owned();
    if Some(id) == str_of(settings.get("aiProvider")) {
        return (str_of(settings.get("aiBaseUrl")).map(str::to_owned), text("aiChatModel"), text("aiCsvModel"), text("aiPdfModel"));
    }
    let saved = saved(settings, id);
    let field = |key: &str| str_of(saved.and_then(|s| s.get(key)));
    (
        field("baseUrl").map(str::to_owned),
        field("chatModel").map_or_else(|| preset_for(id, None).suggested_models.first().copied().unwrap_or("").to_owned(), str::to_owned),
        field("csvModel").unwrap_or("").to_owned(),
        field("pdfModel").unwrap_or("").to_owned(),
    )
}

/// `resolveProvider`: the address, models and preset to call for a provider (the one in use unless another id is given).
pub fn resolve_provider(settings: &Map<String, Value>, id: Option<&str>) -> Resolved {
    let id = id.or_else(|| str_of(settings.get("aiProvider"))).unwrap_or("anthropic");
    let preset = preset_for(id, saved(settings, id).and_then(|s| str_of(s.get("name"))));
    let (base, chat, csv, pdf) = values_of(settings, id);
    let base_url = match base {
        Some(b) if preset.editable_url && !b.is_empty() => b,
        _ => preset.base_url.to_owned(),
    };
    let file_model = if csv.is_empty() { chat.clone() } else { csv.clone() };
    let pdf_model = if !pdf.is_empty() {
        pdf
    } else if id == "anthropic" {
        CLAUDE_PDF_MODEL.to_owned()
    } else {
        file_model.clone()
    };
    let insights_model = if id == "anthropic" { CLAUDE_PDF_MODEL.to_owned() } else { file_model.clone() };
    Resolved { preset, base_url, chat_model: chat, csv_model: file_model, pdf_model, insights_model }
}

/// What is still missing before a provider can answer (checked in this order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gap {
    Key,
    Url,
    Model,
}

/// `providerGap`: Claude needs its key; any other provider a valid address and a chat model, plus a key unless it is a custom
/// server on this computer or network.
pub fn provider_gap(p: &Resolved, key: Option<&Secret>) -> Option<Gap> {
    let has_key = key.is_some_and(|k| !k.is_empty());
    if p.preset.id == "anthropic" {
        return (!has_key).then_some(Gap::Key);
    }
    if key_required(&p.preset, &p.base_url) && !has_key {
        return Some(Gap::Key);
    }
    if p.base_url.is_empty() || check_base_url(&p.base_url).is_some() {
        return Some(Gap::Url);
    }
    p.chat_model.is_empty().then_some(Gap::Model)
}

/// `requireConfigured`: the error (code and message) for what is missing, or `None` when the provider is ready.
pub fn configured_gap_error(p: &ActiveProvider) -> Option<(&'static str, String)> {
    let name = &p.resolved.preset.name;
    Some(match provider_gap(&p.resolved, p.key.as_ref())? {
        Gap::Key => (
            "assistant.no_key",
            format!(
                "Add your {} API key in Settings → Assistant first.",
                if p.resolved.preset.id == "anthropic" { "Anthropic" } else { name }
            ),
        ),
        Gap::Url => (
            "assistant.bad_url",
            check_base_url(&p.resolved.base_url)
                .map_or_else(|| format!("Enter the address of {name} in Settings → Assistant first."), str::to_owned),
        ),
        Gap::Model => ("assistant.no_model", format!("Choose a {name} model in Settings → Assistant first.")),
    })
}

/// `activeProvider` without the database: the provider in use with the key the caller read. The caller has already checked that
/// the assistant is switched on (`Core::assistant_refusal`).
pub fn active_provider(settings: &Map<String, Value>, key: Option<Secret>) -> ActiveProvider {
    ActiveProvider { resolved: resolve_provider(settings, None), key }
}

/// A custom provider in the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomProvider {
    pub id: String,
    pub name: String,
}

/// `customProviders`: in the order they were added; the one in use always counts, even when it predates the list.
pub fn custom_providers(settings: &Map<String, Value>) -> Vec<CustomProvider> {
    let mut ids: Vec<String> = settings
        .get("aiProviders")
        .and_then(Value::as_object)
        .map(|m| m.keys().filter(|k| is_custom_id(k)).cloned().collect())
        .unwrap_or_default();
    if let Some(current) = str_of(settings.get("aiProvider")).filter(|c| is_custom_id(c)) {
        if !ids.iter().any(|i| i == current) {
            ids.push(current.to_owned());
        }
    }
    ids.into_iter()
        .map(|id| {
            let name = saved(settings, &id).and_then(|s| str_of(s.get("name"))).filter(|n| !n.is_empty()).unwrap_or(CUSTOM_NAME).to_owned();
            CustomProvider { id, name }
        })
        .collect()
}

/// `isKnownProvider`: a built-in provider or one of the person's custom ones.
pub fn is_known_provider(settings: &Map<String, Value>, id: &str) -> bool {
    !is_custom_id(id) || custom_providers(settings).iter().any(|p| p.id == id)
}

fn providers_of(settings: &Map<String, Value>) -> Map<String, Value> {
    settings.get("aiProviders").and_then(Value::as_object).cloned().unwrap_or_default()
}

fn text_or_null(v: &Option<String>) -> Value {
    v.as_ref().map_or(Value::Null, |s| Value::String(s.clone()))
}

/// `switchProvider`: use another provider, saving the values of the one in use and restoring the other's.
pub fn switch_provider(settings: &Map<String, Value>, to: &str) -> Map<String, Value> {
    let (base, chat, csv, pdf) = values_of(settings, to);
    let current = str_of(settings.get("aiProvider")).unwrap_or("anthropic");
    // `{ ...aiProviders[current], baseUrl, chatModel, csvModel, pdfModel }`: what was saved keeps its place, the rest is appended.
    let mut leaving = saved(settings, current).cloned().unwrap_or_default();
    let flat = |key: &str| settings.get(key).cloned().unwrap_or(Value::Null);
    leaving.insert("baseUrl".into(), flat("aiBaseUrl"));
    leaving.insert("chatModel".into(), flat("aiChatModel"));
    leaving.insert("csvModel".into(), flat("aiCsvModel"));
    leaving.insert("pdfModel".into(), flat("aiPdfModel"));
    let mut providers = providers_of(settings);
    providers.insert(current.to_owned(), Value::Object(leaving));
    let mut patch = Map::new();
    patch.insert("aiProvider".into(), Value::String(to.to_owned()));
    patch.insert("aiBaseUrl".into(), text_or_null(&base));
    patch.insert("aiChatModel".into(), Value::String(chat));
    patch.insert("aiCsvModel".into(), Value::String(csv));
    patch.insert("aiPdfModel".into(), Value::String(pdf));
    patch.insert("aiProviders".into(), Value::Object(providers));
    patch
}

/// What a new custom provider starts with.
pub struct NewProvider<'a> {
    pub name: &'a str,
    pub base_url: &'a str,
    pub chat_model: &'a str,
    pub csv_model: &'a str,
}

/// `addCustomProvider`: add a custom provider and use it.
pub fn add_custom_provider(settings: &Map<String, Value>, id: &str, init: &NewProvider<'_>) -> Map<String, Value> {
    let mut with = settings.clone();
    let mut providers = providers_of(settings);
    let mut entry = Map::new();
    entry.insert("name".into(), init.name.into());
    entry.insert("baseUrl".into(), init.base_url.into());
    entry.insert("chatModel".into(), init.chat_model.into());
    entry.insert("csvModel".into(), init.csv_model.into());
    providers.insert(id.to_owned(), Value::Object(entry));
    with.insert("aiProviders".into(), Value::Object(providers));
    switch_provider(&with, id)
}

/// `renameCustomProvider`.
pub fn rename_custom_provider(settings: &Map<String, Value>, id: &str, name: &str) -> Map<String, Value> {
    let mut entry = saved(settings, id).cloned().unwrap_or_default();
    entry.insert("name".into(), name.into());
    let mut providers = providers_of(settings);
    providers.insert(id.to_owned(), Value::Object(entry));
    let mut patch = Map::new();
    patch.insert("aiProviders".into(), Value::Object(providers));
    patch
}

/// `removeCustomProvider`: forget a custom provider. When it is in use, Claude takes over again. Its key is the caller's to delete.
pub fn remove_custom_provider(settings: &Map<String, Value>, id: &str) -> Map<String, Value> {
    let mut patch = if str_of(settings.get("aiProvider")) == Some(id) { switch_provider(settings, "anthropic") } else { Map::new() };
    let mut providers = match patch.get("aiProviders") {
        Some(Value::Object(m)) => m.clone(),
        _ => providers_of(settings),
    };
    providers.shift_remove(id);
    patch.insert("aiProviders".into(), Value::Object(providers));
    patch
}

/// `newCustomId`: `custom-` and the first 12 letters and digits of random text, lower case.
pub fn new_custom_id(random: &str) -> String {
    let kept: String = random.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_lowercase()).take(12).collect();
    format!("custom-{kept}")
}

/// The name of a provider's key in the `secrets` table.
pub fn provider_key_name(id: &str) -> String {
    key_name(id)
}
