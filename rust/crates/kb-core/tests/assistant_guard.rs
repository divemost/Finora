//! The guards of `dispatch_checked` for who asks: the assistant only gets the operations the table offers it, and everything that
//! needs the assistant is refused while it is switched off (`assistantRefusal` in src/main/assistant-guard.ts). Invented data.
mod common;
use common::fresh;
use kb_core::table::OPS;
use kb_core::Actor;
use serde_json::json;

#[test]
fn the_assistant_is_refused_every_operation_the_table_does_not_offer_it() {
    let f = fresh();
    let mut refused = 0;
    for (name, _, assistant) in OPS {
        let code = f.core.dispatch_checked(name, json!({}), Actor::Assistant).err().map(|e| e.code);
        if *assistant {
            assert_ne!(code.as_deref(), Some("op.denied"), "{name} is offered to the assistant");
        } else {
            assert_eq!(code.as_deref(), Some("op.denied"), "{name} must be refused for the assistant");
            refused += 1;
        }
    }
    // The desktop operations of the app (backups, transfers, files, updates) are among them.
    for name in
        ["transfer.export", "transfer.import", "transfer.pick", "backup.runNow", "backup.chooseFolder", "backup.list", "app.restart"]
    {
        assert!(OPS.iter().any(|(n, _, a)| *n == name && !a), "{name} is not offered to the assistant");
    }
    assert!(refused > 20);
}

#[test]
fn the_person_and_the_system_are_not_held_to_the_assistant_flag() {
    let f = fresh();
    assert_ne!(f.core.dispatch_checked("prefs.get", json!({}), Actor::User).err().map(|e| e.code).as_deref(), Some("op.denied"));
    assert_ne!(f.core.dispatch_checked("accounts.list", json!({}), Actor::System).err().map(|e| e.code).as_deref(), Some("op.denied"));
}

#[test]
fn what_needs_the_assistant_is_refused_while_it_is_off() {
    let f = fresh();
    let user = |op: &str, input: serde_json::Value| f.core.dispatch_checked(op, input, Actor::User);
    f.ok("settings.update", json!({ "assistantEnabled": false }));
    for name in ["insights.status", "memory.list", "import.assistStatus"] {
        assert_eq!(user(name, json!({})).unwrap_err().code, "assistant.disabled", "{name}");
    }
    // The month review is for the app's own pages only while it is off; the Claude apps (MCP) keep it.
    assert_eq!(user("summary.review", json!({ "month": "2026-11" })).unwrap_err().code, "assistant.disabled");
    let as_assistant = f.core.dispatch_checked("summary.review", json!({ "month": "2026-11" }), Actor::Assistant);
    assert_ne!(as_assistant.err().map(|e| e.code).as_deref(), Some("assistant.disabled"));
    // Operations that have nothing to do with it keep working.
    f.ok("accounts.list", json!({}));
    f.ok("settings.update", json!({ "assistantEnabled": true }));
    assert_ne!(user("memory.list", json!({})).err().map(|e| e.code).as_deref(), Some("assistant.disabled"));
}
