//! The plan the Windows update helper reads (`finora-mcp --apply-update apply.json`; `buildUpdatePlan` of src/core/update.ts).
//! The helper checks the same again; here a bad plan is caught before Finora closes.
use crate::release::safe_asset_name;
use crate::signature::{MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES};
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanTexts {
    pub waiting: String,
    pub installing: String,
    pub starting: String,
    pub failed: String,
    pub cancelled: String,
    #[serde(rename = "notClosed")]
    pub not_closed: String,
    /// Claude apps are being disconnected.
    pub disconnecting: String,
    /// Shown while Windows Installer takes long.
    #[serde(rename = "stillWorking")]
    pub still_working: String,
    #[serde(rename = "noProgress")]
    pub no_progress: String,
    pub slow: String,
    /// The last line of a failure; `{{code}}` is its public code.
    #[serde(rename = "failedNext")]
    pub failed_next: String,
}

/// `apply.json`, field for field as the helper's `updatePlan` reads it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UpdatePlan {
    pub v: u8,
    pub pid: u32,
    pub exe: String,
    pub args: Vec<String>,
    pub msi: String,
    pub sha256: String,
    pub log: String,
    pub result: String,
    #[serde(rename = "toVersion")]
    pub to_version: String,
    pub theme: String,
    pub texts: PlanTexts,
    /// The release's signed manifest (the exact text of `finora-update.txt`) and its minisign signature: the helper checks both
    /// against its own built-in keys before it does anything (`validatePlan` in tools/finora-mcp/apply.go).
    pub manifest: String,
    pub signature: String,
    /// The public code (`AREA-NNN`) of each outcome in `WINDOW_OUTCOMES`, for the last line of the helper's window.
    pub codes: BTreeMap<String, String>,
}

pub struct PlanInput<'a> {
    pub pid: u32,
    pub exe: &'a str,
    pub args: Vec<String>,
    pub msi: &'a str,
    pub sha256: &'a str,
    pub log: &'a str,
    pub result: &'a str,
    /// The folder that holds the downloaded file, the log and the result.
    pub updates_dir: &'a str,
    pub to_version: &'a str,
    pub manifest: &'a str,
    pub signature: &'a str,
    /// "light" or "dark".
    pub theme: &'a str,
    pub texts: PlanTexts,
    pub codes: BTreeMap<String, String>,
    /// Decides how paths are read (case, separators, drive letters): Windows rules or the others.
    pub windows: bool,
}

fn is_sep(c: char, windows: bool) -> bool {
    c == '/' || (windows && c == '\\')
}

/// The last part of a path (`path.basename`).
fn basename(path: &str, windows: bool) -> &str {
    path.trim_end_matches(|c| is_sep(c, windows)).rsplit(|c| is_sep(c, windows)).next().unwrap_or_default()
}

/// A path split into its root and its parts after resolving `.` and `..`, or `None` when it is not absolute. Windows paths
/// compare without regard to case; a drive letter or a share is part of the root.
fn resolve(path: &str, windows: bool) -> Option<(String, Vec<String>)> {
    let fold = |s: &str| if windows { s.to_lowercase() } else { s.to_owned() };
    let sep = |c: char| is_sep(c, windows);
    let b = path.as_bytes();
    let (root, rest) = if !windows {
        if !path.starts_with('/') {
            return None;
        }
        ("/".to_owned(), &path[1..])
    } else if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && sep(char::from(b[2])) {
        // "C:\dir" is absolute, "C:dir" (relative to the drive's current folder) is not.
        (fold(&path[..2]), &path[3..])
    } else if path.starts_with(sep) && path[1..].starts_with(sep) {
        // \\server\share\dir
        let (server, after) = path[2..].split_once(sep)?;
        let (share, rest) = after.split_once(sep).unwrap_or((after, ""));
        if server.is_empty() || share.is_empty() {
            return None;
        }
        (fold(&format!("\\\\{server}\\{share}")), rest)
    } else if path.starts_with(sep) {
        ("\\".to_owned(), &path[1..])
    } else {
        return None;
    };
    let mut parts: Vec<String> = Vec::new();
    for p in rest.split(sep) {
        match p {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(fold(p)),
        }
    }
    Some((root, parts))
}

/// `file` is inside `dir` (not `dir` itself), after resolving `..`.
fn inside_folder(dir: &str, file: &str, windows: bool) -> bool {
    let (Some((dir_root, dir_parts)), Some((root, parts))) = (resolve(dir, windows), resolve(file, windows)) else { return false };
    root == dir_root && parts.len() > dir_parts.len() && parts[..dir_parts.len()] == dir_parts[..]
}

/// The plan for the update helper; refuses anything that could make it install or write outside the updates folder.
pub fn build_update_plan(i: PlanInput<'_>) -> Result<UpdatePlan, String> {
    if !safe_asset_name(basename(i.msi, i.windows)) {
        return Err("The update file has an unsafe name.".into());
    }
    if i.sha256.len() != 64 || !i.sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("The update checksum is not a SHA-256.".into());
    }
    if i.manifest.is_empty() || i.manifest.len() > MAX_MANIFEST_BYTES || i.signature.is_empty() || i.signature.len() > MAX_SIGNATURE_BYTES {
        return Err("The update plan has no usable signed manifest.".into());
    }
    for f in [i.msi, i.log, i.result] {
        if !inside_folder(i.updates_dir, f, i.windows) {
            return Err("An update path is outside the updates folder.".into());
        }
    }
    // The installed Finora has no start arguments, and a development run can't be updated.
    if !basename(i.exe, true).eq_ignore_ascii_case("finora.exe") {
        return Err("Updating works only in the installed Finora, not in a development run. Finora was left open.".into());
    }
    if !i.args.is_empty() {
        return Err("The update plan has start arguments, which the installed Finora does not use. Finora was left open.".into());
    }
    Ok(UpdatePlan {
        v: 2,
        pid: i.pid,
        exe: i.exe.to_owned(),
        args: i.args,
        msi: i.msi.to_owned(),
        sha256: i.sha256.to_ascii_lowercase(),
        log: i.log.to_owned(),
        result: i.result.to_owned(),
        to_version: i.to_version.to_owned(),
        theme: i.theme.to_owned(),
        texts: i.texts,
        manifest: i.manifest.to_owned(),
        signature: i.signature.to_owned(),
        codes: i.codes,
    })
}

/// A per-machine install (under Program Files) can't be updated by Finora: the installer needs administrator rights, which the
/// silent update doesn't ask for. Any other folder is allowed. Paths are Windows paths (case and separators don't matter);
/// `program_files` are `%ProgramFiles%`, `%ProgramFiles(x86)%` and `%ProgramW6432%`, where set.
/// `exe` should be the resolved path (`std::fs::canonicalize`: 8.3 names, junctions and links resolved), which Windows writes with
/// a `\\?\` prefix; that prefix is read as what it stands for.
pub fn is_per_machine_install(exe: &str, program_files: &[Option<String>]) -> bool {
    let exe = without_verbatim(exe);
    program_files.iter().flatten().any(|dir| !dir.is_empty() && inside_folder(&without_verbatim(dir), &exe, true))
}

/// `\\?\C:\x` is `C:\x`, `\\?\UNC\server\share` is `\\server\share`.
fn without_verbatim(path: &str) -> String {
    match path.strip_prefix("\\\\?\\") {
        Some(rest) => match rest.strip_prefix("UNC\\") {
            Some(unc) => format!("\\\\{unc}"),
            None => rest.to_owned(),
        },
        None => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts() -> PlanTexts {
        let t = |s: &str| s.to_owned();
        PlanTexts {
            waiting: t("w"),
            installing: t("i {{version}}"),
            starting: t("s"),
            failed: t("f"),
            cancelled: t("c"),
            not_closed: t("n"),
            disconnecting: t("d"),
            still_working: t("sw"),
            no_progress: t("np"),
            slow: t("sl"),
            failed_next: t("fn {{code}}"),
        }
    }

    const WIN_DIR: &str = "C:\\Users\\a\\AppData\\Roaming\\Finora\\updates";
    const WIN_EXE: &str = "C:\\Users\\a\\AppData\\Local\\Programs\\Finora\\Finora.exe";

    /// A plan for Windows paths with the msi at `msi`; the log and the result are in the updates folder.
    fn plan(msi: &str, exe: &str, sha256: &str, args: &[&str]) -> Result<UpdatePlan, String> {
        let (log, result) = (format!("{WIN_DIR}\\install.log"), format!("{WIN_DIR}\\result.json"));
        build_update_plan(PlanInput {
            pid: 42,
            exe,
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            msi,
            sha256,
            log: &log,
            result: &result,
            updates_dir: WIN_DIR,
            to_version: "0.30.0",
            manifest: "finora-update 1\n",
            signature: "signature\n",
            theme: "dark",
            texts: texts(),
            codes: BTreeMap::from([("busy".to_owned(), "UPD-019".to_owned())]),
            windows: true,
        })
    }

    const SUM: &str = "AB12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12ab12";

    fn win(msi: &str) -> Result<UpdatePlan, String> {
        plan(msi, WIN_EXE, SUM, &[])
    }

    #[test]
    fn a_good_windows_plan_is_the_json_the_helper_reads() {
        let plan = win(&format!("{WIN_DIR}\\Finora-0.30.0-win-x64.msi")).unwrap();
        assert_eq!(plan.sha256, "ab12".repeat(16));
        let json = serde_json::to_value(&plan).unwrap();
        assert_eq!(json["v"], 2);
        assert_eq!(json["manifest"], "finora-update 1\n");
        assert_eq!(json["signature"], "signature\n");
        assert_eq!(json["toVersion"], "0.30.0");
        assert_eq!(json["texts"]["notClosed"], "n");
        assert_eq!(json["texts"]["failedNext"], "fn {{code}}");
        assert_eq!(json["texts"]["stillWorking"], "sw");
        assert_eq!(json["codes"]["busy"], "UPD-019");
        assert_eq!(json["args"], serde_json::json!([]));
        assert_eq!(json["pid"], 42);
        // The case of a Windows path does not matter.
        assert!(win(&format!("{}\\K-win-x64.msi", WIN_DIR.to_uppercase())).is_ok());
    }

    #[test]
    fn paths_outside_the_updates_folder_are_refused() {
        let outside = [
            format!("{WIN_DIR}\\..\\evil-win-x64.msi"),
            "C:\\Windows\\Temp\\evil-win-x64.msi".to_owned(),
            "D:\\Finora\\updates\\evil-win-x64.msi".to_owned(),
            WIN_DIR.to_owned(),
            "evil-win-x64.msi".to_owned(),
            "\\\\server\\share\\evil-win-x64.msi".to_owned(),
            format!("{WIN_DIR}-other\\evil-win-x64.msi"),
        ];
        for msi in outside {
            let e = win(&msi).unwrap_err();
            assert!(e.contains("outside the updates folder") || e.contains("unsafe name"), "{msi}: {e}");
        }
        assert!(win(&format!("{WIN_DIR}\\sub\\..\\ok-win-x64.msi")).is_ok());
    }

    #[test]
    fn unsafe_names_checksums_programs_and_arguments_are_refused() {
        let msi = format!("{WIN_DIR}\\a.msi");
        assert!(win(&format!("{WIN_DIR}\\a b.msi")).unwrap_err().contains("unsafe name"));
        assert!(plan(&msi, WIN_EXE, "abc", &[]).unwrap_err().contains("not a SHA-256"));
        assert!(plan(&msi, "C:\\x\\electron.exe", SUM, &[]).unwrap_err().contains("development run"));
        assert!(plan(&msi, WIN_EXE, SUM, &["--x"]).unwrap_err().contains("start arguments"));
        let (log, result) = (format!("{WIN_DIR}\\install.log"), format!("{WIN_DIR}\\result.json"));
        for (manifest, signature) in
            [("", "s"), ("m", ""), (&"m".repeat(MAX_MANIFEST_BYTES + 1)[..], "s"), ("m", &"s".repeat(MAX_SIGNATURE_BYTES + 1)[..])]
        {
            let e = build_update_plan(PlanInput {
                pid: 42,
                exe: WIN_EXE,
                args: Vec::new(),
                msi: &msi,
                sha256: SUM,
                log: &log,
                result: &result,
                updates_dir: WIN_DIR,
                to_version: "0.30.0",
                manifest,
                signature,
                theme: "dark",
                texts: texts(),
                codes: BTreeMap::new(),
                windows: true,
            })
            .unwrap_err();
            assert!(e.contains("signed manifest"), "{e}");
        }
    }

    #[test]
    fn other_systems_use_slashes_and_exact_case() {
        let ok = |msi: &str| {
            build_update_plan(PlanInput {
                pid: 1,
                exe: WIN_EXE,
                args: Vec::new(),
                msi,
                sha256: SUM,
                log: "/data/Finora/updates/l",
                result: "/data/Finora/updates/r",
                updates_dir: "/data/Finora/updates",
                to_version: "1",
                manifest: "m",
                signature: "s",
                theme: "light",
                texts: texts(),
                codes: BTreeMap::new(),
                windows: false,
            })
        };
        assert!(ok("/data/Finora/updates/K-win-x64.msi").is_ok());
        assert!(ok("/data/finora/updates/K-win-x64.msi").is_err());
        assert!(ok("/data/Finora/updates/../x/K-win-x64.msi").is_err());
        assert!(ok("data/Finora/updates/K-win-x64.msi").is_err());
    }

    #[test]
    fn a_program_files_install_is_per_machine() {
        let files = [Some("C:\\Program Files".to_owned()), Some("C:\\Program Files (x86)".to_owned()), None, Some(String::new())];
        for exe in [
            "C:\\Program Files\\Finora\\Finora.exe",
            "c:\\program files\\finora\\finora.exe",
            "C:/Program Files (x86)/Finora/Finora.exe",
            "C:\\Program Files\\Sub\\..\\Finora\\Finora.exe",
        ] {
            assert!(is_per_machine_install(exe, &files), "{exe}");
        }
        for exe in [
            "C:\\Users\\a\\AppData\\Local\\Programs\\Finora\\Finora.exe",
            "C:\\Program Files-other\\Finora.exe",
            "C:\\Program Files\\..\\Users\\a\\Finora.exe",
            "D:\\Program Files\\Finora\\Finora.exe",
            "Finora.exe",
        ] {
            assert!(!is_per_machine_install(exe, &files), "{exe}");
        }
        // A resolved path has Windows' verbatim prefix.
        assert!(is_per_machine_install("\\\\?\\C:\\Program Files\\Finora\\Finora.exe", &files));
        assert!(!is_per_machine_install("\\\\?\\C:\\Users\\a\\Finora\\Finora.exe", &files));
        assert!(is_per_machine_install("\\\\?\\UNC\\srv\\share\\Finora.exe", &[Some("\\\\srv\\share".into())]));
        // No Program Files folder known (not Windows): nothing is per-machine.
        assert!(!is_per_machine_install("C:\\Program Files\\Finora\\Finora.exe", &[None, None, None]));
    }
}
