//! "Get tips from the assistant" on the Overview (src/main/assistant/insights.ts, the part that needs no database). Only when the
//! person presses the button, and only after they agreed (once per provider, address and model, again when the list of data that is
//! sent changes). What is sent is a short summary of facts found locally, masked and rounded (`kb_core::insight_plan::facts_payload`:
//! no balances, no income, no ids); the assistant picks and words the tips, and `verify_suggestions` checks every one before it is
//! kept. Nothing here changes bookkeeping data.
use crate::providers::json_call::Schema;
use crate::providers::ActiveProvider;
use kb_core::insight_plan::{consent_address, INSIGHTS_CONSENT_VERSION};
use serde_json::{json, Map, Value};
use std::sync::LazyLock;

pub static TIPS_SCHEMA: LazyLock<Schema> = LazyLock::new(|| {
    Schema::parse(
        include_str!("data/tips.schema.json"),
        include_str!("data/tips.claude.json"),
        kb_core::insight_plan::is_strict_suggestions,
    )
});

/// What the person agrees to: where the summary goes (provider and address) and which model reads it.
pub fn consent_target(p: &ActiveProvider) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("provider".into(), json!(p.preset().id));
    m.insert("baseUrl".into(), json!(consent_address(p.base_url())));
    m.insert("model".into(), json!(p.resolved.insights_model));
    m
}

/// A record from before the address and model were kept has neither, so it never matches: the person is asked once more.
pub fn agreed(settings: &Map<String, Value>, p: &ActiveProvider) -> bool {
    let Some(consent) = settings.get("aiInsightsConsent").and_then(Value::as_object) else { return false };
    let now = consent_target(p);
    consent.get("version").and_then(Value::as_f64) == Some(INSIGHTS_CONSENT_VERSION as f64)
        && ["provider", "baseUrl", "model"].iter().all(|k| consent.get(*k) == now.get(*k))
}
