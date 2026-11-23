//! Where sync files live: a folder that a cloud app keeps in step, or a WebDAV server (Nextcloud, ownCloud, Synology, QNAP, Koofr,
//! pCloud, a NAS, ...). Only encrypted files go there either way. Port of src/core/sync-store.ts and sync-store-folder.ts.
//! Paths are relative to the "Kasboek sync" folder, with "/" between parts.
use crate::error::{SyncError, SyncResult};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const SYNC_DIR: &str = "Kasboek sync";

/// One entry of a folder listing.
#[derive(Debug, Clone, PartialEq)]
pub struct StoreEntry {
    pub name: String,
    pub dir: bool,
    /// Last change, ms since 1970 (0 when unknown).
    pub mtime: f64,
}

pub trait SyncStore {
    /// Shown to the person: a folder path or the server address.
    fn label(&self) -> &str;
    /// The file, or `None` when it isn't there. A file longer than `max_len` bytes is refused (`None` for a folder, an error for a
    /// server: what a server sends is not trusted to be small).
    fn read(&self, path: &str, max_len: u64) -> SyncResult<Option<Vec<u8>>>;
    /// Replaces the file as a whole: readers see the old or the new file, never half of one.
    fn write(&self, path: &str, data: &[u8]) -> SyncResult<()>;
    /// The entries in a folder; empty when it doesn't exist.
    fn list(&self, dir: &str) -> SyncResult<Vec<StoreEntry>>;
    /// Creates the folder and its parents; fine when it exists.
    fn mkdir(&self, dir: &str) -> SyncResult<()>;
    /// Fine when the file doesn't exist.
    fn remove(&self, path: &str) -> SyncResult<()>;
}

/// A failure that is not one of the store's own codes: told as `Sync failed: ..., Kasboek will try again`.
pub(crate) fn io_failure(e: impl std::fmt::Display) -> SyncError {
    SyncError::new("sync.failed", format!("Sync failed: {e}. Kasboek will try again."))
}

/// Eight random lowercase hex digits, for the names of partial files.
pub(crate) fn random_suffix() -> String {
    kb_crypto::encoding::hex_encode(kb_crypto::random_bytes::<4>())
}

/// Sync through a folder on this computer that a cloud app (OneDrive, Dropbox, iCloud Drive, ...) keeps in step.
pub struct FolderStore {
    label: String,
    root: PathBuf,
}

impl FolderStore {
    /// `folder` is the folder the person chose; the files go into "Kasboek sync" inside it.
    pub fn new(folder: &Path) -> Self {
        Self { label: folder.to_string_lossy().into_owned(), root: folder.join(SYNC_DIR) }
    }

    fn path(&self, path: &str) -> SyncResult<PathBuf> {
        let mut out = self.root.clone();
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if matches!(part, "." | "..") || part.contains(['\\', ':', '\0']) {
                return Err(io_failure("bad path"));
            }
            out.push(part);
        }
        Ok(out)
    }
}

impl SyncStore for FolderStore {
    fn label(&self) -> &str {
        &self.label
    }

    fn read(&self, path: &str, max_len: u64) -> SyncResult<Option<Vec<u8>>> {
        let file = self.path(path)?;
        let read = || -> std::io::Result<Option<Vec<u8>>> {
            if fs::metadata(&file)?.len() > max_len {
                return Ok(None);
            }
            fs::read(&file).map(Some)
        };
        Ok(read().unwrap_or(None))
    }

    fn write(&self, path: &str, data: &[u8]) -> SyncResult<()> {
        let file = self.path(path)?;
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent).map_err(io_failure)?;
        }
        let mut name = file.as_os_str().to_owned();
        name.push(format!(".{}.partial", random_suffix()));
        let tmp = PathBuf::from(name);
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let written =
            options.open(&tmp).and_then(|mut f| f.write_all(data).and_then(|()| f.sync_all())).and_then(|()| fs::rename(&tmp, &file));
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written.map_err(io_failure)
    }

    fn list(&self, dir: &str) -> SyncResult<Vec<StoreEntry>> {
        let folder = self.path(dir)?;
        let Ok(entries) = fs::read_dir(&folder) else { return Ok(Vec::new()) };
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.ends_with(".partial") {
                continue;
            }
            let dir = entry.file_type().is_ok_and(|t| t.is_dir());
            // Removed meanwhile: no time.
            let mtime = fs::metadata(entry.path())
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
            out.push(StoreEntry { name, dir, mtime });
        }
        Ok(out)
    }

    fn mkdir(&self, dir: &str) -> SyncResult<()> {
        fs::create_dir_all(self.path(dir)?).map_err(io_failure)
    }

    fn remove(&self, path: &str) -> SyncResult<()> {
        match fs::remove_file(self.path(path)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_failure(e)),
        }
    }
}
