//! The error of this crate: a code and a text for the person, the same pair as `AppError` of the TypeScript app (this crate
//! does not know `kb-core`; the service maps it one to one). Texts never hold a secret.
use kb_db::DbError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncError {
    pub code: String,
    pub message: String,
}

impl SyncError {
    pub fn new(code: &str, message: impl Into<String>) -> Self {
        Self { code: code.to_owned(), message: message.into() }
    }

    /// The server or the folder could not be used: sync tells the person and tries again later (`isStoreError`).
    pub fn is_store_error(&self) -> bool {
        self.code.starts_with("webdav.")
    }

    pub fn is_cancelled(&self) -> bool {
        self.code == "job.cancelled"
    }
}

impl std::fmt::Display for SyncError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for SyncError {}

impl From<DbError> for SyncError {
    fn from(e: DbError) -> Self {
        Self::new(e.code(), e.to_string())
    }
}

pub type SyncResult<T> = Result<T, SyncError>;
