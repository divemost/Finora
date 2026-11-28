//! What the seals need to know about the data folder: whether it holds an account that only the native key opens.
use crate::error::OsealError;
use kb_session::seal::SEAL_NONE;
use std::io::Read;
use std::path::Path;

const ACCOUNT_FILE: &str = "account.json";
const FILE_CAP: u64 = 1 << 20;

fn read_capped(path: &Path) -> Result<Vec<u8>, OsealError> {
    let mut out = Vec::new();
    std::fs::File::open(path)?.take(FILE_CAP + 1).read_to_end(&mut out)?;
    if out.len() as u64 > FILE_CAP {
        return Err(OsealError::Failed);
    }
    Ok(out)
}

/// Whether this data folder (or an erased copy of it that could be restored) may hold an account that only the native
/// wrap key opens. Errs on the side of `true`: an unreadable, damaged or unknown account.json must never lead to
/// the wrap key being thrown away. `false` only for: no account yet, or a plain (`none`) one.
pub fn holds_native_account(data_dir: &Path) -> bool {
    let mut files = vec![data_dir.join(ACCOUNT_FILE)];
    if let Ok(erased) = std::fs::read_dir(data_dir.join("erased")) {
        files.extend(erased.filter_map(|e| Some(e.ok()?.path().join(ACCOUNT_FILE))));
    }
    files.iter().any(|path| match read_capped(path) {
        Err(OsealError::Io(std::io::ErrorKind::NotFound)) => false,
        Err(_) => true,
        Ok(bytes) => match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(json) => json.get("seal").and_then(|v| v.as_str()) != Some(SEAL_NONE),
            Err(_) => true,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_account(dir: &Path, seal: &str) {
        std::fs::write(dir.join(ACCOUNT_FILE), format!(r#"{{"format":"finora-account","version":2,"seal":"{seal}","data":"AAAA"}}"#))
            .unwrap();
    }

    #[test]
    fn native_accounts_are_recognised_conservatively() {
        let dir = tempfile::tempdir().unwrap();
        assert!(!holds_native_account(dir.path()), "no account");
        write_account(dir.path(), "none");
        assert!(!holds_native_account(dir.path()), "plain");
        write_account(dir.path(), "os-native");
        assert!(holds_native_account(dir.path()));
        write_account(dir.path(), "something else");
        assert!(holds_native_account(dir.path()), "unknown: keep the key");
        std::fs::write(dir.path().join(ACCOUNT_FILE), b"not json").unwrap();
        assert!(holds_native_account(dir.path()), "damaged: keep the key");
        // Only an erased copy that could be restored.
        std::fs::remove_file(dir.path().join(ACCOUNT_FILE)).unwrap();
        let erased = dir.path().join("erased").join("1790000000000");
        std::fs::create_dir_all(&erased).unwrap();
        write_account(&erased, "os-native");
        assert!(holds_native_account(dir.path()));
    }
}
