//! tests (below)
//! Settings -> Assistant: the rows the settings make (pure), the permissions the choices make, and the page against the real core
//! (the provider, the permissions, a new provider with its key, the Claude apps).
use super::*;
use crate::pages::assistant::tests::Harness;
use crate::testkit::hook;
use kb_service::Recorded;
use slint::Model;

fn defaults() -> Value {
    json!({ "aiProvider": "anthropic", "chatModel": "claude-sonnet-5-5", "chatEffort": "medium", "csvModel": "claude-opus-5-5", "csvEffort": "medium",
        "aiBaseUrl": null, "aiChatModel": "", "aiCsvModel": "", "aiPdfModel": "", "aiReasoning": "default", "aiCsvReasoning": "default",
        "aiProviders": {}, "pageContextEnabled": false, "permissions": { "mode": "ask", "rules": {}, "mcpAlwaysAsk": true } })
}

fn keys(rows: &[AiRow]) -> Vec<String> {
    rows.iter().map(|r| r.key.to_string()).collect()
}

#[test]
fn the_rows_follow_the_provider() {
    crate::testkit::run(|| {
        let cat = Catalog::new("en");
        let found = Found::Nothing;
        let none: Vec<String> = Vec::new();
        let look = |settings: &Value, status: &Value, models: &[String]| {
            provider_rows(&Look { cat: &cat, settings, status, models, found: &found, loading: false })
        };
        // Claude: the key row, two models with their effort, the PDF model, the note, the page.
        let (rows, choices, ids) = look(&defaults(), &json!({ "provider": "anthropic", "keyHint": "…cYb2" }), &none);
        assert_eq!(
            keys(&rows),
            ["provider", "key", "chatModel", "chatEffort", "csvModel", "csvEffort", "aiPdfModel", "note", "pageContext"]
        );
        assert_eq!(ids.len(), 10);
        assert!(rows[1].checked && rows[1].value.contains("cYb2"));
        assert_eq!(rows[3].options.row_count(), 6, "Sonnet can stop thinking");
        assert_eq!(rows[5].options.row_count(), 5, "Opus always thinks: no \"off\"");
        assert!(choices.iter().any(|(k, v)| k == "aiPdfModel" && v[0].is_empty()));

        // Ollama: an address, no key row, reasoning, and a missing chat model is said.
        let mut ollama = defaults();
        ollama["aiProvider"] = json!("ollama");
        let (rows, _, _) = look(&ollama, &json!({ "provider": "ollama", "keyHint": null }), &none);
        assert_eq!(
            keys(&rows),
            ["provider", "url", "aiChatModel", "aiReasoning", "aiCsvModel", "aiCsvReasoning", "aiPdfModel", "note", "pageContext"]
        );
        assert!(rows[2].warn.contains("chat model"), "{}", rows[2].warn);
        assert_eq!(rows[2].options.row_count(), 0, "no list: a field");
        let (rows, choices, _) = look(&ollama, &json!({ "provider": "ollama" }), &["llama3".to_owned()]);
        assert_eq!(rows[2].options.row_count(), 2, "the model and the row to type one");
        assert_eq!(rows[2].type_index, 1);
        assert_eq!(choices.iter().find(|(k, _)| k == "aiChatModel").unwrap().1, ["llama3"]);

        // A custom provider: its name, address and key.
        let mut custom = defaults();
        custom["aiProvider"] = json!("custom-ab12");
        custom["aiProviders"] = json!({ "custom-ab12": { "name": "My server" } });
        custom["aiBaseUrl"] = json!("http://localhost:8000/v1");
        let (rows, _, ids) = look(&custom, &json!({ "provider": "custom-ab12", "keyHint": null }), &none);
        assert_eq!(keys(&rows)[..4], ["provider", "name", "url", "key"]);
        assert_eq!(rows[1].value, "My server");
        assert_eq!(ids.last().unwrap(), "custom-ab12");
        assert!(!rows[3].checked && rows[3].warn.is_empty(), "a server on this computer needs no key");
    });
}

#[test]
fn a_choice_in_the_permissions_is_the_whole_setting() {
    let p = json!({ "mode": "smart", "rules": {}, "mcpAlwaysAsk": true });
    // One kind turns the mode to custom, starting from what smart allowed.
    let next = next_permissions(&p, "accounts", "allow");
    assert_eq!(next["mode"], "custom");
    assert_eq!(next["rules"]["categorise"], "allow");
    assert_eq!(next["rules"]["balances"], "ask");
    assert_eq!(next["rules"]["accounts"], "allow");
    assert_eq!(next["mcpAlwaysAsk"], true);
    // Custom from smart keeps what smart allowed; the switch changes only itself.
    assert_eq!(next_permissions(&p, "mode", "custom")["rules"]["rules"], "allow");
    let off = next_permissions(&p, "mcpAlwaysAsk", "false");
    assert_eq!((off["mode"].clone(), off["mcpAlwaysAsk"].clone()), (json!("smart"), json!(false)));
    let trust = effective_rules(&json!({ "mode": "trust" }));
    assert!(trust.iter().all(|(_, v)| v == "allow"));
    assert!(effective_rules(&json!({ "mode": "ask" })).iter().all(|(_, v)| v == "ask"));
}

#[test]
fn every_builtin_provider_is_a_known_preset() {
    for id in BUILTIN {
        assert_eq!(preset_for(id, None).id, id);
    }
    assert!(key_url("anthropic").is_some() && key_url("ollama").is_none());
}

#[test]
fn the_page_changes_the_provider_the_permissions_and_adds_a_provider_with_its_key() {
    crate::testkit::run(|| {
        let key = "mk-0123456789abcdef";
        let models = "https://example.test/v1/models";
        // The key check, the reload and the panel each ask the provider for its models (a spare answer costs nothing).
        let answers: Vec<Recorded> = (0..10).map(|_| Recorded::new(models, 200, r#"{"data":[{"id":"m1"}]}"#)).collect();
        let h = Harness::new(answers, "light", "en");
        h.ui.global::<crate::ShellState>().set_page("settings".into());
        crate::pages::show(&h.ctl, &h.ui, "settings");
        let st = h.ui.global::<AssistantSettingsState>();
        h.settle("rows", |_| st.get_provider_rows().row_count() > 0 && st.get_permission_rows().row_count() > 0);
        let row = |key: &str| st.get_provider_rows().iter().chain(st.get_permission_rows().iter()).find(|r| r.key == key).unwrap();

        // Permissions: a kind makes the mode custom.
        let kind = row("kind.rules");
        assert!(!kind.enabled);
        st.invoke_row_select("kind.rules".into(), 1);
        h.settle("saved", |_| row("mode").index == 3);
        assert_eq!(h.call("settings.get", json!({}))["permissions"]["rules"]["rules"], "allow");
        assert!(row("kind.rules").enabled);
        st.invoke_row_switch("mcpAlwaysAsk".into(), false);
        h.settle("switch", |_| !row("mcpAlwaysAsk").checked);
        st.invoke_row_switch("pageContext".into(), true);
        h.settle("page", |_| row("pageContext").checked);

        // A new provider: the dialog, the answer, then its key.
        let last = row("provider").options.row_count() as i32 - 1;
        st.invoke_row_select("provider".into(), last);
        assert!(st.get_add_open());
        st.set_add_name("Example".into());
        st.set_add_url("https://example.test/v1".into());
        st.set_add_chat("m1".into());
        st.set_add_key(key.into());
        st.invoke_add_submit();
        h.settle("added", |_| !st.get_add_open() && st.get_add_key().is_empty());
        h.settle("the provider", |_| st.get_provider_rows().iter().any(|r| r.key == "name"));
        h.settle("its key", |_| row("key").checked);
        assert_eq!(row("name").value, "Example");
        assert!(row("key").value.contains("cdef"));
        let toasts: Vec<String> = h.ui.get_toasts().iter().map(|t| t.message.to_string()).collect();
        assert!(toasts.iter().all(|t| !t.contains(key)), "{toasts:?}");

        // The models are asked for with the reload button.
        st.invoke_row_reload("aiChatModel".into());
        h.settle("the models", |_| !row("aiChatModel").loading && !row("aiChatModel").status.is_empty());
        assert!(row("aiChatModel").options.row_count() > 0, "{}", row("aiChatModel").status);
        assert!(row("aiChatModel").status.contains('1'), "{}", row("aiChatModel").status);

        // Rename and remove.
        st.invoke_row_text("name".into(), "Renamed".into());
        h.settle("renamed", |_| row("name").value == "Renamed");
        st.invoke_remove_clicked();
        assert!(st.get_remove_open());
        st.invoke_remove_confirmed();
        h.settle("removed", |_| st.get_provider_rows().iter().all(|r| r.key != "name"));
        assert_eq!(h.call("settings.get", json!({}))["aiProvider"], "anthropic");
        hook::pump();
    });
}

#[test]
fn the_switch_hides_the_assistant_and_the_apps_are_added_with_a_question() {
    crate::testkit::run(|| {
        let h = Harness::new(Vec::<Recorded>::new(), "light", "en");
        h.ui.global::<crate::ShellState>().set_page("settings".into());
        crate::pages::show(&h.ctl, &h.ui, "settings");
        let st = h.ui.global::<AssistantSettingsState>();
        h.settle("loaded", |_| st.get_loaded());
        st.invoke_enabled_toggled(false);
        h.settle("off", |_| h.call("settings.get", json!({}))["assistantEnabled"] == false);
        assert!(!st.get_enabled());

        // Claude apps: they have a switch of their own, which works while the assistant is off.
        st.invoke_mcp_toggled(true);
        h.settle("on", |_| st.get_mcp_visible());
        assert!(st.get_desktop().label.contains("Claude"));
        assert!(st.get_mcp_pending().contains("mcp.respond"), "the approvals say they are not available yet");
        assert!(st.get_manual_code().starts_with("claude mcp add --scope user kasboek -- "));
        st.invoke_desktop_clicked("add".into());
        assert_eq!(st.get_desktop_dialog(), "add");
        assert!(st.get_desktop_entry().contains("kasboek"));
        st.invoke_desktop_cancel();
        assert_eq!(st.get_desktop_dialog(), "");
        st.invoke_mcp_toggled(false);
        h.settle("off again", |_| !st.get_mcp_visible());
    });
}

#[test]
fn a_path_with_spaces_is_quoted_in_the_command() {
    let (json, command) = mcp::manual(&json!({ "command": "/opt/Kas boek/kasboek-mcp", "args": ["--data", "/d"] }));
    assert!(command.ends_with("-- \"/opt/Kas boek/kasboek-mcp\" --data /d"), "{command}");
    assert!(json.contains("\"mcpServers\""));
}
