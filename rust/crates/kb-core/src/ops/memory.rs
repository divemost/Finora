//! `memory.list`, `.remember`, `.add`, `.update`, `.forget`, `.forgetAll`, `.setEnabled`: what the assistant remembers (src/core/memory.ts).
use super::run;
use crate::core::{Core, Done};
use crate::error::AppResult;
use crate::input::{Empty, Id, LenVec, Trimmed};
use crate::memory::{forget, forget_all, looks_sensitive, memory_state, remember, set_memory_enabled, update_memory, SENSITIVE_MESSAGE};
use kb_db::Store;
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub fn list<S: Store>(core: &Core<S>, raw: Value) -> AppResult<Done> {
    run(raw, |_: Empty| memory_state(core.db()?))
}

/// The text the assistant offers: refused before anyone is asked to approve it (`.refine((t) => !looksSensitive(t), SENSITIVE_MESSAGE)`).
#[derive(Serialize)]
#[serde(transparent)]
struct SafeText(Trimmed<1, 300>);

impl<'de> Deserialize<'de> for SafeText {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let t = Trimmed::<1, 300>::deserialize(d)?;
        if looks_sensitive(&t.0) {
            Err(de::Error::custom(SENSITIVE_MESSAGE))
        } else {
            Ok(Self(t))
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RememberIn {
    text: SafeText,
}

pub fn remember_op<S: Store>(core: &Core<S>, raw: Value) -> AppResult<Done> {
    run(raw, |i: RememberIn| remember(core.db()?, &i.text.0 .0, "assistant"))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct AddIn {
    text: Trimmed<1, 300>,
}

pub fn add<S: Store>(core: &Core<S>, raw: Value) -> AppResult<Done> {
    run(raw, |i: AddIn| remember(core.db()?, &i.text.0, "person"))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UpdateIn {
    id: Id,
    text: Trimmed<1, 300>,
}

pub fn update<S: Store>(core: &Core<S>, raw: Value) -> AppResult<Done> {
    run(raw, |i: UpdateIn| update_memory(core.db()?, i.id.0, &i.text.0))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ForgetIn {
    ids: LenVec<Id, 1, 50>,
}

pub fn forget_op<S: Store>(core: &Core<S>, raw: Value) -> AppResult<Done> {
    run(raw, |i: ForgetIn| {
        let ids: Vec<i64> = i.ids.0.iter().map(|id| id.0).collect();
        forget(core.db()?, &ids)
    })
}

pub fn forget_all_op<S: Store>(core: &Core<S>, raw: Value) -> AppResult<Done> {
    run(raw, |_: Empty| forget_all(core.db()?))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct EnabledIn {
    enabled: bool,
}

pub fn set_enabled<S: Store>(core: &Core<S>, raw: Value) -> AppResult<Done> {
    run(raw, |i: EnabledIn| set_memory_enabled(core.db()?, i.enabled))
}

/// The operations of this file, for the test that compares them with the contract.
pub(super) const PORTED: &[&str] =
    &["memory.list", "memory.remember", "memory.add", "memory.update", "memory.forget", "memory.forgetAll", "memory.setEnabled"];

pub(super) fn handler<S: Store>(name: &str) -> Option<super::Handler<S>> {
    Some(match name {
        "memory.list" => list::<S>,
        "memory.remember" => remember_op::<S>,
        "memory.add" => add::<S>,
        "memory.update" => update::<S>,
        "memory.forget" => forget_op::<S>,
        "memory.forgetAll" => forget_all_op::<S>,
        "memory.setEnabled" => set_enabled::<S>,
        _ => return None,
    })
}
