//! The in-app assistant, as far as it does not touch the database or the operating system (docs/rust-port-plan.md section 11.2,
//! batch A1; the chat loop is batch A2). It sits on `kb-core` (the contract, the operation table, the masking of `kb-rules`) and
//! knows neither `kb-service` nor `kb-db`: the service hands it settings as JSON, an [`HttpClient`] and a secret, and takes its
//! answers.
//!
//! * [`http`] is the seam to the network. `kb-service` has the one real client behind its own `Http` trait and adapts it; this
//!   crate cannot depend on `kb-service` (which depends on this crate), so it defines the few types it needs.
//! * [`providers`] holds what is kept per provider in the settings (presets, address, models, the list of custom providers) and
//!   the two HTTP clients: Claude's (`claude`) and the OpenAI-compatible one (`openai`).
//! * [`sse`] reads server-sent events as the TypeScript does.
//! * [`tools`] and [`permissions`]: the tool table made from the contract, what each tool may do without asking, and the
//!   masking every tool result goes through before the model sees it.
//! * [`status`] is the `AssistantStatus` the panel shows.
//! * [`chat`] is the conversation (batch A2): [`loop`] is its tool loop, [`page_context`] the page the person has open as text for
//!   the model, [`precheck`] the check of a tool call's input, and `providers::{claude_chat, openai_chat}` the two chat calls.
//!
//! Privacy rules kept here: an API key is a [`Secret`] (zeroed when dropped, never printed), it only goes to the address of its own
//! provider, and nothing that reaches an error message or a result contains it.
pub mod chat;
pub mod http;
pub mod import_check;
pub mod insights_run;
pub mod jobs;
pub mod r#loop;
pub mod page_context;
pub mod pdf_assist;
pub mod permissions;
pub mod precheck;
pub mod providers;
pub mod secret;
pub mod sse;
pub mod status;
pub mod tools;

pub use http::{Failure, HttpClient, Request, Response};
pub use secret::Secret;
