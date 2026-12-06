//! The CI chain end to end: `finora-sign` (Go) made a manifest and a signature with a throwaway key over real files, and this
//! checks them with the Rust verifier the app uses. Skipped unless the workflow sets the variables:
//! - `FINORA_SIGN_E2E_DIR`: the folder with the files, `finora-update.txt` and `finora-update.txt.minisig`;
//! - `FINORA_SIGN_E2E_PUB`: the throwaway public key file (`finora-sign keygen` wrote it; it is not in keys.txt).
use kb_update::{parse_keys, verify, MANIFEST_ASSET, SIGNATURE_ASSET};
use sha2::{Digest, Sha256};
use std::path::PathBuf;

fn setting(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

#[test]
fn a_manifest_signed_by_finora_sign_verifies_with_the_rust_verifier_and_matches_the_files() {
    let (Some(dir), Some(pub_file)) = (setting("FINORA_SIGN_E2E_DIR"), setting("FINORA_SIGN_E2E_PUB")) else {
        eprintln!("skipped: FINORA_SIGN_E2E_DIR and FINORA_SIGN_E2E_PUB are not set");
        return;
    };
    let keys = parse_keys(&std::fs::read_to_string(pub_file).unwrap()).unwrap();
    assert_eq!(keys.len(), 1);
    let manifest = std::fs::read(dir.join(MANIFEST_ASSET)).unwrap();
    let signature = std::fs::read(dir.join(SIGNATURE_ASSET)).unwrap();
    let parsed = verify(&keys, &manifest, &signature).unwrap();
    assert!(!parsed.files.is_empty());
    for file in &parsed.files {
        let bytes = std::fs::read(dir.join(&file.name)).unwrap();
        assert_eq!(bytes.len() as u64, file.size, "{}", file.name);
        let hash: String = Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(hash, file.sha256, "{}", file.name);
    }
    // The built-in keys do not know the throwaway key.
    let built_in = kb_update::built_in_keys().unwrap();
    assert!(verify(&built_in, &manifest, &signature).is_err());
    // One changed byte of the manifest, or of the signature, is refused.
    let mut changed = manifest.clone();
    changed[manifest.len() - 2] ^= 1;
    assert!(verify(&keys, &changed, &signature).is_err());
    let mut changed = signature.clone();
    let at = changed.iter().position(|b| *b == b'\n').unwrap() + 5;
    changed[at] = if changed[at] == b'A' { b'B' } else { b'A' };
    assert!(verify(&keys, &manifest, &changed).is_err());
}
