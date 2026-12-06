//! The updater without a network or a process (src/core/update.ts and the pure parts of src/main/update.ts): which release
//! file belongs to this computer, whether a release is newer, what a checksum file says, the plan the Windows helper reads,
//! and a download that is written to the updates folder and checked before it counts. The service (`kb-service`, `ops/update.rs`)
//! does the HTTP calls and starts programs; this crate gets bytes through closures and only touches the updates folder.
//!
//! Nothing here runs a downloaded file. Everything that decides whether a file may be installed is here, so it is tested here:
//! the name must be a plain release-file name of the right kind and processor, the file must be a regular file inside the
//! updates folder, and its SHA-256 must be the one the release gave.
mod download;
mod plan;
mod release;
mod signature;
mod state;

pub use download::{
    download, is_update_file, verify_file, write_private, Chunk, Download, DownloadError, VerifyError, MAX_DOWNLOAD_BYTES, MAX_SUMS_BYTES,
};
pub use plan::{build_update_plan, is_per_machine_install, PlanInput, PlanTexts, UpdatePlan};
pub use release::{
    asset_name_matches, checksum_from_sums, install_kind, newer, parse_release, pick_asset, safe_asset_name, sums_asset, Asset, Kind,
    Release,
};
#[cfg(feature = "signing")]
pub use signature::signing;
pub use signature::{
    bind, built_in_keys, parse_key, parse_keys, parse_manifest, verify, verify_signature, Key, Manifest, ManifestFile, SignatureError,
    MANIFEST_ASSET, MAX_MANIFEST_BYTES, MAX_SIGNATURE_BYTES, SIGNATURE_ASSET,
};
pub use state::{
    check_failed, download_failure, failed_update, http_failure, judge_pending, msi_outcome_message, parse_iso_ms, signature_failure,
    update_failure, wait_for_helper_start, FailureKind, HelperProbe, HelperStart, Pending, UpdateFailure, HELPER_START_LIMIT,
    HELPER_START_POLL, PENDING_GRACE_MS, WINDOW_OUTCOMES,
};
