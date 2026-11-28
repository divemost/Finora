//! Tests drive `cli::run` with invented files and secrets on `Lines`. The old files are made with the Kasboek names of
//! `legacy.rs` and a cheap Argon2 cost, so they are real exports of the old format.
use crate::cli::{run, Failure, Options};
use crate::convert::{self, iso, Refusal};
use crate::legacy::KASBOEK;
use crate::output::{self, OutputError};
use crate::prompt::{Lines, Prompter};
use kb_crypto::format::FINORA;
use kb_crypto::recovery::new_recovery_key;
use kb_crypto::slot::{make_slot_with_ids, Argon2Cost, SlotKind};
use kb_crypto::totp::totp_at;
use kb_crypto::transfer::{
    encode_transfer_with_ids, open_transfer_with_ids, read_transfer_header_with_ids, AuthMode, Credential, TransferError, TransferHeader,
    TransferInput, TransferKind,
};
use kb_crypto::vault::Vault;
use kb_db::{DbKey, OpenOptions, SqliteStore, Store};
use std::path::{Path, PathBuf};

const CHEAP: Argon2Cost = Argon2Cost { m: 64, t: 1, p: 1 };
const OLD_PASSWORD: &str = "old invented pass 1";
const NEW_PASSWORD: &str = "violet-Harbor-83-lantern";
const TOTP_SECRET: &str = "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ";
const NOW_MS: i64 = 1_767_225_600_000 + 59_000;

fn database(schema: u32) -> (Vec<u8>, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let key = DbKey::from_bytes(&[7; 32]);
    let store = SqliteStore::open(&path, &key, OpenOptions { migrate: false }).unwrap();
    store.migrate_to(schema).unwrap();
    store.execute_script("INSERT INTO accounts (name) VALUES ('Invented'), ('Other invented')").unwrap();
    drop(store);
    (std::fs::read(&path).unwrap(), "07".repeat(32))
}

struct Old {
    bytes: Vec<u8>,
    recovery_key: String,
    master: [u8; 32],
}

struct Spec {
    schema: u32,
    header_schema: u32,
    two_factor: bool,
    mode: AuthMode,
    kind: TransferKind,
}

impl Default for Spec {
    fn default() -> Self {
        Self { schema: 15, header_schema: 15, two_factor: false, mode: AuthMode::Password, kind: TransferKind::Export }
    }
}

fn old_file(spec: &Spec) -> Old {
    let (db, key_hex) = database(spec.schema);
    let master = [0x42; 32];
    let recovery_key = new_recovery_key();
    let totp = if spec.two_factor { format!(r#","totp":{{"secret":"{TOTP_SECRET}","lastStep":-1}}"#) } else { String::new() };
    let vault: Vault = serde_json::from_str(&format!(r#"{{"dbKey":"{key_hex}"{totp},"future":{{"x":1}}}}"#)).unwrap();
    let input = TransferInput {
        kind: spec.kind,
        created_at: "2026-01-02T03:04:05.678Z".into(),
        app_version: "0.22.2".into(),
        schema_version: spec.header_schema,
        mode: spec.mode,
        two_factor: spec.two_factor,
        password_slot: (spec.mode == AuthMode::Password)
            .then(|| make_slot_with_ids(&KASBOEK, &master, OLD_PASSWORD, SlotKind::Password, CHEAP).unwrap()),
        recovery_slot: make_slot_with_ids(&KASBOEK, &master, &recovery_key, SlotKind::Recovery, CHEAP).unwrap(),
        master: &master,
        vault: &vault,
        db_file: &db,
    };
    Old { bytes: encode_transfer_with_ids(&KASBOEK, &input).unwrap(), recovery_key, master }
}

fn options(dir: &Path, old: &[u8], recovery_key: bool, check_only: bool) -> Options {
    let input = dir.join("old.kasboek");
    std::fs::write(&input, old).unwrap();
    Options { input, output: None, recovery_key, check_only, stdout_is_terminal: true, now_ms: NOW_MS }
}

fn convert_with(options: &Options, lines: &str) -> (Result<(), Failure>, String) {
    let mut out = Vec::new();
    let result = run(options, &mut Lines(lines.as_bytes()), &mut out);
    (result, String::from_utf8(out).unwrap())
}

fn refused(result: Result<(), Failure>) -> String {
    result.expect_err("should have been refused").0
}

fn new_files(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    names.sort();
    names
}

fn new_password_lines() -> String {
    format!("{NEW_PASSWORD}\n{NEW_PASSWORD}\n")
}

#[test]
fn a_password_file_is_converted_and_opens_with_the_new_password_and_the_new_recovery_key() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec::default());
    let options = options(dir.path(), &old.bytes, false, false);
    let (result, out) = convert_with(&options, &format!("{OLD_PASSWORD}\n{}", new_password_lines()));
    result.unwrap();

    let new = std::fs::read(dir.path().join("old.finora")).unwrap();
    assert_eq!(std::fs::read(&options.input).unwrap(), old.bytes, "the old file is never changed");
    assert_eq!(new_files(dir.path()), ["old.finora", "old.kasboek"], "no partial file is left");
    let recovery_key = out.lines().skip_while(|l| !l.contains("shown only this once")).nth(1).unwrap().to_owned();
    assert_ne!(recovery_key, old.recovery_key);
    assert!(!out.contains(OLD_PASSWORD) && !out.contains(NEW_PASSWORD) && !out.contains(&old.recovery_key));

    let header = read_transfer_header_with_ids(&FINORA, &new).unwrap();
    assert_eq!((header.kind, header.mode, header.two_factor, header.schema_version), (TransferKind::Export, AuthMode::Password, false, 15));
    assert_eq!(header.app_version, env!("CARGO_PKG_VERSION"));
    assert_eq!(header.created_at, "2026-01-01T00:00:59.000Z");
    let by_password = open_transfer_with_ids(&FINORA, &new, &Credential::Password { password: NEW_PASSWORD, code: None }, 0.0).unwrap();
    let by_recovery = open_transfer_with_ids(&FINORA, &new, &Credential::RecoveryKey(&recovery_key), 0.0).unwrap();
    let before = open_transfer_with_ids(&KASBOEK, &old.bytes, &Credential::RecoveryKey(&old.recovery_key), 0.0).unwrap();
    assert_eq!(by_password.db_file, before.db_file);
    assert_eq!(by_recovery.vault, before.vault);
    assert_eq!(by_recovery.vault.extra.len(), 1, "unknown vault fields are kept");
    assert_ne!(*by_password.master, old.master, "a new master key");
    assert_ne!(by_password.header.slots.password, before.header.slots.password, "fresh slots");
    assert_ne!(by_password.header.slots.recovery, before.header.slots.recovery);
    assert!(open_transfer_with_ids(&FINORA, &new, &Credential::Password { password: OLD_PASSWORD, code: None }, 0.0).is_err());
    assert!(open_transfer_with_ids(&FINORA, &new, &Credential::RecoveryKey(&old.recovery_key), 0.0).is_err());
}

#[test]
fn a_finora_file_no_longer_opens_with_the_kasboek_ids_and_the_old_file_not_with_the_new_ones() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec::default());
    let options = options(dir.path(), &old.bytes, false, false);
    let (result, out) = convert_with(&options, &format!("{OLD_PASSWORD}\n{}", new_password_lines()));
    result.unwrap();
    let new = std::fs::read(dir.path().join("old.finora")).unwrap();
    let recovery_key = out.lines().skip_while(|l| !l.contains("shown only this once")).nth(1).unwrap().to_owned();
    let password = |p: &'static str| Credential::Password { password: p, code: None };

    // The two formats differ in the magic first: neither is the other's file.
    assert_ne!(KASBOEK.magic, FINORA.magic);
    assert_eq!(read_transfer_header_with_ids(&KASBOEK, &new).err(), Some(TransferError::NotFinora));
    assert_eq!(read_transfer_header_with_ids(&FINORA, &old.bytes).err(), Some(TransferError::NotFinora));
    assert_eq!(open_transfer_with_ids(&KASBOEK, &new, &password(NEW_PASSWORD), 0.0).err(), Some(TransferError::NotFinora));
    assert_eq!(open_transfer_with_ids(&FINORA, &old.bytes, &password(OLD_PASSWORD), 0.0).err(), Some(TransferError::NotFinora));

    // With the magic put right, the labels alone still keep the secrets from opening the slots and the payload.
    let mut as_old = new.clone();
    as_old[..8].copy_from_slice(KASBOEK.magic);
    assert_eq!(open_transfer_with_ids(&KASBOEK, &as_old, &password(NEW_PASSWORD), 0.0).err(), Some(TransferError::WrongCredentials));
    assert!(open_transfer_with_ids(&KASBOEK, &as_old, &Credential::RecoveryKey(&recovery_key), 0.0).is_err());
    let mut as_new = old.bytes.clone();
    as_new[..8].copy_from_slice(FINORA.magic);
    assert_eq!(open_transfer_with_ids(&FINORA, &as_new, &password(OLD_PASSWORD), 0.0).err(), Some(TransferError::WrongCredentials));
    assert!(open_transfer_with_ids(&FINORA, &as_new, &Credential::RecoveryKey(&old.recovery_key), 0.0).is_err());
}

#[test]
fn two_factor_is_carried_over() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec { two_factor: true, ..Spec::default() });
    let options = options(dir.path(), &old.bytes, false, false);
    let code = totp_at(TOTP_SECRET, NOW_MS / 1000, 6).unwrap();
    let (result, out) = convert_with(&options, &format!("{OLD_PASSWORD}\n{code}\n{}", new_password_lines()));
    result.unwrap();
    assert!(out.contains("2FA carried over"));

    let new = std::fs::read(dir.path().join("old.finora")).unwrap();
    let pw = |code| Credential::Password { password: NEW_PASSWORD, code };
    assert!(read_transfer_header_with_ids(&FINORA, &new).unwrap().two_factor);
    assert!(open_transfer_with_ids(&FINORA, &new, &pw(None), 0.0).is_err(), "the new file asks for a code too");
    let opened = open_transfer_with_ids(&FINORA, &new, &pw(Some(&code)), NOW_MS as f64 / 1000.0).unwrap();
    assert_eq!(opened.vault.totp.unwrap().secret.as_str(), TOTP_SECRET);
}

#[test]
fn a_device_file_needs_the_recovery_key_and_a_backup_converts_to_an_export() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec { mode: AuthMode::Device, kind: TransferKind::Backup, ..Spec::default() });
    let by_password = options(dir.path(), &old.bytes, false, false);
    let text = refused(convert_with(&by_password, &format!("{OLD_PASSWORD}\n")).0);
    assert!(text.contains("recovery key"), "{text}");
    let by_key = Options { recovery_key: true, ..by_password };
    let (result, _) = convert_with(&by_key, &format!("{}\n{}", old.recovery_key.to_lowercase(), new_password_lines()));
    result.unwrap();
    let new = std::fs::read(dir.path().join("old.finora")).unwrap();
    let header = read_transfer_header_with_ids(&FINORA, &new).unwrap();
    assert_eq!((header.kind, header.mode), (TransferKind::Export, AuthMode::Password));
}

#[test]
fn the_oldest_schema_is_read_as_it_is_and_not_migrated() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec { schema: 1, header_schema: 1, ..Spec::default() });
    let options = options(dir.path(), &old.bytes, false, false);
    let (result, out) = convert_with(&options, &format!("{OLD_PASSWORD}\n{}", new_password_lines()));
    result.unwrap();
    assert!(out.contains("schema 1,"), "{out}");
    let new = std::fs::read(dir.path().join("old.finora")).unwrap();
    let opened = open_transfer_with_ids(&FINORA, &new, &Credential::Password { password: NEW_PASSWORD, code: None }, 0.0).unwrap();
    assert_eq!(opened.header.schema_version, 1);
}

#[test]
fn check_only_writes_nothing_and_asks_for_no_new_password() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec::default());
    let options = options(dir.path(), &old.bytes, false, true);
    let (result, out) = convert_with(&options, &format!("{OLD_PASSWORD}\n"));
    result.unwrap();
    assert!(out.contains("Check only"));
    assert_eq!(new_files(dir.path()), ["old.kasboek"]);
}

#[test]
fn a_wrong_password_gets_three_tries_and_leaves_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec::default());
    let options = options(dir.path(), &old.bytes, false, false);
    let text = refused(convert_with(&options, "no 1\nno 2\nno 3\n").0);
    assert_eq!(text, Refusal::WrongCredentials.to_string());
    assert_eq!(new_files(dir.path()), ["old.kasboek"]);
    // The third try may still be right.
    let (result, _) = convert_with(&options, &format!("no 1\nno 2\n{OLD_PASSWORD}\n{}", new_password_lines()));
    result.unwrap();
}

#[test]
fn a_weak_or_mistyped_new_password_is_refused_after_three_tries() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec::default());
    let options = options(dir.path(), &old.bytes, false, false);
    let weak = refused(convert_with(&options, &format!("{OLD_PASSWORD}\nshort\nshort\npassword1234\n")).0);
    assert!(weak.contains("new password"), "{weak}");
    let mismatch = format!("{NEW_PASSWORD}\nsomething else entirely 1\n");
    refused(convert_with(&options, &format!("{OLD_PASSWORD}\n{mismatch}{mismatch}{mismatch}")).0);
    assert_eq!(new_files(dir.path()), ["old.kasboek"]);
}

#[test]
fn what_is_not_a_kasboek_export_is_refused_with_its_own_text() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec::default());
    let try_bytes = |bytes: &[u8]| refused(convert_with(&options(dir.path(), bytes, false, true), &format!("{OLD_PASSWORD}\n")).0);

    let mut early = b"KASBOEK1".to_vec();
    early.extend_from_slice(&[0; 40]);
    assert_eq!(try_bytes(&early), Refusal::EarlyVersion.to_string());
    assert_eq!(try_bytes(b"hello world, this is not an export"), Refusal::NotKasboek.to_string());
    assert_eq!(try_bytes(b""), Refusal::NotKasboek.to_string());
    assert_eq!(try_bytes(&old.bytes[..old.bytes.len() / 2]), Refusal::Damaged.to_string());
    assert_eq!(try_bytes(&old.bytes[..20]), Refusal::Damaged.to_string());

    let mut huge_header = b"KASBOEK2".to_vec();
    huge_header.extend_from_slice(&(64u32 * 1024 + 1).to_be_bytes());
    huge_header.extend(std::iter::repeat_n(b' ', 64 * 1024 + 1 + 16));
    assert_eq!(try_bytes(&huge_header), Refusal::Damaged.to_string());

    let mut tampered = old.bytes.clone();
    let last = tampered.len() - 1;
    tampered[last] ^= 1;
    assert_eq!(try_bytes(&tampered), Refusal::Damaged.to_string());
    let mut newer = b"KASBOEK2".to_vec();
    let json = br#"{"format":3}"#;
    newer.extend_from_slice(&(json.len() as u32).to_be_bytes());
    newer.extend_from_slice(json);
    newer.extend_from_slice(&[0; 16]);
    assert_eq!(try_bytes(&newer), Refusal::NewerFormat.to_string());
    assert!(!dir.path().join("old.finora").exists());
}

#[test]
fn a_schema_newer_than_this_tool_knows_or_not_matching_the_header_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let newer = old_file(&Spec { header_schema: 16, ..Spec::default() });
    let text = refused(convert_with(&options(dir.path(), &newer.bytes, false, false), &format!("{OLD_PASSWORD}\n")).0);
    assert_eq!(text, Refusal::NewerFormat.to_string());
    let mismatch = old_file(&Spec { schema: 14, header_schema: 15, ..Spec::default() });
    let text = refused(convert_with(&options(dir.path(), &mismatch.bytes, false, false), &format!("{OLD_PASSWORD}\n")).0);
    assert!(text.contains("schema version differs"), "{text}");
    let zero = old_file(&Spec { header_schema: 0, ..Spec::default() });
    refused(convert_with(&options(dir.path(), &zero.bytes, false, false), &format!("{OLD_PASSWORD}\n")).0);
    assert_eq!(new_files(dir.path()), ["old.kasboek"]);
}

#[test]
fn a_database_that_the_key_does_not_open_is_refused() {
    let (db, _) = database(15);
    let vault: Vault = serde_json::from_str(&format!(r#"{{"dbKey":"{}"}}"#, "09".repeat(32))).unwrap();
    assert!(matches!(convert::check_database(&db, &vault, 15), Err(Refusal::Database(_))));
    let vault: Vault = serde_json::from_str(r#"{"dbKey":"nothex"}"#).unwrap();
    assert!(matches!(convert::check_database(&db, &vault, 15), Err(Refusal::Database(_))));
    let vault: Vault = serde_json::from_str(&format!(r#"{{"dbKey":"{}"}}"#, "07".repeat(32))).unwrap();
    assert!(matches!(convert::check_database(b"not a database at all, just text", &vault, 15), Err(Refusal::Database(_))));
}

#[test]
fn an_existing_output_the_input_itself_and_other_extensions_are_refused_before_anything_is_asked() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec::default());
    let base = options(dir.path(), &old.bytes, false, false);
    let existing = dir.path().join("old.finora");
    std::fs::write(&existing, b"precious").unwrap();
    assert_eq!(refused(convert_with(&base, "").0), OutputError::Exists.to_string());
    assert_eq!(std::fs::read(&existing).unwrap(), b"precious");
    let same = Options { output: Some(base.input.clone()), input: base.input.clone(), ..base };
    assert_eq!(refused(convert_with(&same, "").0), OutputError::Extension.to_string());
    assert_eq!(
        output::check_paths(Path::new("/x/a.finora"), Path::new("/x/a.finora")).unwrap_err().to_string(),
        OutputError::SameAsInput.to_string()
    );
    let other = Options { output: Some(dir.path().join("new.txt")), ..same };
    assert_eq!(refused(convert_with(&other, "").0), OutputError::Extension.to_string());
    assert_eq!(std::fs::read(dir.path().join("old.kasboek")).unwrap(), old.bytes);
}

#[test]
fn the_same_file_under_another_name_is_the_input() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("a.finora");
    std::fs::write(&input, b"x").unwrap();
    let link = dir.path().join("b.finora");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&input, &link).unwrap();
        assert!(matches!(output::check_paths(&input, &link), Err(OutputError::SameAsInput)));
    }
    #[cfg(not(unix))]
    let _ = link;
}

#[test]
fn writing_never_replaces_a_file_and_leaves_no_partial_file() {
    let dir = tempfile::tempdir().unwrap();
    let target: PathBuf = dir.path().join("x.finora");
    output::write_noclobber(&target, b"first").unwrap();
    assert!(matches!(output::write_noclobber(&target, b"second"), Err(OutputError::Exists)));
    assert_eq!(std::fs::read(&target).unwrap(), b"first");
    assert_eq!(new_files(dir.path()), ["x.finora"]);
    assert!(matches!(output::write_noclobber(&dir.path().join("missing/x.finora"), b"a"), Err(OutputError::Io(_))));
}

#[test]
fn the_default_name_is_the_old_name_with_the_new_extension() {
    assert_eq!(output::default_output(Path::new("/a/b/Mijn kas.kasboek")), PathBuf::from("/a/b/Mijn kas.finora"));
    assert_eq!(output::default_output(Path::new("backup")), PathBuf::from("backup.finora"));
}

#[test]
fn iso_matches_to_iso_string() {
    assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso(1_709_164_800_000 + 3_723_004), "2024-02-29T01:02:03.004Z");
    assert_eq!(iso(1_767_225_599_999), "2025-12-31T23:59:59.999Z");
    assert_eq!(iso(-1), "1969-12-31T23:59:59.999Z");
}

#[test]
fn text_from_an_authenticated_header_is_shown_without_control_characters() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec::default());
    let (result, out) = convert_with(&options(dir.path(), &old.bytes, false, true), &format!("{OLD_PASSWORD}\n"));
    result.unwrap();
    assert!(out.contains("from 2026-01-02T03:04:05.678Z, made by version 0.22.2"), "{out}");

    let hostile = TransferHeader {
        created_at: "2026\x1b[2J-01\r\u{7}".into(),
        app_version: "0.\u{85}1\n".into(),
        ..convert::read_header(&old.bytes).unwrap()
    };
    assert!(crate::cli::describe(&hostile).chars().all(|c| c.is_ascii_graphic() || c == ' '));
    assert!(crate::cli::describe(&hostile).contains("from 2026[2J-01, made by version 0.1,"));
}

#[test]
fn nothing_from_the_header_is_shown_when_the_file_does_not_open() {
    let dir = tempfile::tempdir().unwrap();
    let old = old_file(&Spec::default());
    let (result, out) = convert_with(&options(dir.path(), &old.bytes, false, true), "wrong 1\nwrong 2\nwrong 3\n");
    assert_eq!(refused(result), Refusal::WrongCredentials.to_string());
    assert!(out.is_empty(), "{out}");
}

#[test]
fn a_slot_that_asks_for_too_much_work_is_refused_before_anything_is_asked() {
    let dir = tempfile::tempdir().unwrap();
    for password in [Argon2Cost { m: 512 * 1024, t: 3, p: 4 }, Argon2Cost { m: 64, t: 5, p: 1 }] {
        let master = [0x42; 32];
        let (db, key_hex) = database(15);
        let vault: Vault = serde_json::from_str(&format!(r#"{{"dbKey":"{key_hex}"}}"#)).unwrap();
        let input = TransferInput {
            kind: TransferKind::Export,
            created_at: "2026-01-02T03:04:05.678Z".into(),
            app_version: "0.22.2".into(),
            schema_version: 15,
            mode: AuthMode::Password,
            two_factor: false,
            password_slot: Some(make_slot_with_ids(&KASBOEK, &master, OLD_PASSWORD, SlotKind::Password, password).unwrap()),
            recovery_slot: make_slot_with_ids(&KASBOEK, &master, "invented recovery", SlotKind::Recovery, CHEAP).unwrap(),
            master: &master,
            vault: &vault,
            db_file: &db,
        };
        let bytes = encode_transfer_with_ids(&KASBOEK, &input).unwrap();
        let (result, out) = convert_with(&options(dir.path(), &bytes, false, false), "");
        assert_eq!(refused(result), Refusal::TooCostly.to_string());
        assert!(out.is_empty());
    }
    assert_eq!(new_files(dir.path()), ["old.kasboek"]);
}

#[test]
fn secrets_are_read_a_byte_at_a_time_so_nothing_after_the_line_is_consumed() {
    let mut input: &[u8] = b"first\r\nsecond\n\nlast\n";
    let mut lines = Lines(&mut input);
    assert_eq!(lines.secret("").unwrap().unwrap().as_str(), "first");
    assert_eq!(lines.secret("").unwrap().unwrap().as_str(), "second");
    assert_eq!(lines.secret("").unwrap().unwrap().as_str(), "");
    assert_eq!(lines.secret("").unwrap().unwrap().as_str(), "last");
    assert!(lines.secret("").unwrap().is_none());
    assert!(Lines(&b"\xff\n"[..]).secret("").is_err());
    assert!(Lines(&b"no line end"[..]).secret("").is_err(), "end of input in the middle of a line");
    let mut long = vec![b'a'; 1025];
    long.push(b'\n');
    assert!(Lines(&long[..]).secret("").is_err(), "a line over the limit");
    let mut longest = vec![b'a'; 1024];
    longest.push(b'\n');
    assert_eq!(Lines(&longest[..]).secret("").unwrap().unwrap().len(), 1024);
}

#[cfg(unix)]
#[test]
fn the_new_file_is_private_to_its_owner() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("x.finora");
    output::write_noclobber(&target, b"data").unwrap();
    assert_eq!(std::fs::metadata(&target).unwrap().permissions().mode() & 0o077, 0);
}
