//! Tests of the conversion with invented files. The old files are made with Kasboek's names and a cheap Argon2 cost.
use crate::{is_legacy, iso, reseal, Refusal, KASBOEK, MAX_INPUT};
use kb_crypto::format::FINORA;
use kb_crypto::slot::{make_slot_with_ids, open_slot_with_ids, Argon2Cost, SlotKind};
use kb_crypto::transfer::{open_transfer_with_ids, AuthMode, Credential, TransferContents, TransferError, TransferInput, TransferKind};
use kb_crypto::vault::Vault;

const CHEAP: Argon2Cost = Argon2Cost { m: 64, t: 1, p: 1 };
const OLD_PASSWORD: &str = "old invented pass 1";
const OLD_RECOVERY: &str = "ABCD-EFGH-JKLM-NPQR-STUV-WXYZ-2345-6723";

fn old_contents(two_factor: bool, vault_has_totp: bool) -> TransferContents {
    let totp = if vault_has_totp { r#","totp":{"secret":"GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ","lastStep":41}"# } else { "" };
    let vault: Vault = serde_json::from_str(&format!(r#"{{"dbKey":"07","future":{{"x":1}}{totp}}}"#)).unwrap();
    let master = [0x42; 32];
    let input = TransferInput {
        kind: TransferKind::Export,
        created_at: "2026-01-02T03:04:05.678Z".into(),
        app_version: "0.22.2".into(),
        schema_version: 15,
        mode: AuthMode::Password,
        two_factor,
        password_slot: Some(make_slot_with_ids(&KASBOEK, &master, OLD_PASSWORD, SlotKind::Password, CHEAP).unwrap()),
        recovery_slot: make_slot_with_ids(&KASBOEK, &master, OLD_RECOVERY, SlotKind::Recovery, CHEAP).unwrap(),
        master: &master,
        vault: &vault,
        db_file: b"database bytes",
    };
    let bytes = kb_crypto::transfer::encode_transfer_with_ids(&KASBOEK, &input).unwrap();
    let credential = Credential::RecoveryKey(OLD_RECOVERY);
    open_transfer_with_ids(&KASBOEK, &bytes, &credential, 0.0).unwrap()
}

#[test]
fn iso_matches_to_iso_string() {
    assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
    assert_eq!(iso(1_709_164_800_000 + 3_723_004), "2024-02-29T01:02:03.004Z");
    assert_eq!(iso(1_767_225_599_999), "2025-12-31T23:59:59.999Z");
    assert_eq!(iso(-1), "1969-12-31T23:59:59.999Z");
}

#[test]
fn reseal_makes_a_fresh_master_and_slots_that_open_with_the_finora_names() {
    let old = old_contents(true, true);
    let new = reseal(&old, Some("new invented pass 2"), CHEAP).unwrap();
    assert_ne!(*new.master, *old.master);
    let password = open_slot_with_ids(&FINORA, new.password_slot.as_ref().unwrap(), "new invented pass 2", SlotKind::Password).unwrap();
    assert_eq!(password.as_deref(), Some(&*new.master));
    let recovery = open_slot_with_ids(&FINORA, &new.recovery_slot, &new.recovery_key, SlotKind::Recovery).unwrap();
    assert_eq!(recovery.as_deref(), Some(&*new.master));
    // The vault carries the database key and the unknown fields; the 2FA secret stays and its last step starts again.
    assert_eq!(new.vault.db_key, old.vault.db_key);
    assert_eq!(new.vault.extra, old.vault.extra);
    let totp = new.vault.totp.as_ref().unwrap();
    assert_eq!((totp.secret.as_str(), totp.last_step), (old.vault.totp.as_ref().unwrap().secret.as_str(), -1));
}

#[test]
fn the_kasboek_names_no_longer_open_what_reseal_made() {
    let old = old_contents(false, false);
    let new = reseal(&old, Some("new invented pass 2"), CHEAP).unwrap();
    assert!(open_slot_with_ids(&KASBOEK, new.password_slot.as_ref().unwrap(), "new invented pass 2", SlotKind::Password)
        .unwrap()
        .is_none());
    assert!(open_slot_with_ids(&KASBOEK, &new.recovery_slot, &new.recovery_key, SlotKind::Recovery).unwrap().is_none());
    // And the old secrets do not open the new slots.
    assert!(open_slot_with_ids(&FINORA, &new.recovery_slot, OLD_RECOVERY, SlotKind::Recovery).unwrap().is_none());
}

#[test]
fn reseal_without_a_password_makes_only_the_recovery_slot() {
    let new = reseal(&old_contents(false, false), None, CHEAP).unwrap();
    assert!(new.password_slot.is_none());
}

#[test]
fn a_two_factor_flag_that_does_not_match_the_vault_is_damaged() {
    assert_eq!(reseal(&old_contents(true, false), Some("x"), CHEAP).err(), Some(Refusal::Damaged));
    assert_eq!(reseal(&old_contents(false, true), Some("x"), CHEAP).err(), Some(Refusal::Damaged));
}

#[test]
fn every_refusal_has_a_code() {
    let all = [
        (Refusal::EarlyVersion, "move.early"),
        (Refusal::NotKasboek, "move.not_legacy"),
        (Refusal::Damaged, "move.damaged"),
        (Refusal::NewerFormat, "move.newer"),
        (Refusal::WrongCredentials, "transfer.wrong_credentials"),
        (Refusal::NeedsRecovery, "transfer.needs_recovery"),
        (Refusal::TooCostly, "move.too_costly"),
        (Refusal::Database(String::new()), "move.damaged"),
        (Refusal::RoundTrip(""), "move.damaged"),
    ];
    for (refusal, code) in all {
        assert_eq!(refusal.code(), code, "{refusal}");
    }
    assert_eq!(Refusal::from(TransferError::Tampered).code(), "move.damaged");
}

#[test]
fn the_size_limit_is_the_one_of_the_apps_import() {
    assert_eq!(MAX_INPUT, 1024 * 1024 * 1024);
}

#[test]
fn only_the_current_kasboek_magic_is_legacy() {
    assert!(is_legacy(b"KASBOEK2 and the rest"));
    assert!(!is_legacy(b"KASBOEK1 and the rest"));
    assert!(!is_legacy(b"FINORA02 and the rest"));
}
