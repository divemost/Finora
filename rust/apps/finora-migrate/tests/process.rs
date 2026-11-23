//! The program as a process: exit codes, and that no secret reaches stdout or stderr.
use kb_crypto::format::FormatIds;
use kb_crypto::slot::{make_slot_with_ids, Argon2Cost, SlotKind};
use kb_crypto::transfer::{encode_transfer_with_ids, AuthMode, TransferInput, TransferKind};
use kb_crypto::vault::Vault;
use std::io::Write;
use std::process::{Command, Output, Stdio};

const IDS: FormatIds = FormatIds {
    magic: b"KASBOEK2",
    file_info: "kasboek:file:v2",
    slot_hkdf: "kasboek:slot",
    slot_password: "kasboek:slot:password",
    slot_recovery: "kasboek:slot:recovery",
    vault: "kasboek:vault",
};

fn run(args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_finora-migrate"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

fn old_file(dir: &std::path::Path) -> String {
    let master = [1u8; 32];
    let cost = Argon2Cost { m: 64, t: 1, p: 1 };
    let vault: Vault = serde_json::from_str(r#"{"dbKey":"aa"}"#).unwrap();
    let bytes = encode_transfer_with_ids(
        &IDS,
        &TransferInput {
            kind: TransferKind::Export,
            created_at: "2026-01-02T03:04:05.678Z".into(),
            app_version: "0.22.2".into(),
            schema_version: 15,
            mode: AuthMode::Password,
            two_factor: false,
            password_slot: Some(make_slot_with_ids(&IDS, &master, "the right one 1", SlotKind::Password, cost).unwrap()),
            recovery_slot: make_slot_with_ids(&IDS, &master, "ABCD", SlotKind::Recovery, cost).unwrap(),
            master: &master,
            vault: &vault,
            db_file: b"x",
        },
    )
    .unwrap();
    let path = dir.join("old.kasboek");
    std::fs::write(&path, bytes).unwrap();
    path.to_str().unwrap().to_owned()
}

#[test]
fn wrong_use_exits_2() {
    for args in [&[][..], &["--nope", "a"], &["a", "b", "c"], &["--stdin"]] {
        assert_eq!(run(args, "").status.code(), Some(2), "{args:?}");
    }
    assert_eq!(run(&["a.kasboek"], "").status.code(), Some(2), "no terminal and no --stdin");
}

#[test]
fn a_refusal_exits_1_and_a_secret_is_never_printed() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(dir.path());
    let secrets = "wrong secret one\nwrong secret two\nwrong secret three\n";
    let out = run(&["--stdin", &old], secrets);
    assert_eq!(out.status.code(), Some(1));
    let shown = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(shown.contains("don't match"), "{shown}");
    assert!(!shown.contains("wrong secret"), "{shown}");
    let missing = run(&["--stdin", dir.path().join("nothing.kasboek").to_str().unwrap()], "");
    assert_eq!(missing.status.code(), Some(1));
    assert!(!dir.path().join("old.finora").exists());
}

#[test]
fn a_right_secret_with_an_unusable_database_is_refused_with_its_own_text() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(dir.path());
    let out = run(&["--stdin", "--check", &old], "the right one 1\n");
    assert_eq!(out.status.code(), Some(1), "the stand-in database is not a database");
    assert!(String::from_utf8_lossy(&out.stderr).contains("database inside is not usable"));
}
