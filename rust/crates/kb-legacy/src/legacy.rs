//! What Finora knows about Kasboek's export format and data folder. This is the only place in the Rust tree with the old names.
use kb_crypto::format::FormatIds;

/// The magic and the labels of a Kasboek export (format 2), as the Electron app writes them.
pub const KASBOEK: FormatIds = FormatIds {
    magic: b"KASBOEK2",
    file_info: "kasboek:file:v2",
    slot_hkdf: "kasboek:slot",
    slot_password: "kasboek:slot:password",
    slot_recovery: "kasboek:slot:recovery",
    vault: "kasboek:vault",
};

/// The magic of the early test versions, which this tool refuses with a clear message.
pub const EARLY_MAGIC: &[u8] = b"KASBOEK1";
/// Nothing bigger than this is read (the import of the app has the same limit).
pub const MAX_INPUT: u64 = 1024 * 1024 * 1024;
/// The extension of a Kasboek export or backup.
pub const EXTENSION: &str = "kasboek";
/// The folder of Kasboek's data in the application-data folder of the system (Electron's `userData`).
pub const DATA_FOLDER: &str = "Kasboek";
/// The account file in that folder; its presence is how an installed Kasboek is recognised.
pub const ACCOUNT_FILE: &str = "account.json";
/// The folder of Kasboek's own before-restore copies, inside its data folder.
pub const SAFETY_FOLDER: &str = "safety-backups";

/// Whether the file starts with Kasboek's current magic (the header is not checked).
pub fn is_legacy(file: &[u8]) -> bool {
    file.starts_with(KASBOEK.magic)
}
