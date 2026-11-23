//! Releases and their files: version order, the release JSON of GitHub, which file is this computer's, and SHA256SUMS.
use serde_json::Value;

/// How this copy of Finora was installed, and so which release file it needs (`UpdateKind`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Msi,
    Appimage,
    Deb,
    Dmg,
}

impl Kind {
    /// The word of the contract: "msi", "appimage", "deb", "dmg".
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Msi => "msi",
            Self::Appimage => "appimage",
            Self::Deb => "deb",
            Self::Dmg => "dmg",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::Msi, Self::Appimage, Self::Deb, Self::Dmg].into_iter().find(|k| k.as_str() == text)
    }
}

/// `installKind`: `os` is `std::env::consts::OS`; `appimage` is whether the program runs from an AppImage (`APPIMAGE` is set).
pub fn install_kind(os: &str, appimage: bool) -> Option<Kind> {
    match os {
        "windows" => Some(Kind::Msi),
        "macos" => Some(Kind::Dmg),
        "linux" if appimage => Some(Kind::Appimage),
        "linux" => Some(Kind::Deb),
        _ => None,
    }
}

/// What JavaScript's `parseInt(text, 10) || 0` makes of one part of a version.
fn part(text: &str) -> f64 {
    let text = text.trim_start_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let (negative, text) = match text.as_bytes().first() {
        Some(b'-') => (true, &text[1..]),
        Some(b'+') => (false, &text[1..]),
        _ => (false, text),
    };
    let digits = &text[..text.bytes().take_while(u8::is_ascii_digit).count()];
    let value = digits.parse::<f64>().unwrap_or(0.0);
    if negative {
        -value
    } else {
        value
    }
}

fn parse_version(version: &str) -> Vec<f64> {
    let version = version.strip_prefix('v').unwrap_or(version);
    version.split('-').next().unwrap_or_default().split('.').map(part).collect()
}

/// `newer`: "0.11.2" > "0.11.1"; a leading "v" and anything after "-" are ignored; a part that is no number counts as 0.
pub fn newer(a: &str, b: &str) -> bool {
    let (x, y) = (parse_version(a), parse_version(b));
    for i in 0..x.len().max(y.len()) {
        let (p, q) = (x.get(i).copied().unwrap_or(0.0), y.get(i).copied().unwrap_or(0.0));
        if p != q {
            return p > q;
        }
    }
    false
}

/// Whether `name` is the release file of `kind` for this processor (`arch` is `std::env::consts::ARCH` or Node's name), by the
/// names the build gives them: `Finora-<version>-win-x64.msi`, `Finora-<version>-mac-arm64.dmg`,
/// `Finora-<version>-x86_64.AppImage`, `finora_<version>_amd64.deb`, case does not matter. A file of another program in the same
/// release (the converter `finora-migrate-...`) or of another app has another name and is never taken.
pub fn asset_name_matches(name: &str, kind: Kind, arch: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let prefix = if kind == Kind::Deb { "finora_" } else { "finora-" };
    if !lower.starts_with(prefix) || lower.starts_with("finora-migrate") {
        return false;
    }
    let arm = arch == "arm64" || arch == "aarch64";
    let tokens: &[&str] = if arm { &["arm64", "aarch64"] } else { &["x64", "x86_64", "amd64"] };
    let (before, after): (&[&str], &str) = match kind {
        Kind::Msi => (&["-win-"], ".msi"),
        Kind::Dmg => (&["-mac-"], ".dmg"),
        Kind::Appimage => (&["-"], ".appimage"),
        Kind::Deb => (&["-", "_"], ".deb"),
    };
    tokens.iter().any(|t| before.iter().any(|b| lower.ends_with(&format!("{b}{t}{after}"))))
}

/// `pickAsset`: the first release file for this system and processor.
pub fn pick_asset<'a, T>(assets: &'a [T], name: impl Fn(&T) -> &str, kind: Kind, arch: &str) -> Option<&'a T> {
    assets.iter().find(|a| asset_name_matches(name(a), kind, arch))
}

/// Release file names are written to disk and into the update plan for the Windows helper: letters, digits, dot, dash and
/// underscore only (`safeAssetName`).
pub fn safe_asset_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && name.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_".contains(&b))
}

/// `checksumFromSums`: the SHA-256 for `name` from a SHA256SUMS file: lines of `<hash>  <name>` or `<hash> *<name>`, the name
/// compared whole.
pub fn checksum_from_sums(text: &str, name: &str) -> Option<String> {
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line).trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
        let b = line.as_bytes();
        if b.len() > 66
            && b[..64].iter().all(u8::is_ascii_hexdigit)
            && b[64] == b' '
            && (b[65] == b' ' || b[65] == b'*')
            && &line[66..] == name
        {
            return Some(line[..64].to_ascii_lowercase());
        }
    }
    None
}

/// One file of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
    /// GitHub's own record of the file's hash, `sha256:<hex>`, when it has one.
    pub digest: Option<String>,
}

impl Asset {
    /// The SHA-256 GitHub reports for the file: 64 hex digits, lower case.
    pub fn digest_sha256(&self) -> Option<String> {
        let hex = self.digest.as_deref()?.strip_prefix("sha256:")?;
        (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| hex.to_ascii_lowercase())
    }
}

/// What the check needs of GitHub's `releases/latest` answer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Release {
    /// `tag_name`, when there is a non-empty one.
    pub tag: Option<String>,
    pub body: Option<String>,
    pub html_url: Option<String>,
    pub draft: bool,
    pub prerelease: bool,
    pub assets: Vec<Asset>,
}

impl Release {
    /// The tag without its leading "v".
    pub fn version(&self) -> Option<&str> {
        self.tag.as_deref().map(|t| t.strip_prefix('v').unwrap_or(t))
    }
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// The release from GitHub's JSON. A file without a name or an address is left out.
pub fn parse_release(v: &Value) -> Release {
    let assets = v
        .get("assets")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    Some(Asset {
                        name: text(a, "name")?,
                        url: text(a, "browser_download_url")?,
                        size: a.get("size").and_then(Value::as_u64),
                        digest: text(a, "digest"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Release {
        tag: text(v, "tag_name").filter(|t| !t.is_empty()),
        body: text(v, "body"),
        html_url: text(v, "html_url"),
        draft: v.get("draft").and_then(Value::as_bool).unwrap_or(false),
        prerelease: v.get("prerelease").and_then(Value::as_bool).unwrap_or(false),
        assets,
    }
}

/// The checksum file of a release: `SHA256SUMS` or `SHA256SUMS.txt`.
pub fn sums_asset(assets: &[Asset]) -> Option<&Asset> {
    assets.iter().find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS") || a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn versions_compare_like_the_typescript() {
        assert!(newer("0.11.2", "0.11.1"));
        assert!(newer("v1.0.0", "0.99.99"));
        assert!(!newer("0.11.1", "0.11.1"));
        assert!(!newer("0.11.1", "0.11.2"));
        assert!(newer("1.2", "1.1.9"));
        assert!(!newer("1.2", "1.2.0"));
        assert!(newer("1.2.1", "1.2"));
        assert!(!newer("1.2.0-beta.1", "1.2.0"));
        assert!(newer("0.10.0", "0.9.0"));
        assert!(newer("2.x", "1.9"));
        assert!(!newer("abc", "0.0.1"));
        assert!(newer("1.0.0", "garbage"));
        assert!(newer("+3.0", "2.9"));
        assert!(!newer("1.0e3", "2.0"));
        assert!(!newer("", ""));
    }

    #[test]
    fn the_install_kind_follows_the_system() {
        assert_eq!(install_kind("windows", false), Some(Kind::Msi));
        assert_eq!(install_kind("macos", false), Some(Kind::Dmg));
        assert_eq!(install_kind("linux", true), Some(Kind::Appimage));
        assert_eq!(install_kind("linux", false), Some(Kind::Deb));
        assert_eq!(install_kind("freebsd", false), None);
        assert_eq!(Kind::parse("appimage"), Some(Kind::Appimage));
        assert_eq!(Kind::parse("exe"), None);
    }

    #[test]
    fn each_target_picks_its_own_file() {
        let names = [
            "Finora-0.30.0-win-x64.msi",
            "Finora-0.30.0-win-arm64.msi",
            "Finora-0.30.0-mac-x64.dmg",
            "Finora-0.30.0-mac-arm64.dmg",
            "Finora-0.30.0-x86_64.AppImage",
            "Finora-0.30.0-arm64.AppImage",
            "finora_0.30.0_amd64.deb",
            "finora_0.30.0_arm64.deb",
            "SHA256SUMS.txt",
        ];
        let pick = |kind, arch| pick_asset(&names, |n| n, kind, arch).copied();
        assert_eq!(pick(Kind::Msi, "x86_64"), Some("Finora-0.30.0-win-x64.msi"));
        assert_eq!(pick(Kind::Msi, "aarch64"), Some("Finora-0.30.0-win-arm64.msi"));
        assert_eq!(pick(Kind::Dmg, "x64"), Some("Finora-0.30.0-mac-x64.dmg"));
        assert_eq!(pick(Kind::Dmg, "arm64"), Some("Finora-0.30.0-mac-arm64.dmg"));
        assert_eq!(pick(Kind::Appimage, "x86_64"), Some("Finora-0.30.0-x86_64.AppImage"));
        assert_eq!(pick(Kind::Appimage, "aarch64"), Some("Finora-0.30.0-arm64.AppImage"));
        assert_eq!(pick(Kind::Deb, "x86_64"), Some("finora_0.30.0_amd64.deb"));
        assert_eq!(pick(Kind::Deb, "arm64"), Some("finora_0.30.0_arm64.deb"));
        assert_eq!(pick_asset(&names[..2], |n| n, Kind::Dmg, "x86_64"), None);
        // Other processors count as x64, as in the TypeScript.
        assert_eq!(pick(Kind::Msi, "riscv64"), Some("Finora-0.30.0-win-x64.msi"));
    }

    #[test]
    fn names_must_end_the_way_the_build_names_them() {
        assert!(asset_name_matches("FINORA-1-WIN-X64.MSI", Kind::Msi, "x86_64"));
        assert!(!asset_name_matches("Finora-1-win-x64.msi.exe", Kind::Msi, "x86_64"));
        assert!(!asset_name_matches("Finora-1-win-x64.msi", Kind::Msi, "aarch64"));
        assert!(!asset_name_matches("Finora-1x64.AppImage", Kind::Appimage, "x86_64"));
        assert!(asset_name_matches("finora_1_amd64.deb", Kind::Deb, "x86_64"));
        assert!(!asset_name_matches("finora_1_amd64.deb", Kind::Appimage, "x86_64"));
    }

    #[test]
    fn only_files_named_for_this_app_are_taken() {
        let right = ["Finora-1.0.0-win-x64.msi", "Finora-1.0.0-mac-x64.dmg", "Finora-1.0.0-x86_64.AppImage", "finora_1.0.0_amd64.deb"];
        let kinds = [Kind::Msi, Kind::Dmg, Kind::Appimage, Kind::Deb];
        for (name, kind) in right.iter().zip(kinds) {
            assert!(asset_name_matches(name, kind, "x86_64"), "{name}");
        }
        for other in
            ["Other-1.0.0-win-x64.msi", "K-win-x64.msi", "win-x64.msi", "finora-migrate-1.0.0-win-x64.msi", "Finora_1.0.0_win-x64.msi"]
        {
            assert!(!asset_name_matches(other, Kind::Msi, "x86_64"), "{other}");
        }
        assert!(!asset_name_matches("finora-1.0.0-amd64.deb", Kind::Deb, "x86_64"));
        assert!(!asset_name_matches("Finora_1.0.0_amd64.deb", Kind::Appimage, "x86_64"));
        let migrate = ["finora-migrate-1.0.0-win-x64.exe", "finora-migrate-1.0.0-mac-arm64", "finora-migrate-1.0.0-linux-x86_64.zip"];
        for kind in kinds {
            assert_eq!(pick_asset(&migrate, |n| n, kind, "x86_64"), None);
        }
    }

    #[test]
    fn only_plain_names_are_safe() {
        assert!(safe_asset_name("Finora-0.30.0-win-x64.msi"));
        for bad in ["", ".", "..", "a/b.msi", "a\\b.msi", "a b.msi", "../x.msi", "é.msi", "a\0.msi", "a:b.msi"] {
            assert!(!safe_asset_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn checksums_are_read_from_a_sums_file() {
        let hash = "ab".repeat(32);
        let upper = "CD".repeat(32);
        let sums = format!("{hash}  one.msi\r\n{upper} *two.msi\n\n  {hash}  three.msi  \n{hash} four.msi\n{}  five.msi\n", "e".repeat(63));
        assert_eq!(checksum_from_sums(&sums, "one.msi"), Some(hash.clone()));
        assert_eq!(checksum_from_sums(&sums, "two.msi"), Some("cd".repeat(32)));
        assert_eq!(checksum_from_sums(&sums, "three.msi"), Some(hash));
        assert_eq!(checksum_from_sums(&sums, "four.msi"), None);
        assert_eq!(checksum_from_sums(&sums, "five.msi"), None);
        assert_eq!(checksum_from_sums(&sums, "one.ms"), None);
        assert_eq!(checksum_from_sums(&sums, "ne.msi"), None);
    }

    #[test]
    fn a_release_is_read_loosely() {
        let r = parse_release(&json!({
            "tag_name": "v0.30.0", "body": "notes", "html_url": "https://github.com/x", "draft": false, "prerelease": true,
            "assets": [
                { "name": "a.msi", "browser_download_url": "https://github.com/a", "size": 5, "digest": "sha256:ABCDEF" },
                { "name": "no-url" },
                { "browser_download_url": "https://github.com/b" },
                { "name": "SHA256SUMS.txt", "browser_download_url": "https://github.com/s", "size": 1.5 }
            ]
        }));
        assert_eq!(
            (r.tag.as_deref(), r.version(), r.body.as_deref(), r.prerelease, r.draft),
            (Some("v0.30.0"), Some("0.30.0"), Some("notes"), true, false)
        );
        assert_eq!(r.assets.len(), 2);
        assert_eq!(r.assets[0].size, Some(5));
        assert_eq!(r.assets[1].size, None);
        assert_eq!(r.assets[0].digest_sha256(), None, "not 64 hex digits");
        assert_eq!(sums_asset(&r.assets).map(|a| a.name.as_str()), Some("SHA256SUMS.txt"));
        assert_eq!(parse_release(&json!({ "tag_name": "" })).tag, None);
        assert_eq!(parse_release(&json!(null)), Release::default());
        let hex = "Ab".repeat(32);
        let a = Asset { name: String::new(), url: String::new(), size: None, digest: Some(format!("sha256:{hex}")) };
        assert_eq!(a.digest_sha256(), Some(hex.to_ascii_lowercase()));
    }
}
