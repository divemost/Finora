//! The data folder: `Finora` in the user's application-data folder. A folder of the old Electron app is never read or written.
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// `--data-dir`, else `FINORA_DATA_DIR`, else the folder named "Finora" in the application-data folder of the system. When the system
/// does not say where that is, the answer is an error: the account never goes to a temporary folder by accident.
pub fn resolve_data_dir(arg: Option<&str>) -> Result<PathBuf, String> {
    resolve(arg, |name| std::env::var_os(name), std::env::consts::OS)
}

fn resolve(arg: Option<&str>, env: impl Fn(&str) -> Option<OsString>, os: &str) -> Result<PathBuf, String> {
    let set = |name: &str| env(name).filter(|v| !v.is_empty());
    if let Some(dir) = arg.filter(|a| !a.is_empty()) {
        return Ok(dir.into());
    }
    if let Some(dir) = set("FINORA_DATA_DIR") {
        return Ok(dir.into());
    }
    app_data_base(env, os).map(|b| b.join("Finora")).ok_or_else(|| {
        "Finora could not find its data folder: the system does not say where it is. Give --data-dir or set FINORA_DATA_DIR.".to_owned()
    })
}

/// The application-data folder of the system, where each app has a folder of its own: `%APPDATA%`, `~/Library/Application
/// Support`, or `$XDG_CONFIG_HOME` (`~/.config`). `None` when the system does not say.
fn app_data_base(env: impl Fn(&str) -> Option<OsString>, os: &str) -> Option<PathBuf> {
    let set = |name: &str| env(name).filter(|v| !v.is_empty());
    let home = || set("HOME").map(PathBuf::from);
    match os {
        "windows" => set("APPDATA").map(PathBuf::from),
        "macos" => home().map(|h| h.join("Library").join("Application Support")),
        _ => set("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| home().map(|h| h.join(".config"))),
    }
}

/// Where an installed Kasboek keeps its data on this computer, if the system says where application data goes. Only ever
/// looked at with a stat for the account file; never read, written or listed.
pub fn legacy_dir() -> Option<PathBuf> {
    legacy_dir_in(|name| std::env::var_os(name), std::env::consts::OS)
}

fn legacy_dir_in(env: impl Fn(&str) -> Option<OsString>, os: &str) -> Option<PathBuf> {
    app_data_base(env, os).map(|b| b.join(kb_legacy::DATA_FOLDER))
}

/// Creates `dir` (and missing parents); folders made here are readable by the owner only on Unix. An existing folder is
/// left as it is.
pub(crate) fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |name| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| OsString::from(v))
    }

    #[test]
    fn the_flag_beats_the_variable_beats_the_default() {
        let vars = env(&[("FINORA_DATA_DIR", "/from/env"), ("HOME", "/home/a")]);
        assert_eq!(resolve(Some("/from/flag"), &vars, "linux"), Ok(PathBuf::from("/from/flag")));
        assert_eq!(resolve(None, &vars, "linux"), Ok(PathBuf::from("/from/env")));
        assert_eq!(resolve(None, env(&[("HOME", "/home/a")]), "linux"), Ok(PathBuf::from("/home/a/.config/Finora")));
    }

    #[test]
    fn each_system_uses_the_finora_folder_of_its_application_data() {
        assert_eq!(
            resolve(None, env(&[("APPDATA", "C:\\Users\\a\\AppData\\Roaming")]), "windows"),
            Ok(PathBuf::from("C:\\Users\\a\\AppData\\Roaming").join("Finora"))
        );
        assert_eq!(resolve(None, env(&[("HOME", "/Users/a")]), "macos"), Ok(PathBuf::from("/Users/a/Library/Application Support/Finora")));
        assert_eq!(resolve(None, env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/home/a")]), "linux"), Ok(PathBuf::from("/x/Finora")));
    }

    #[test]
    fn an_old_folder_of_the_other_app_is_not_the_data_folder() {
        let home = tempfile::tempdir().unwrap();
        let old = home.path().join(".config").join(kb_legacy::DATA_FOLDER);
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("account.json"), b"{}").unwrap();
        let home_var = home.path().to_str().unwrap().to_owned();
        let found = resolve(None, |name| (name == "HOME").then(|| OsString::from(&home_var)), "linux").unwrap();
        assert_eq!(found, home.path().join(".config").join("Finora"));
        assert!(!found.exists());
    }

    #[test]
    fn the_folder_of_the_old_app_is_in_the_same_base_as_ours() {
        let linux = legacy_dir_in(env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/home/a")]), "linux");
        assert_eq!(linux, Some(PathBuf::from("/x").join(kb_legacy::DATA_FOLDER)));
        let mac = legacy_dir_in(env(&[("HOME", "/Users/a")]), "macos");
        assert_eq!(mac, Some(PathBuf::from("/Users/a/Library/Application Support").join(kb_legacy::DATA_FOLDER)));
        assert_eq!(legacy_dir_in(env(&[]), "windows"), None);
    }

    #[test]
    fn no_home_is_an_error_not_the_temp_folder() {
        assert!(resolve(None, env(&[]), "linux").is_err());
        assert!(resolve(None, env(&[]), "windows").is_err());
        assert!(resolve(None, env(&[]), "macos").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn the_data_folder_is_private() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("a").join("Finora");
        create_private_dir(&dir).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        create_private_dir(&dir).unwrap();
    }
}
