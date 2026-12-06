//! What a person sees of an error: a text in their language and a public code (`AUTH-013`), never the English message of
//! the core. The internal code and the message belong in the log. An error that is not registered, or `op.failed`, gets the
//! generic text and `GEN-000` / `GEN-001`.
use crate::app::Ctl;
use kb_core::error_codes::{public, UNREGISTERED};
use kb_core::memory::{MEMORY_LIMIT, MEMORY_MAX_LENGTH};
use kb_i18n::Catalog;
use kb_service::AppError;
use slint::ComponentHandle;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ErrorView {
    pub text: String,
    /// The public code, `AREA-NNN`.
    pub code: String,
}

impl ErrorView {
    /// The text and, under it, the line with the code: what a screen or a toast shows. A wrong password or code is no problem
    /// to report: it gets no code line, so no Report button follows it.
    pub fn shown(&self, cat: &Catalog) -> String {
        if self.code == public("auth.failed") {
            return self.text.clone();
        }
        format!("{}\n{}", self.text, cat.tv("errors.codeLine", &[("code", &self.code)]))
    }
}

/// The operation an `op.not_ported` message names (`The operation x is not ported…` or `x is not ported…`).
fn not_ported_op(message: &str) -> &str {
    let name = message.strip_prefix("The operation ").unwrap_or(message);
    name.split_once(" is not ported").map_or(name, |(op, _)| op)
}

/// Where a failed sign-in happened. The core answers `auth.failed` for several cases; the screen knows which one it was and
/// picks the words (no backend change).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ctx {
    /// The lock screen: with a device button (no password) or a password, whether a 2FA code was asked, and whether a backup
    /// password is there to fall back on.
    Unlock { two_factor: bool, device: bool, backup: bool },
    /// The recovery key on the lock screen.
    Recovery,
    /// "Enter your password again" before a sensitive change; `backup`: the account has a backup password, which the page
    /// offers when the device check does not confirm.
    Reauth { backup: bool },
    /// Turning 2FA on: the code from the new app.
    TotpSetup,
    /// Turning 2FA off.
    TotpOff,
    /// Opening an export or backup file.
    Import { two_factor: bool, recovery: bool },
}

impl Ctx {
    /// The key of the text for a wrong credential (`auth.failed`, `transfer.wrong_credentials`) here.
    fn wrong_key(self, code: &str) -> Option<&'static str> {
        match (self, code) {
            (Ctx::Unlock { device: true, backup: true, .. }, "auth.device_failed") => Some("auth.deviceFailedPassword"),
            (Ctx::Reauth { backup: true }, "auth.device_failed") => Some("auth.deviceFailedReauth"),
            (Ctx::Unlock { device: true, .. }, "auth.failed") | (Ctx::TotpOff, "auth.failed") => Some("auth.wrongCode"),
            (Ctx::Unlock { two_factor: true, .. }, "auth.failed") => Some("auth.wrongPasswordOrCode"),
            (Ctx::Unlock { .. } | Ctx::Reauth { .. }, "auth.failed") => Some("auth.wrongPassword"),
            (Ctx::Recovery, "auth.failed") => Some("auth.wrongRecoveryKey"),
            (Ctx::TotpSetup, "auth.failed") => Some("auth.wrongCodeSetup"),
            (Ctx::Import { recovery: true, .. }, "transfer.wrong_credentials") => Some("auth.wrongRecoveryKeyFile"),
            _ => None,
        }
    }
}

/// The name of the device check on this system, for texts that have `{{name}}`.
pub fn default_device_name(cat: &Catalog) -> String {
    cat.t(if cfg!(target_os = "macos") { "auth.touchId" } else { "auth.windowsHello" })
}

/// `names`: the assistant's name and company for the texts that have them (the catalog's own until the status says).
pub fn error_view(cat: &Catalog, names: Option<(&str, &str)>, e: &AppError) -> ErrorView {
    error_view_in(cat, names, &default_device_name(cat), None, e)
}

/// `error_view` for a screen that knows what was being done (`ctx`) and which device check (`device`: "Touch ID") is in use.
pub fn error_view_in(cat: &Catalog, names: Option<(&str, &str)>, device: &str, ctx: Option<Ctx>, e: &AppError) -> ErrorView {
    let code = public(&e.code).to_owned();
    if let Some(key) = ctx.and_then(|c| c.wrong_key(&e.code)) {
        return ErrorView { text: cat.tv(key, &[("name", device)]), code };
    }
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
    let vars = [
        ("ai", ai),
        ("aiCompany", company),
        ("status", status.as_str()),
        ("detail", detail.as_str()),
        ("limit", &limit),
        ("max", &max),
        ("name", device),
    ];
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

/// What the update status says went wrong (`errorCode` and `errorVars`): the text of `errors.<code>` with the values the failure
/// carries (`version`, `exitCode`, `status`), and the public code. A code without a text gets the generic one.
pub fn update_error_view(cat: &Catalog, code: &str, vars: &serde_json::Value) -> ErrorView {
    let pairs: Vec<(&str, &str)> =
        vars.as_object().map(|m| m.iter().filter_map(|(k, v)| Some((k.as_str(), v.as_str()?))).collect()).unwrap_or_default();
    let key = format!("errors.{}", code.replace('.', "_"));
    let public_code = public(code);
    let found = Some(cat.tv(&key, &pairs)).filter(|text| *text != key && public_code != UNREGISTERED && code != "op.failed");
    ErrorView { text: found.unwrap_or_else(|| cat.t("errors.unknown")), code: public_code.to_owned() }
}

impl Ctl {
    pub(crate) fn error_view(&self, e: &AppError) -> ErrorView {
        self.error_view_in(None, e)
    }

    /// The device check's name: the one the lock screen shows, else this system's.
    fn device_label(&self) -> String {
        let shown = self.ui.upgrade().map(|ui| ui.global::<crate::Lock>().get_device_name().to_string()).unwrap_or_default();
        if shown.is_empty() {
            default_device_name(&self.cat)
        } else {
            shown
        }
    }

    pub(crate) fn error_view_in(&self, ctx: Option<Ctx>, e: &AppError) -> ErrorView {
        let (ai, company) = self.assistant_names();
        error_view_in(&self.cat, Some((&ai, &company)), &self.device_label(), ctx, e)
    }

    /// The text of an error that happened while doing `ctx`, with the code line.
    pub(crate) fn error_shown_in(&self, ctx: Ctx, e: &AppError) -> String {
        self.error_view_in(Some(ctx), e).shown(&self.cat)
    }

    /// `error_view` as the one text a screen shows: the text and the code line.
    pub(crate) fn error_shown(&self, e: &AppError) -> String {
        self.error_view(e).shown(&self.cat)
    }
}

#[cfg(test)]
mod tests;
