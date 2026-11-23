//! Sync between computers through a shared folder or a WebDAV server (no server of ours): the engine (hybrid logical clocks, change
//! files, conflicts), the stores and the sync service. A port of src/core/sync*.ts and src/main/sync/service.ts; a computer
//! running the Electron app and one running this code sync with each other through the same files.
//!
//! - [`engine`]: flush and apply of changes on a database (SQL lives in `kb-db`, `queries/sync.rs`).
//! - [`store`] and [`webdav`]: where the files live; the WebDAV store talks through a [`webdav::Transport`] that the service fills
//!   in with its one HTTP client (TLS verification is never switched off there).
//! - [`service`]: the sync cycle, joining, attaching and stopping, over a [`service::Host`] (the database worker, dialogs, the
//!   snapshot export).
pub mod engine;
pub mod error;
mod jsjson;
pub mod service;
pub mod store;
mod time;
pub mod webdav;

pub use error::{SyncError, SyncResult};
pub use service::{push_before_lock, remove_sync_leftovers, Host, Place, SyncService, WebDavInput};
