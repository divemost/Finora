//! File names inside the data folder (src/main/paths.ts). The folder itself is `Finora` in the user's application-data folder.
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    pub data_dir: PathBuf,
    pub db_file: PathBuf,
    pub account_file: PathBuf,
    pub safety_dir: PathBuf,
}

impl Paths {
    pub fn in_dir(dir: &Path) -> Self {
        Self {
            data_dir: dir.to_path_buf(),
            db_file: dir.join("finora.db"),
            account_file: dir.join("account.json"),
            safety_dir: dir.join("safety-backups"),
        }
    }
}
