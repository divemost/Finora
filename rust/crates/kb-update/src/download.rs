//! Getting a release file into the updates folder and keeping it trustworthy: written as `<name>.partial` (owner-only on
//! Unix), hashed while it is written, checked against the release's SHA-256, and only then renamed to its name. A file that
//! does not match is deleted. Before anything is installed, [`is_update_file`] and [`verify_file`] check the file again.
use crate::release::{asset_name_matches, safe_asset_name, Kind};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The most a release file may be. The installers are about a tenth of this.
pub const MAX_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
/// The most a SHA256SUMS file may be.
pub const MAX_SUMS_BYTES: usize = 1024 * 1024;

/// A piece of the file as the source got it.
pub struct Chunk {
    pub bytes: Vec<u8>,
    /// The whole file's length, when the answer says it.
    pub total: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadError {
    /// The server answered with this status instead of the file.
    Status(u16),
    /// The connection failed, or the file ended early.
    Network,
    Cancelled,
    /// More bytes than the release said (or [`MAX_DOWNLOAD_BYTES`]).
    TooLarge,
    /// The file is not the one the release gave a checksum for; it was deleted.
    Checksum,
    /// The updates folder could not be written, or the name is not a plain release-file name.
    Io,
}

pub struct Download<'a> {
    pub dir: &'a Path,
    pub name: &'a str,
    /// The SHA-256 the release gave, 64 hex digits.
    pub sha256: &'a str,
    /// The size the release gave; the file may not be longer.
    pub size: Option<u64>,
}

/// Opens a new file for writing, readable by its owner only on Unix. An old file of that name is removed first, so nothing
/// that was left there (a link included) is written through.
fn create_private(path: &Path) -> std::io::Result<fs::File> {
    let _ = fs::remove_file(path);
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Writes `bytes` to `path` (replacing it), readable by its owner only on Unix.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut file = create_private(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn hex(digest: &[u8]) -> String {
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Downloads into `dir/<name>`: `source(offset)` gives the next piece from `offset` (an empty piece, or the known total
/// reached, ends it), `progress(done, total)` is told after each piece, and `cancelled` is looked at before each. Returns the
/// path of the finished file. The partial file never outlives a failure.
pub fn download(
    job: &Download<'_>,
    source: &mut dyn FnMut(u64) -> Result<Chunk, DownloadError>,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<PathBuf, DownloadError> {
    if !safe_asset_name(job.name) {
        return Err(DownloadError::Io);
    }
    let dest = job.dir.join(job.name);
    let partial = job.dir.join(format!("{}.partial", job.name));
    let result =
        fetch(job, &partial, source, progress, cancelled).and_then(|()| fs::rename(&partial, &dest).map_err(|_| DownloadError::Io));
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result.map(|()| dest)
}

fn fetch(
    job: &Download<'_>,
    partial: &Path,
    source: &mut dyn FnMut(u64) -> Result<Chunk, DownloadError>,
    progress: &mut dyn FnMut(u64, Option<u64>),
    cancelled: &dyn Fn() -> bool,
) -> Result<(), DownloadError> {
    let limit = job.size.unwrap_or(MAX_DOWNLOAD_BYTES).min(MAX_DOWNLOAD_BYTES);
    let mut file = create_private(partial).map_err(|_| DownloadError::Io)?;
    let mut hash = Sha256::new();
    let (mut offset, mut total) = (0u64, job.size);
    loop {
        if cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let chunk = source(offset)?;
        if let Some(t) = chunk.total {
            if t > limit {
                return Err(DownloadError::TooLarge);
            }
            total = Some(t);
        }
        if chunk.bytes.is_empty() {
            break;
        }
        offset += chunk.bytes.len() as u64;
        if offset > limit {
            return Err(DownloadError::TooLarge);
        }
        hash.update(&chunk.bytes);
        file.write_all(&chunk.bytes).map_err(|_| DownloadError::Io)?;
        progress(offset, total);
        if total.is_some_and(|t| offset >= t) {
            break;
        }
    }
    if total.is_some_and(|t| offset != t) {
        return Err(DownloadError::Network);
    }
    file.sync_all().map_err(|_| DownloadError::Io)?;
    drop(file);
    if hex(&hash.finalize()) != job.sha256.to_ascii_lowercase() {
        return Err(DownloadError::Checksum);
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyError {
    /// Missing, not a regular file (a link, a folder) or longer than [`MAX_DOWNLOAD_BYTES`].
    NotAFile,
    Mismatch,
    Io,
}

/// The SHA-256 of the file at `path` must be `sha256`. Reads the file once, from the start; a link is not followed.
pub fn verify_file(path: &Path, sha256: &str) -> Result<(), VerifyError> {
    let meta = fs::symlink_metadata(path).map_err(|_| VerifyError::NotAFile)?;
    if !meta.is_file() || meta.len() > MAX_DOWNLOAD_BYTES {
        return Err(VerifyError::NotAFile);
    }
    let mut file = fs::File::open(path).map_err(|_| VerifyError::Io)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buffer).map_err(|_| VerifyError::Io)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    if hex(&hash.finalize()) == sha256.to_ascii_lowercase() {
        Ok(())
    } else {
        Err(VerifyError::Mismatch)
    }
}

/// Whether `file` is where an update file may be: directly inside `dir`, with a plain release-file name of `kind` for this
/// processor, and not a link or anything but a regular file. Nothing else is ever installed.
pub fn is_update_file(dir: &Path, file: &Path, kind: Kind, arch: &str) -> bool {
    let Some(name) = file.file_name().and_then(|n| n.to_str()) else { return false };
    file.parent() == Some(dir)
        && safe_asset_name(name)
        && asset_name_matches(name, kind, arch)
        && fs::symlink_metadata(file).is_ok_and(|m| m.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    /// A source that hands out `data` in pieces of `step` bytes, like ranged requests do.
    fn pieces(data: &[u8], step: usize, with_total: bool) -> impl FnMut(u64) -> Result<Chunk, DownloadError> + '_ {
        move |offset| {
            let from = (offset as usize).min(data.len());
            let to = (from + step).min(data.len());
            Ok(Chunk { bytes: data[from..to].to_vec(), total: with_total.then_some(data.len() as u64) })
        }
    }

    fn job<'a>(dir: &'a Path, sha256: &'a str, size: Option<u64>) -> Download<'a> {
        Download { dir, name: "Kasboek-1.0.0-win-x64.msi", sha256, size }
    }

    fn files(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    #[test]
    fn a_matching_download_is_renamed_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![7u8; 10_000];
        let seen = Cell::new((0, None));
        let path = download(
            &job(dir.path(), &sha(&data).to_uppercase(), Some(10_000)),
            &mut pieces(&data, 4096, true),
            &mut |done, total| seen.set((done, total)),
            &|| false,
        )
        .unwrap();
        assert_eq!(path, dir.path().join("Kasboek-1.0.0-win-x64.msi"));
        assert_eq!(fs::read(&path).unwrap(), data);
        assert_eq!(seen.get(), (10_000, Some(10_000)));
        assert_eq!(files(dir.path()), ["Kasboek-1.0.0-win-x64.msi"]);
        #[cfg(unix)]
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
        assert_eq!(verify_file(&path, &sha(&data)), Ok(()));
    }

    #[test]
    fn a_source_without_a_total_ends_with_an_empty_piece() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"hello update".to_vec();
        assert!(download(&job(dir.path(), &sha(&data), None), &mut pieces(&data, 5, false), &mut |_, _| {}, &|| false).is_ok());
    }

    #[test]
    fn a_wrong_checksum_deletes_the_file_and_the_old_one_stays() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("Kasboek-1.0.0-win-x64.msi"), b"old").unwrap();
        let data = b"tampered".to_vec();
        let r = download(&job(dir.path(), &sha(b"genuine"), None), &mut pieces(&data, 100, true), &mut |_, _| {}, &|| false);
        assert_eq!(r, Err(DownloadError::Checksum));
        assert_eq!(files(dir.path()), ["Kasboek-1.0.0-win-x64.msi"]);
        assert_eq!(fs::read(dir.path().join("Kasboek-1.0.0-win-x64.msi")).unwrap(), b"old");
    }

    #[test]
    fn more_than_the_release_said_is_refused_and_a_short_file_too() {
        let dir = tempfile::tempdir().unwrap();
        let data = vec![1u8; 100];
        let hash = sha(&data);
        let long = download(&job(dir.path(), &hash, Some(50)), &mut pieces(&data, 40, false), &mut |_, _| {}, &|| false);
        assert_eq!(long, Err(DownloadError::TooLarge));
        let lying = download(&job(dir.path(), &hash, None), &mut pieces(&data, 40, true), &mut |_, _| {}, &|| false);
        assert!(lying.is_ok());
        let huge = |_: u64| Ok(Chunk { bytes: vec![0], total: Some(MAX_DOWNLOAD_BYTES + 1) });
        assert_eq!(download(&job(dir.path(), &hash, None), &mut { huge }, &mut |_, _| {}, &|| false), Err(DownloadError::TooLarge));
        let short = download(&job(dir.path(), &hash, Some(200)), &mut pieces(&data, 40, false), &mut |_, _| {}, &|| false);
        assert_eq!(short, Err(DownloadError::Network));
        assert!(files(dir.path()).iter().all(|f| !f.ends_with(".partial")), "{:?}", files(dir.path()));
    }

    #[test]
    fn a_failing_source_and_a_cancel_leave_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let mut calls = 0;
        let mut flaky = |_: u64| {
            calls += 1;
            if calls == 1 {
                Ok(Chunk { bytes: vec![1; 10], total: Some(20) })
            } else {
                Err(DownloadError::Status(503))
            }
        };
        assert_eq!(
            download(&job(dir.path(), &"0".repeat(64), None), &mut flaky, &mut |_, _| {}, &|| false),
            Err(DownloadError::Status(503))
        );
        let data = vec![1u8; 10];
        let stop = Cell::new(false);
        let r = download(&job(dir.path(), &sha(&data), None), &mut pieces(&data, 5, true), &mut |_, _| stop.set(true), &|| stop.get());
        assert_eq!(r, Err(DownloadError::Cancelled));
        assert!(files(dir.path()).is_empty());
    }

    #[test]
    fn only_plain_names_are_written() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["../evil.msi", "a/b.msi", ""] {
            let j = Download { dir: dir.path(), name, sha256: "", size: None };
            assert_eq!(download(&j, &mut |_| Err(DownloadError::Network), &mut |_, _| {}, &|| false), Err(DownloadError::Io), "{name}");
        }
    }

    #[test]
    fn verifying_catches_changes_and_things_that_are_no_files() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.bin");
        fs::write(&file, b"abc").unwrap();
        assert_eq!(verify_file(&file, &sha(b"abc")), Ok(()));
        assert_eq!(verify_file(&file, &sha(b"abd")), Err(VerifyError::Mismatch));
        assert_eq!(verify_file(&dir.path().join("gone"), &sha(b"abc")), Err(VerifyError::NotAFile));
        assert_eq!(verify_file(dir.path(), &sha(b"abc")), Err(VerifyError::NotAFile));
        #[cfg(unix)]
        {
            let link = dir.path().join("link.bin");
            std::os::unix::fs::symlink(&file, &link).unwrap();
            assert_eq!(verify_file(&link, &sha(b"abc")), Err(VerifyError::NotAFile));
        }
    }

    #[test]
    fn only_files_in_the_updates_folder_with_the_right_name_may_be_installed() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("updates");
        fs::create_dir_all(dir.join("sub")).unwrap();
        let good = dir.join("Kasboek-1.0.0-win-x64.msi");
        fs::write(&good, b"x").unwrap();
        fs::write(dir.join("evil.msi"), b"x").unwrap();
        fs::write(dir.join("sub").join("Kasboek-1.0.0-win-x64.msi"), b"x").unwrap();
        fs::write(root.path().join("Kasboek-1.0.0-win-x64.msi"), b"x").unwrap();
        assert!(is_update_file(&dir, &good, Kind::Msi, "x86_64"));
        assert!(!is_update_file(&dir, &good, Kind::Msi, "aarch64"));
        assert!(!is_update_file(&dir, &good, Kind::Dmg, "x86_64"));
        assert!(!is_update_file(&dir, &dir.join("evil.msi"), Kind::Msi, "x86_64"));
        assert!(!is_update_file(&dir, &dir.join("sub").join("Kasboek-1.0.0-win-x64.msi"), Kind::Msi, "x86_64"));
        assert!(!is_update_file(&dir, &root.path().join("Kasboek-1.0.0-win-x64.msi"), Kind::Msi, "x86_64"));
        assert!(!is_update_file(&dir, &dir.join("..").join("updates").join("Kasboek-1.0.0-win-x64.msi"), Kind::Msi, "x86_64"));
        assert!(!is_update_file(&dir, &dir.join("missing-win-x64.msi"), Kind::Msi, "x86_64"));
        #[cfg(unix)]
        {
            let link = dir.join("Kasboek-2.0.0-win-x64.msi");
            std::os::unix::fs::symlink(root.path().join("Kasboek-1.0.0-win-x64.msi"), &link).unwrap();
            assert!(!is_update_file(&dir, &link, Kind::Msi, "x86_64"));
        }
    }

    #[test]
    fn private_files_replace_what_was_there() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pending.json");
        write_private(&file, b"one").unwrap();
        write_private(&file, b"two").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"two");
    }
}
