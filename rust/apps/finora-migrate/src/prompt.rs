//! Reading secrets. They never come from argv or the environment, and never go to a log: either the terminal without echo,
//! or (`--stdin`, for tests and scripts) lines on stdin. Every secret is held in a `Zeroizing` string.
use std::fs::File;
use std::io::{self, Read, Write};
#[cfg(unix)]
use std::os::fd::AsFd;
#[cfg(windows)]
use std::os::windows::io::AsHandle;
use zeroize::Zeroizing;

pub trait Prompter {
    /// Asks for one secret. `Ok(None)` when there is nothing more to read.
    fn secret(&mut self, question: &str) -> io::Result<Option<Zeroizing<String>>>;
}

/// The terminal, without echo.
pub struct Terminal;

impl Prompter for Terminal {
    fn secret(&mut self, question: &str) -> io::Result<Option<Zeroizing<String>>> {
        let mut line = Zeroizing::new(rpassword::prompt_password(question)?);
        while line.ends_with(['\r', '\n']) {
            line.pop();
        }
        Ok(Some(line))
    }
}

/// Standard input as an unbuffered file (a duplicate of the descriptor). `Stdin` keeps what it read in a buffer of its
/// own that can't be wiped; reading the descriptor directly, one byte at a time, leaves no copy of a secret there.
pub fn unbuffered_stdin() -> io::Result<File> {
    #[cfg(unix)]
    let owned = io::stdin().as_fd().try_clone_to_owned()?;
    #[cfg(windows)]
    let owned = io::stdin().as_handle().try_clone_to_owned()?;
    Ok(File::from(owned))
}

/// The longest secret line (bytes, without the line end). The buffer is allocated once at this size, so it never moves and
/// leaves no old copy behind, and a stream without a line end can't grow it without bound.
const MAX_SECRET: usize = 1024;

/// One secret per line of an unbuffered reader (see [`unbuffered_stdin`]); never give it a `BufReader`. The bytes go
/// straight into a `Zeroizing` buffer of fixed size that becomes the returned string (the same allocation, no copy).
/// A line must end with a newline and be at most `MAX_SECRET` bytes; anything else is an error. Best effort: the kernel's pipe or
/// terminal buffers, the program that feeds the pipe, swap and core dumps are outside this tool's reach.
/// The questions go to stderr so that stdout stays for the results.
pub struct Lines<R: Read>(pub R);

impl<R: Read> Prompter for Lines<R> {
    fn secret(&mut self, question: &str) -> io::Result<Option<Zeroizing<String>>> {
        let mut err = io::stderr();
        write!(err, "{question}")?;
        err.flush()?;
        let mut line = Zeroizing::new(Vec::with_capacity(MAX_SECRET));
        let mut byte = Zeroizing::new([0u8; 1]);
        let mut ended_line = false;
        loop {
            match self.0.read(&mut *byte) {
                Ok(0) if line.is_empty() => break,
                Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the line has no end")),
                Ok(_) if byte[0] == b'\n' => {
                    ended_line = true;
                    break;
                }
                Ok(_) if line.len() >= MAX_SECRET => return Err(io::Error::new(io::ErrorKind::InvalidData, "the line is too long")),
                Ok(_) => line.push(byte[0]),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        if line.is_empty() && !ended_line {
            return Ok(None);
        }
        let mut line = Zeroizing::new(String::from_utf8(std::mem::take(&mut *line)).map_err(|e| {
            drop(Zeroizing::new(e.into_bytes()));
            io::Error::new(io::ErrorKind::InvalidData, "not UTF-8")
        })?);
        while line.ends_with('\r') {
            line.pop();
        }
        Ok(Some(line))
    }
}
