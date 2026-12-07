mod winres;

use std::collections::HashMap;
use std::path::PathBuf;

fn main() {
    // `dev-start` enables --fake-device, which fakes the Windows Hello / Touch ID check. A build meant for distribution sets
    // FINORA_DIST=1 and must never carry it.
    println!("cargo::rerun-if-env-changed=FINORA_DIST");
    if std::env::var_os("CARGO_FEATURE_DEV_START").is_some() && std::env::var_os("FINORA_DIST").is_some_and(|v| !v.is_empty()) {
        panic!("the cargo feature `dev-start` (fake device, demo setup) must not be combined with FINORA_DIST (a distribution build)");
    }
    // kb-ui publishes the folder of its .slint files (DEP_KB_UI_DIR); `@kb-ui` imports its lib.slint.
    let dir = PathBuf::from(std::env::var("DEP_KB_UI_DIR").expect("kb-ui publishes its ui folder"));
    let config =
        slint_build::CompilerConfiguration::new().with_library_paths(HashMap::from([("kb-ui".to_string(), dir.join("lib.slint"))]));
    slint_build::compile_with_config("ui/app.slint", config).expect("slint compile");
    println!("cargo::rerun-if-changed=ui");
    println!("cargo::rerun-if-changed={}", dir.display());
    // Windows: the icon and the version information inside finora.exe (the window's own icon comes from ui/app.slint).
    println!("cargo::rerun-if-changed=assets/icons/finora.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows") {
        let out = PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
        let version = std::env::var("CARGO_PKG_VERSION").expect("cargo sets CARGO_PKG_VERSION");
        let res = winres::write(std::path::Path::new("assets/icons/finora.ico"), &out, &version)
            .unwrap_or_else(|e| panic!("windows resources: {e}"));
        println!("cargo::rustc-link-arg-bins={}", res.display());
    }
}
