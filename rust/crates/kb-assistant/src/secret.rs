//! API keys in memory. A key is a [`Secret`]: a string that is zeroed when it is dropped and that never prints. The only place a key
//! lives on disk is the `secrets` table of the encrypted database (kb-db `queries/assistant.rs`).
use zeroize::Zeroizing;

/// An API key (or anything else that must not linger in memory). `Debug` prints nothing of it.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(Zeroizing::new(value))
    }

    /// The key, for the one header that carries it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// `…` and the last four characters, as the settings show a key (`keyHint`).
    pub fn hint(&self) -> String {
        let chars: Vec<char> = self.0.chars().collect();
        format!("…{}", chars[chars.len().saturating_sub(4)..].iter().collect::<String>())
    }

    /// `text` with every occurrence of the key replaced by `…`: for text that came from outside (a provider's error message
    /// may repeat the key it was given) before it is shown or kept.
    pub fn scrub(&self, text: &str) -> String {
        if self.0.is_empty() {
            text.to_owned()
        } else {
            text.replace(self.expose(), "…")
        }
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<hidden>)")
    }
}

/// The name of a provider's key in the `secrets` table (`keyName` of main/assistant/provider.ts): Claude keeps its original
/// name, every other provider has `aiKey.<id>`.
pub fn key_name(provider_id: &str) -> String {
    if provider_id == "anthropic" {
        "anthropicApiKey".to_owned()
    } else {
        format!("aiKey.{provider_id}")
    }
}
