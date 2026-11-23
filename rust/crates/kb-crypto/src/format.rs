//! The names a file format is bound to: the magic of an export and the labels fed into the key derivations and the
//! associated data. Changing any of them changes the derived keys, so a format is always used with one whole set.

/// The magic and the labels of one export format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FormatIds {
    /// The first 8 bytes of an export file.
    pub magic: &'static [u8; 8],
    /// HKDF info of the key that seals the export payload.
    pub file_info: &'static str,
    /// HKDF info of the key derived from the recovery key.
    pub slot_hkdf: &'static str,
    /// Associated data of a password slot.
    pub slot_password: &'static str,
    /// Associated data of a recovery slot.
    pub slot_recovery: &'static str,
    /// Associated data of the sealed vault.
    pub vault: &'static str,
}

/// What this app writes and reads.
pub const FINORA: FormatIds = FormatIds {
    magic: b"KASBOEK2",
    file_info: "kasboek:file:v2",
    slot_hkdf: "kasboek:slot",
    slot_password: "kasboek:slot:password",
    slot_recovery: "kasboek:slot:recovery",
    vault: "kasboek:vault",
};
