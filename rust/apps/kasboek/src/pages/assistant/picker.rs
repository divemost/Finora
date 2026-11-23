//! The choices of the model: the lists the panel and Settings → Assistant offer (`claudeEfforts`, `REASONING_LEVELS` of
//! src/shared/reasoning.ts and `ASSISTANT_MODELS`), with the texts the person reads. Pure.
use kb_assistant::providers::ASSISTANT_MODELS;
use kb_i18n::Catalog;

/// `EFFORTS`.
const EFFORTS: [&str; 6] = ["off", "low", "medium", "high", "xhigh", "max"];

/// `REASONING_LEVELS`.
pub(crate) const REASONING_LEVELS: [&str; 5] = ["default", "off", "low", "medium", "high"];

/// `claudeEfforts`: "off" only where the model can stop thinking (Opus 5.5 and Fable 5.2 always think).
pub(crate) fn claude_efforts(model: &str) -> Vec<&'static str> {
    let can_stop = model == "claude-sonnet-5-5" || model == "claude-haiku-5-5";
    EFFORTS.into_iter().filter(|e| can_stop || *e != "off").collect()
}

/// The Claude models, by name.
pub(crate) fn claude_models() -> Vec<&'static str> {
    ASSISTANT_MODELS.to_vec()
}

pub(crate) fn model_name(cat: &Catalog, model: &str) -> String {
    cat.t(&format!("claude.model.{model}"))
}

/// The effort as the panel's list says it ("Medium effort"); the settings page says the level alone.
pub(crate) fn effort_option(cat: &Catalog, effort: &str) -> String {
    let level = cat.t(&format!("claude.effort.{effort}"));
    if effort == "off" {
        level
    } else {
        cat.tv("assistant.effortOption", &[("level", &level)])
    }
}

pub(crate) fn effort_level(cat: &Catalog, effort: &str) -> String {
    cat.t(&format!("claude.effort.{effort}"))
}

pub(crate) fn reasoning_level(cat: &Catalog, level: &str) -> String {
    cat.t(&format!("assistant.reasoning.{level}"))
}

pub(crate) fn reasoning_option(cat: &Catalog, level: &str) -> String {
    cat.tv("assistant.reasoningOption", &[("level", &reasoning_level(cat, level))])
}

/// The models offered for a provider that lists its own: the one chosen first, then what the provider says, then the
/// suggestions, each once and none empty.
pub(crate) fn model_options(chosen: &str, loaded: &[String], suggested: &[&str]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for m in std::iter::once(chosen).chain(loaded.iter().map(String::as_str)).chain(suggested.iter().copied()) {
        if !m.is_empty() && !out.iter().any(|o| o == m) {
            out.push(m.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_some_models_can_stop_thinking() {
        assert_eq!(claude_efforts("claude-sonnet-5-5"), ["off", "low", "medium", "high", "xhigh", "max"]);
        assert_eq!(claude_efforts("claude-opus-5-5"), ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(claude_efforts("claude-fable-5-2").first(), Some(&"low"));
    }

    #[test]
    fn the_models_of_a_provider_are_listed_once_with_the_chosen_one_first() {
        let loaded = vec!["b".to_owned(), "a".to_owned(), String::new()];
        assert_eq!(model_options("a", &loaded, &["c", "b"]), ["a", "b", "c"]);
        assert!(model_options("", &[], &[]).is_empty());
    }

    #[test]
    fn the_texts_name_the_level() {
        let cat = Catalog::new("en");
        assert_eq!(effort_option(&cat, "medium"), "Medium effort");
        assert_eq!(effort_option(&cat, "off"), "Thinking off");
        assert_eq!(reasoning_option(&cat, "default"), "Reasoning: model default");
    }
}
