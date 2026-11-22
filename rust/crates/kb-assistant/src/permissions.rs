//! Which changes the assistant may make by itself and which wait for the person (src/shared/permissions.ts): every change belongs
//! to one kind; a mode sets each kind to "ask" or "allow", the person can change single kinds, and some changes always ask.
//! The assistant itself can change none of this (`assistant.configure` is not offered to it, and nothing in the tool table
//! reaches the settings).
use serde_json::{Map, Value};

/// `PERMISSION_KINDS`: `(kind, the operations it covers, high risk)`. "High" kinds are hard to undo, touch a lot, or (memory) are
/// sent along with every later chat.
pub const PERMISSION_KINDS: [(&str, &[&str], bool); 8] = [
    (
        "categorise",
        &[
            "transactions.categorize",
            "transactions.edit",
            "transactions.rename",
            "transactions.split",
            "transfers.pair",
            "transfers.setCost",
        ],
        false,
    ),
    ("rules", &["rules.create", "rules.update"], false),
    ("organise", &["categories.create", "budgets.set", "goals.create", "recurring.hide"], false),
    ("balances", &["balances.set", "valuations.set", "fx.setRate"], true),
    ("deleteRules", &["rules.delete"], true),
    ("accounts", &["accounts.create"], true),
    ("import", &["import.commit"], true),
    ("memory", &["memory.remember", "memory.forget"], true),
];

/// At most this many transactions in one change go without asking, except in "trust".
pub const BULK_LIMIT: usize = 100;

/// `kindOf`.
pub fn kind_of(op: &str) -> Option<&'static str> {
    PERMISSION_KINDS.iter().find(|(_, ops, _)| ops.contains(&op)).map(|(kind, _, _)| *kind)
}

/// Where a change was asked for: the in-app chat, or a connected Claude app (MCP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Chat,
    Mcp,
}

/// `PermissionSettings`, as read from the `permissions` setting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permissions {
    pub mode: String,
    /// Only used in "custom": the kinds that are set, to "ask" or "allow".
    pub rules: Vec<(String, String)>,
    /// Changes asked for by Claude Desktop / Claude Code (MCP) always wait for the person.
    pub mcp_always_ask: bool,
}

impl Default for Permissions {
    /// `DEFAULT_PERMISSIONS`.
    fn default() -> Self {
        Self { mode: "ask".to_owned(), rules: Vec::new(), mcp_always_ask: true }
    }
}

impl Permissions {
    /// From the `permissions` setting; what is damaged or missing reads as the strictest value.
    pub fn from_setting(value: Option<&Value>) -> Self {
        let Some(o) = value.and_then(Value::as_object) else { return Self::default() };
        let rules = o
            .get("rules")
            .and_then(Value::as_object)
            .map(|m: &Map<String, Value>| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect())
            .unwrap_or_default();
        Self {
            mode: o.get("mode").and_then(Value::as_str).unwrap_or("ask").to_owned(),
            rules,
            // Only an explicit `false` lets a Claude app change things without asking.
            mcp_always_ask: o.get("mcpAlwaysAsk").is_none_or(|v| !matches!(v, Value::Bool(false))),
        }
    }
}

/// `presetRules`: what a mode allows (ask = nothing, smart = the low-risk kinds, trust = everything), per kind.
fn preset_allows(mode: &str, high_risk: bool) -> bool {
    mode == "trust" || (mode == "smart" && !high_risk)
}

/// How many transactions a change touches (for the bulk limit).
fn size(input: &Value) -> usize {
    if let Some(ids) = input.get("ids").and_then(Value::as_array) {
        return ids.len();
    }
    input.get("pairs").and_then(Value::as_array).map_or(1, |p| p.len() * 2)
}

/// `needsApproval`: true when the change must wait for the person: always for an unknown kind, for saving a PDF import, for Claude
/// apps (unless allowed), and for large changes outside "trust"; otherwise as the mode or rule says.
pub fn needs_approval(p: &Permissions, op: &str, input: &Value, source: Source, pdf_import: bool) -> bool {
    let Some(kind) = kind_of(op) else { return true };
    // Text read from a PDF can be wrong in ways a CSV can't: saving it always waits for the person, even in "trust".
    if op == "import.commit" && pdf_import {
        return true;
    }
    if source == Source::Mcp && p.mcp_always_ask {
        return true;
    }
    if p.mode == "ask" {
        return true;
    }
    if p.mode != "trust" && size(input) > BULK_LIMIT {
        return true;
    }
    let high_risk = PERMISSION_KINDS.iter().any(|(k, _, high)| *k == kind && *high);
    let allowed = if p.mode == "custom" {
        // `{ ...presetRules('ask'), ...p.rules }`: a kind that is not set asks.
        p.rules.iter().find(|(k, _)| k == kind).map_or(preset_allows("ask", high_risk), |(_, rule)| rule == "allow")
    } else {
        preset_allows(&p.mode, high_risk)
    };
    !allowed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn perms(mode: &str, rules: &[(&str, &str)], mcp: bool) -> Permissions {
        Permissions { mode: mode.into(), rules: rules.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(), mcp_always_ask: mcp }
    }

    #[test]
    fn every_change_has_a_kind_and_unknown_ones_ask() {
        assert_eq!(kind_of("rules.create"), Some("rules"));
        assert_eq!(kind_of("import.commit"), Some("import"));
        assert_eq!(kind_of("accounts.update"), None);
        let trust = perms("trust", &[], false);
        assert!(needs_approval(&trust, "settings.update", &json!({}), Source::Chat, false));
        assert!(needs_approval(&trust, "assistant.configure", &json!({}), Source::Chat, false));
    }

    #[test]
    fn the_modes() {
        let ids = json!({ "ids": [1, 2] });
        assert!(needs_approval(&perms("ask", &[], false), "transactions.categorize", &ids, Source::Chat, false));
        assert!(!needs_approval(&perms("smart", &[], false), "transactions.categorize", &ids, Source::Chat, false));
        assert!(needs_approval(&perms("smart", &[], false), "balances.set", &json!({}), Source::Chat, false));
        assert!(!needs_approval(&perms("trust", &[], false), "balances.set", &json!({}), Source::Chat, false));
        // Custom: only what is set to allow goes through; what is not set asks.
        let custom = perms("custom", &[("rules", "allow"), ("balances", "ask")], false);
        assert!(!needs_approval(&custom, "rules.create", &json!({}), Source::Chat, false));
        assert!(needs_approval(&custom, "balances.set", &json!({}), Source::Chat, false));
        assert!(needs_approval(&custom, "categories.create", &json!({}), Source::Chat, false));
    }

    #[test]
    fn large_changes_pdf_imports_and_claude_apps_ask() {
        let many = json!({ "ids": (0..101).collect::<Vec<_>>() });
        let few = json!({ "ids": (0..100).collect::<Vec<_>>() });
        assert!(needs_approval(&perms("smart", &[], false), "transactions.categorize", &many, Source::Chat, false));
        assert!(!needs_approval(&perms("smart", &[], false), "transactions.categorize", &few, Source::Chat, false));
        assert!(!needs_approval(&perms("trust", &[], false), "transactions.categorize", &many, Source::Chat, false));
        // Pairs count twice.
        let pairs = json!({ "pairs": (0..51).collect::<Vec<_>>() });
        assert!(needs_approval(&perms("smart", &[], false), "transfers.pair", &pairs, Source::Chat, false));
        assert!(needs_approval(&perms("trust", &[], false), "import.commit", &json!({}), Source::Chat, true));
        assert!(!needs_approval(&perms("trust", &[], false), "import.commit", &json!({}), Source::Chat, false));
        assert!(needs_approval(&perms("trust", &[], true), "rules.create", &json!({}), Source::Mcp, false));
        assert!(!needs_approval(&perms("trust", &[], false), "rules.create", &json!({}), Source::Mcp, false));
        assert!(!needs_approval(&perms("trust", &[], true), "rules.create", &json!({}), Source::Chat, false));
    }

    #[test]
    fn a_damaged_setting_asks() {
        assert_eq!(Permissions::from_setting(None), Permissions::default());
        assert_eq!(Permissions::from_setting(Some(&json!("trust"))), Permissions::default());
        let p = Permissions::from_setting(Some(&json!({ "mode": 7, "rules": { "rules": "allow", "x": 3 } })));
        assert_eq!(p.mode, "ask");
        assert_eq!(p.rules, vec![("rules".to_owned(), "allow".to_owned())]);
        assert!(p.mcp_always_ask);
    }
}
