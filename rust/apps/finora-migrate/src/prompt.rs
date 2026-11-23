//! Reading secrets. They never come from argv or the environment, and never go to a log: either the terminal without echo,
//! or (`--stdin`, for tests and scripts) lines on stdin. Every secret is held in a `Zeroizing` string.
use std::io::{self, BufRead, Write};
use zeroize::Zeroizing;

pub trait Prompter {
    /// Asks for one secret. `Ok(None)` when there is nothing more to read.
    fn secret(&mut self, question: &str) -> io::Result<Option<Zeroizing<String>>>;
}

/// The terminal, without echo.
pub struct Terminal;

impl Prompter for Terminal {
    fn secret(&mut self, question: &str) -> io::Result<Option<Zeroizing<String>>> {
        let line = Zeroizing::new(rpassword::prompt_password(question)?);
        Ok(Some(Zeroizing::new(line.trim_end_matches(['\r', '\n']).to_owned())))
    }
}

/// One secret per line of a reader. The questions go to stderr so that stdout stays for the results.
pub struct Lines<R: BufRead>(pub R);

impl<R: BufRead> Prompter for Lines<R> {
    fn secret(&mut self, question: &str) -> io::Result<Option<Zeroizing<String>>> {
        let mut err = io::stderr();
        write!(err, "{question}")?;
        err.flush()?;
        let mut line = Zeroizing::new(String::new());
        if self.0.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        Ok(Some(Zeroizing::new(line.trim_end_matches(['\r', '\n']).to_owned())))
    }
}
