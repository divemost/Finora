//! What a person sees of an error: a text in their language and a public code (`AUTH-013`), never the English message of
//! the core. The internal code and the message belong in the log. An error that is not registered, or `op.failed`, gets the
//! generic text and `GEN-000` / `GEN-001`.
use crate::app::Ctl;
use kb_core::error_codes::{public, UNREGISTERED};
use kb_core::memory::{MEMORY_LIMIT, MEMORY_MAX_LENGTH};
use kb_i18n::Catalog;
use kb_service::AppError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorView {
    pub text: String,
    /// The public code, `AREA-NNN`.
    pub code: String,
}

impl ErrorView {
    /// The text and, under it, the line with the code: what a screen or a toast shows.
    pub fn shown(&self, cat: &Catalog) -> String {
        format!("{}\n{}", self.text, cat.tv("errors.codeLine", &[("code", &self.code)]))
    }
}

/// The operation an `op.not_ported` message names (`The operation x is not ported…` or `x is not ported…`).
fn not_ported_op(message: &str) -> &str {
    let name = message.strip_prefix("The operation ").unwrap_or(message);
    name.split_once(" is not ported").map_or(name, |(op, _)| op)
}

/// `names`: the assistant's name and company for the texts that have them (the catalog's own until the status says).
pub fn error_view(cat: &Catalog, names: Option<(&str, &str)>, e: &AppError) -> ErrorView {
    let code = public(&e.code).to_owned();
    if e.code == "op.not_ported" {
        return ErrorView { text: cat.tv("native.opNotPorted", &[("op", not_ported_op(&e.message))]), code };
    }
    let details = e.details.as_ref();
    let kind = details.and_then(|d| d["kind"].as_str());
    let status = details.and_then(|d| d["status"].as_i64()).map(|s| s.to_string()).unwrap_or_default();
    let detail = match details.and_then(|d| d["message"].as_str()) {
        Some(m) if !m.is_empty() => format!(" ({m})"),
        _ => String::new(),
    };
    let (ai, company) = match names {
        Some((ai, company)) => (ai, if company.is_empty() { ai } else { company }),
        None => ("Claude", "Anthropic"),
    };
    let (limit, max) = (MEMORY_LIMIT.to_string(), MEMORY_MAX_LENGTH.to_string());
    let vars =
        [("ai", ai), ("aiCompany", company), ("status", status.as_str()), ("detail", detail.as_str()), ("limit", &limit), ("max", &max)];
    let base = format!("errors.{}", e.code.replace('.', "_"));
    // A failure of the provider has one text per kind (`errorKey` in src/shared/error-text.ts).
    let mut keys = Vec::new();
    if let (Some(kind), "assistant.failed") = (kind, e.code.as_str()) {
        keys.push(format!("{base}_{kind}"));
    }
    keys.push(base);
    let found = keys.iter().find_map(|key| Some(cat.tv(key, &vars)).filter(|text| text != key));
    let text = match found {
        Some(text) if code != UNREGISTERED && e.code != "op.failed" => text,
        _ => cat.t("errors.unknown"),
    };
    ErrorView { text, code }
}

impl Ctl {
    pub(crate) fn error_view(&self, e: &AppError) -> ErrorView {
        let (ai, company) = self.assistant_names();
        error_view(&self.cat, Some((&ai, &company)), e)
    }

    /// `error_view` as the one text a screen shows: the text and the code line.
    pub(crate) fn error_shown(&self, e: &AppError) -> String {
        self.error_view(e).shown(&self.cat)
    }
}

#[cfg(test)]
mod tests;
