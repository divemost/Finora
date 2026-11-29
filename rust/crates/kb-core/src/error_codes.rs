//! The public error codes: `error_codes.json` maps the internal code of an `AppError` (`auth.failed`) to the code a person
//! can read out to support (`AUTH-013`). The numbers are assigned once and never reused. It is a lookup only: the code never
//! travels in the error data the operations exchange (the parity check compares those). The registry is the master of
//! `src/shared/error-codes.json`: it holds all of its codes with the same numbers, plus the codes only this app raises.
//!
//! - `GEN-000` stands for a code that is not registered, `GEN-001` is `op.failed`.
//! - `aiOnly` lists the codes only the assistant or a tool ever sees; they need no translated text.
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::OnceLock;

const REGISTRY: &str = include_str!("error_codes.json");

/// The public code of an error that is not in the registry.
pub const UNREGISTERED: &str = "GEN-000";

#[derive(Deserialize)]
#[serde(bound(deserialize = "'de: 'static"))]
struct Registry {
    #[serde(rename = "aiOnly")]
    ai_only: Vec<&'static str>,
    #[serde(flatten)]
    codes: HashMap<&'static str, &'static str>,
}

fn registry() -> &'static Registry {
    static CELL: OnceLock<Registry> = OnceLock::new();
    CELL.get_or_init(|| serde_json::from_str(REGISTRY).expect("error_codes.json is valid"))
}

/// The public code (`AUTH-013`) of an internal error code; `GEN-000` when the code is not registered.
pub fn public(code: &str) -> &'static str {
    registry().codes.get(code).copied().unwrap_or(UNREGISTERED)
}

/// Whether only the assistant or a tool sees this code (no translated text needed).
pub fn ai_only(code: &str) -> bool {
    registry().ai_only.contains(&code)
}

/// Every registered `(internal code, public code)`, in no particular order.
pub fn all() -> impl Iterator<Item = (&'static str, &'static str)> {
    registry().codes.iter().map(|(k, v)| (*k, *v))
}

#[cfg(test)]
mod tests;
