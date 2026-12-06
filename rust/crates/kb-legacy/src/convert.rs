//! The conversion: open a Kasboek export, check the database inside, seal everything again under fresh keys.
//! No prompts and no files here except the private temporary folder of the database check, so tests can drive it.
use crate::legacy::{EARLY_MAGIC, KASBOEK};
use kb_crypto::recovery::{new_recovery_key, normalize_recovery_key};
use kb_crypto::slot::{exceeds_import_cost, make_slot_with_ids, open_slot_with_ids, Argon2Cost, Slot, SlotKind, PASSWORD_KDF};
use kb_crypto::totp::totp_at;
use kb_crypto::transfer::{
    encode_transfer_with_ids, open_transfer_with_ids, read_transfer_header_with_ids, AuthMode, Credential, TransferContents, TransferError,
    TransferHeader, TransferInput, TransferKind,
};
use kb_crypto::vault::Vault;
use kb_crypto::{format::FINORA, random_bytes, Master};
use kb_db::{DbError, DbKey, OpenOptions, SqliteStore, Store, SCHEMA_VERSION};
use sha2::{Digest, Sha256};
use thiserror::Error;
use zeroize::Zeroizing;

/// Why a file is not converted. The texts are for the person at the keyboard and never hold a secret.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum Refusal {
    #[error("This file was made by an early test version of Kasboek and can't be converted.")]
    EarlyVersion,
    #[error("This file is not a Kasboek export.")]
    NotKasboek,
    #[error("This file is damaged or has been changed.")]
    Damaged,
    #[error("This file was made by a newer version of Kasboek. Update Kasboek, make a new export and convert that.")]
    NewerFormat,
    #[error("The login details don't match this file.")]
    WrongCredentials,
    #[error("This file comes from a passwordless account. Use the recovery key (--recovery-key).")]
    NeedsRecovery,
    #[error("This file asks for more memory or time to open than this tool allows, and is refused.")]
    TooCostly,
    #[error("The database inside is not usable: {0}")]
    Database(String),
    #[error("The new file did not pass the check: {0}")]
    RoundTrip(&'static str),
}

impl Refusal {
    /// The stable name of the refusal, for the error codes of the app (`move.*`) and the codes that already exist.
    pub fn code(&self) -> &'static str {
        match self {
            Self::EarlyVersion => "move.early",
            Self::NotKasboek => "move.not_legacy",
            Self::Damaged | Self::Database(_) | Self::RoundTrip(_) => "move.damaged",
            Self::NewerFormat => "move.newer",
            Self::WrongCredentials => "transfer.wrong_credentials",
            Self::NeedsRecovery => "transfer.needs_recovery",
            Self::TooCostly => "move.too_costly",
        }
    }
}

impl From<TransferError> for Refusal {
    fn from(e: TransferError) -> Self {
        match e {
            TransferError::NotFinora => Self::NotKasboek,
            TransferError::Unsupported => Self::NewerFormat,
            TransferError::WrongCredentials => Self::WrongCredentials,
            TransferError::NeedsRecovery => Self::NeedsRecovery,
            TransferError::Corrupt | TransferError::Tampered | TransferError::Crypto(_) => Self::Damaged,
        }
    }
}

/// What the person types to open the old file.
pub enum Secret<'a> {
    Password { password: &'a str, code: Option<&'a str> },
    RecoveryKey(&'a str),
}

impl Secret<'_> {
    fn credential(&self) -> Credential<'_> {
        match self {
            Self::Password { password, code } => Credential::Password { password, code: *code },
            Self::RecoveryKey(key) => Credential::RecoveryKey(key),
        }
    }
}

/// The header of a Kasboek export, readable without any secret. Only trusted after [`open`] succeeded.
pub fn read_header(file: &[u8]) -> Result<TransferHeader, Refusal> {
    // The early test format is refused here rather than in kb-crypto: only this tool knows the old names.
    if file.starts_with(EARLY_MAGIC) {
        return Err(Refusal::EarlyVersion);
    }
    let header = read_transfer_header_with_ids(&KASBOEK, file)?;
    // A file from elsewhere does not get to choose how much work this computer does for its secrets (as in the app's import).
    let mut slots = header.slots.password.iter().chain(std::iter::once(&header.slots.recovery));
    if slots.any(|slot| exceeds_import_cost(&slot.kdf)) {
        return Err(Refusal::TooCostly);
    }
    Ok(header)
}

/// Opens the old file with the password (and 2FA code) or the recovery key. `now` is unix seconds, for the 2FA check.
pub fn open(file: &[u8], secret: &Secret<'_>, now: f64) -> Result<TransferContents, Refusal> {
    Ok(open_transfer_with_ids(&KASBOEK, file, &secret.credential(), now)?)
}

/// What the database check found.
#[derive(Debug, PartialEq, Eq)]
pub struct DbReport {
    pub schema: u32,
    /// Row count per table, ordered by name.
    pub counts: Vec<(String, i64)>,
}

/// Opens the still-encrypted database in a private temporary folder, without migrating it, and checks it: the key from
/// the vault opens it, `user_version` is what the header says and one this tool knows, and `integrity_check` says ok.
pub fn check_database(db_file: &[u8], vault: &Vault, header_schema: u32) -> Result<DbReport, Refusal> {
    let bad = |what: &str| Refusal::Database(what.to_owned());
    if header_schema == 0 || header_schema > SCHEMA_VERSION {
        return Err(if header_schema > SCHEMA_VERSION { Refusal::NewerFormat } else { bad("the schema version is 0") });
    }
    let dir = tempfile::tempdir().map_err(|_| bad("no temporary folder to check it in"))?;
    let path = dir.path().join("check.db");
    std::fs::write(&path, db_file).map_err(|_| bad("the temporary copy could not be written"))?;
    let key = DbKey::from_hex(&vault.db_key).map_err(|_| bad("the key in the file is malformed"))?;
    let store = SqliteStore::open(&path, &key, OpenOptions { migrate: false }).map_err(|e| match e {
        DbError::Locked => bad("the key in the file does not open it"),
        _ => bad("it could not be opened"),
    })?;
    let schema = store.schema_version().map_err(|_| bad("the schema version is unreadable"))?;
    if schema != header_schema {
        return Err(bad("its schema version differs from the file header"));
    }
    let first: String =
        store.connection().query_row("PRAGMA integrity_check", [], |r| r.get(0)).map_err(|_| bad("the integrity check could not run"))?;
    if first != "ok" {
        return Err(bad("the integrity check found damage"));
    }
    let counts = store.table_counts().map_err(|_| bad("the rows could not be counted"))?;
    Ok(DbReport { schema, counts })
}

/// The new file and the key to keep.
pub struct Converted {
    pub bytes: Vec<u8>,
    pub recovery_key: Zeroizing<String>,
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for a unix time in milliseconds (the form `Date.prototype.toISOString` gives).
pub fn iso(ms: i64) -> String {
    let (days, rest) = (ms.div_euclid(86_400_000), ms.rem_euclid(86_400_000));
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    let (h, m, s, milli) = (rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000);
    format!("{year:04}-{month:02}-{day:02}T{h:02}:{m:02}:{s:02}.{milli:03}Z")
}

/// The keys of a file sealed again: a fresh master key, new slots in the format of Finora, the vault of the old file.
pub struct Resealed {
    pub master: Master,
    pub vault: Vault,
    pub password_slot: Option<Slot>,
    pub recovery_slot: Slot,
    pub recovery_key: Zeroizing<String>,
}

/// Fresh keys for what the old file held: a new master key, a recovery slot with a new recovery key and, when `password`
/// is given, a password slot. Both slots are opened again before they are returned. The database key and the vault's
/// other fields are carried over; the 2FA secret too, with its "last used step" cleared because it belonged to the old file.
/// A header whose 2FA flag does not match the vault is refused as damaged.
pub fn reseal(old: &TransferContents, password: Option<&str>, cost: Argon2Cost) -> Result<Resealed, Refusal> {
    if old.header.two_factor != old.vault.totp.is_some() {
        return Err(Refusal::Damaged);
    }
    let mut vault = old.vault.clone();
    if let Some(totp) = vault.totp.as_mut() {
        totp.last_step = -1;
    }
    let master: Master = Zeroizing::new(random_bytes::<32>());
    let recovery_key = Zeroizing::new(new_recovery_key());
    let normalized = Zeroizing::new(normalize_recovery_key(&recovery_key));
    let slot = |secret: &str, kind| make_slot_with_ids(&FINORA, &master, secret, kind, cost).map_err(|_| Refusal::Damaged);
    let recovery_slot = slot(&normalized, SlotKind::Recovery)?;
    let password_slot = password.map(|p| slot(p, SlotKind::Password)).transpose()?;
    let opens = |slot: &Slot, secret: &str, kind| {
        open_slot_with_ids(&FINORA, slot, secret, kind).ok().flatten().is_some_and(|opened| *opened == *master)
    };
    let sound = opens(&recovery_slot, &normalized, SlotKind::Recovery)
        && password.zip(password_slot.as_ref()).is_none_or(|(p, s)| opens(s, p, SlotKind::Password));
    if !sound {
        return Err(Refusal::Damaged);
    }
    Ok(Resealed { master, vault, password_slot, recovery_slot, recovery_key })
}

/// Seals what the old file held under a new master key, a new password slot and a new recovery slot, with the names of
/// Finora (see [`reseal`]), written as made by `app_version`. The database bytes are carried over as they are.
pub fn build(old: &TransferContents, new_password: &str, now_ms: i64, app_version: &str) -> Result<Converted, Refusal> {
    let sealed = reseal(old, Some(new_password), PASSWORD_KDF)?;
    let input = TransferInput {
        kind: TransferKind::Export,
        created_at: iso(now_ms),
        app_version: app_version.to_owned(),
        schema_version: old.header.schema_version,
        mode: AuthMode::Password,
        two_factor: old.header.two_factor,
        password_slot: sealed.password_slot,
        recovery_slot: sealed.recovery_slot,
        master: &sealed.master,
        vault: &sealed.vault,
        db_file: &old.db_file,
    };
    Ok(Converted { bytes: encode_transfer_with_ids(&FINORA, &input).map_err(|_| Refusal::Damaged)?, recovery_key: sealed.recovery_key })
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Opens the new bytes again, in memory, with the new password and with the new recovery key, and compares what comes
/// out with what went in: the database bytes (SHA-256), the vault, and the row counts of the database.
pub fn round_trip(new_file: &[u8], old: &TransferContents, new_password: &str, recovery_key: &str, now_ms: i64) -> Result<(), Refusal> {
    let fail = Refusal::RoundTrip;
    let now = now_ms as f64 / 1000.0;
    let code = match &old.vault.totp {
        Some(totp) => Some(totp_at(&totp.secret, now_ms.div_euclid(1000), 6).map_err(|_| fail("the 2FA secret"))?),
        None => None,
    };
    let same_as_old = |opened: &TransferContents| {
        if digest(&opened.db_file) != digest(&old.db_file) {
            return Err(fail("the database bytes differ"));
        }
        let same_vault = opened.vault.db_key == old.vault.db_key
            && opened.vault.extra == old.vault.extra
            && opened.vault.totp.as_ref().map(|t| &t.secret) == old.vault.totp.as_ref().map(|t| &t.secret);
        if !same_vault {
            return Err(fail("the vault differs"));
        }
        check_database(&opened.db_file, &opened.vault, opened.header.schema_version)
    };
    let before = check_database(&old.db_file, &old.vault, old.header.schema_version)?;
    // One opened copy at a time: each holds the whole database in memory.
    let (master, after_password) = {
        let opened =
            open_transfer_with_ids(&FINORA, new_file, &Credential::Password { password: new_password, code: code.as_deref() }, now)
                .map_err(|_| fail("it does not open with the new password"))?;
        (Zeroizing::new(*opened.master), same_as_old(&opened)?)
    };
    let opened = open_transfer_with_ids(&FINORA, new_file, &Credential::RecoveryKey(recovery_key), now)
        .map_err(|_| fail("it does not open with the new recovery key"))?;
    let after_recovery = same_as_old(&opened)?;
    if *master != *opened.master || *master == *old.master {
        return Err(fail("the keys are not fresh"));
    }
    if before != after_password || before != after_recovery {
        return Err(fail("the rows differ"));
    }
    Ok(())
}
