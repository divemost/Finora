//! Writing the new file: whole or not there, and never over something that exists.
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const OUTPUT_EXTENSION: &str = "finora";

#[derive(Debug, Error)]
pub enum OutputError {
    #[error("The new file must end in .{OUTPUT_EXTENSION}.")]
    Extension,
    #[error("That is the file being converted. The old file is never changed.")]
    SameAsInput,
    #[error("A file with that name already exists. Nothing was written; choose another name.")]
    Exists,
    #[error("The new file could not be written: {0}")]
    Io(String),
}

/// `<folder>/<stem>.finora` next to the input.
pub fn default_output(input: &Path) -> PathBuf {
    input.with_extension(OUTPUT_EXTENSION)
}

/// Checks the names before anything is asked or decrypted.
pub fn check_paths(input: &Path, output: &Path) -> Result<(), OutputError> {
    if output.extension().and_then(|e| e.to_str()) != Some(OUTPUT_EXTENSION) {
        return Err(OutputError::Extension);
    }
    let same = output == input || matches!((output.canonicalize(), input.canonicalize()), (Ok(a), Ok(b)) if a == b);
    if same {
        return Err(OutputError::SameAsInput);
    }
    if output.symlink_metadata().is_ok() {
        return Err(OutputError::Exists);
    }
    Ok(())
}

/// Creates a new file, readable by its owner only on Unix (the same as kb-update's `create_private`, which this tool does
/// not depend on). On Windows the file inherits the folder's access list (its content is encrypted anyway).
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Writes `<output>.partial` (created new, synced), then links it to `output` without overwriting, and removes the partial
/// file. Where links are not possible (some USB sticks), the bytes are written straight to `output`, created new, and the
/// file is removed again if that fails. On a failure nothing is left behind.
pub fn write_noclobber(output: &Path, bytes: &[u8]) -> Result<(), OutputError> {
    let io = |e: std::io::Error| OutputError::Io(e.kind().to_string());
    let mut partial = output.as_os_str().to_owned();
    partial.push(".partial");
    let partial = PathBuf::from(partial);
    let mut file = create_private(&partial).map_err(io)?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    let placed = written.and_then(|()| std::fs::hard_link(&partial, output));
    let _ = std::fs::remove_file(&partial);
    match placed {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(OutputError::Exists),
        Err(_) => {
            let mut file = create_private(output).map_err(|e| match e.kind() {
                std::io::ErrorKind::AlreadyExists => OutputError::Exists,
                _ => io(e),
            })?;
            let written = file.write_all(bytes).and_then(|()| file.sync_all());
            drop(file);
            written.map_err(|e| {
                let _ = std::fs::remove_file(output);
                io(e)
            })
        }
    }
}
