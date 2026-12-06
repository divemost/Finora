use std::collections::HashMap;
use std::path::PathBuf;

/// The public keys of `keys.txt` that the update check trusts (one minisign key per line, `#` lines are comments).
const KEYS_TXT: &str = "../../../tools/finora-mcp/updsig/keys.txt";

/// A distribution build must carry exactly two valid, different update keys (the primary and the backup): without them every
/// update check ends in "no trusted key", so a release could never update itself. kb-update parses the same file at run time.
fn check_update_keys() {
    use base64::engine::general_purpose::STANDARD;
    use base64::Engine;
    println!("cargo::rerun-if-changed={KEYS_TXT}");
    let text = std::fs::read_to_string(KEYS_TXT).unwrap_or_else(|e| panic!("FINORA_DIST needs {KEYS_TXT}: {e}"));
    let keys: Vec<&str> = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).collect();
    let ids: Vec<Vec<u8>> = keys
        .iter()
        .map(|line| match STANDARD.decode(line) {
            Ok(raw) if raw.len() == 42 && raw.starts_with(b"Ed") => raw[2..10].to_vec(),
            _ => panic!("{KEYS_TXT} has a line that is not a minisign public key (legacy Ed)"),
        })
        .collect();
    if keys.len() != 2 || ids[0] == ids[1] {
        panic!(
            "a distribution build (FINORA_DIST) needs exactly two different update keys in {KEYS_TXT} (primary and backup), found {}; \
             without them the app could never verify an update",
            keys.len()
        );
    }
}

fn main() {
    // `dev-start` enables --fake-device, which fakes the Windows Hello / Touch ID check. A build meant for distribution sets
    // FINORA_DIST=1 and must never carry it.
    println!("cargo::rerun-if-env-changed=FINORA_DIST");
    if std::env::var_os("CARGO_FEATURE_DEV_START").is_some() && std::env::var_os("FINORA_DIST").is_some_and(|v| !v.is_empty()) {
        panic!("the cargo feature `dev-start` (fake device, demo setup) must not be combined with FINORA_DIST (a distribution build)");
    }
    if std::env::var_os("FINORA_DIST").is_some_and(|v| !v.is_empty()) {
        check_update_keys();
    }
    // kb-ui publishes the folder of its .slint files (DEP_KB_UI_DIR); `@kb-ui` imports its lib.slint.
    let dir = PathBuf::from(std::env::var("DEP_KB_UI_DIR").expect("kb-ui publishes its ui folder"));
    let config =
        slint_build::CompilerConfiguration::new().with_library_paths(HashMap::from([("kb-ui".to_string(), dir.join("lib.slint"))]));
    slint_build::compile_with_config("ui/app.slint", config).expect("slint compile");
    println!("cargo::rerun-if-changed=ui");
    println!("cargo::rerun-if-changed={}", dir.display());
}
