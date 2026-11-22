//! `AssistantStatus` (src/shared/types.ts): what the panel and the settings show of the assistant. The configuration part is made
//! here from the settings and the key; the conversation part (`busy`, `activity`, `messages`) is the chat loop's (batch A2) and is
//! passed in. The key itself never appears: only `…` and its last four characters (`keyHint`).
use crate::providers::openai::reasoning_ignored;
use crate::providers::{preset_for, ActiveProvider};
use serde_json::{json, Value};

/// The conversation as the panel shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatView {
    pub busy: bool,
    /// `null`, `{kind: 'model'}`, `{kind: 'tool', tool}` or `{kind: 'approval'}`.
    pub activity: Value,
    pub messages: Vec<Value>,
}

impl Default for ChatView {
    /// Nothing said, nothing going on.
    fn default() -> Self {
        Self { busy: false, activity: Value::Null, messages: Vec::new() }
    }
}

/// `status()` of src/main/assistant/chat.ts. `provider` is the provider in use, or `None` while the assistant is switched off or
/// locked (the settings then show the defaults: nothing configured, Claude).
pub fn assistant_status(provider: Option<&ActiveProvider>, chat: &ChatView) -> Value {
    let (configured, key_hint, preset, unsupported) = match provider {
        Some(p) => {
            let preset = p.preset().clone();
            let unsupported = preset.id != "anthropic" && reasoning_ignored(p, &p.resolved.chat_model);
            (p.is_configured(), p.key.as_ref().filter(|k| !k.is_empty()).map(|k| k.hint()), preset, unsupported)
        }
        None => (false, None, preset_for("anthropic", None), false),
    };
    json!({
        "configured": configured,
        "keyHint": key_hint,
        "provider": preset.id,
        "providerName": preset.assistant_name,
        "company": preset.company,
        "busy": chat.busy,
        "activity": chat.activity,
        "messages": chat.messages,
        "reasoningUnsupported": unsupported,
    })
}
