//! The core operations of export.csv, batch B3 (docs/rust-port-plan.md section 11): none. `export.csv` opens a save dialog, so it
//! is a service operation (kb-service `ops/export.rs`); the part that needs no desktop is `crate::export`.
use kb_db::Store;

/// The operations of this file, for the test that compares them with the contract.
pub(super) const PORTED: &[&str] = &[];

pub(super) fn handler<S: Store>(_name: &str) -> Option<super::Handler<S>> {
    None
}
