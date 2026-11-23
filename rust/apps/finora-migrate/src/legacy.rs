//! What this tool knows about Kasboek's export format. This is the only place in the Rust tree with the old names.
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
