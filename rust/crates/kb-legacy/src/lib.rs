//! Moving from Kasboek: what Finora knows about Kasboek's export format and data folder. Used by `finora-migrate` and by the
//! app's service. The old names live in [`legacy`] only; everything else in the tree refers to them through this crate.
pub mod convert;
pub mod legacy;
#[cfg(test)]
mod tests;

pub use convert::{build, check_database, iso, open, read_header, reseal, round_trip, Converted, DbReport, Refusal, Resealed, Secret};
/// The format of the old app under a name that other crates can spell without naming it.
pub use legacy::KASBOEK as OLD_FORMAT;
pub use legacy::{is_legacy, ACCOUNT_FILE, DATA_FOLDER, EARLY_MAGIC, EXTENSION, KASBOEK, MAX_INPUT, SAFETY_FOLDER};
