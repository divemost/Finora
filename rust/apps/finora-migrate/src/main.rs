//! finora-migrate: the one-way import of a Kasboek export or backup into Finora. A separate program, not part of the app:
//! it reads the old file with Kasboek's names and writes a new Finora file with a new password, a new recovery key and
//! fresh key slots. The old file is never changed. Secrets are asked without echo and never logged.
mod cli;
mod convert;
mod legacy;
mod output;
mod prompt;
#[cfg(test)]
mod tests;

use cli::{Options, USAGE};
use std::io::{self, IsTerminal};
use std::process::ExitCode;

// Without the test-clock feature the loop never takes a second value from `args`, which clippy would turn into a `for`.
#[cfg_attr(not(feature = "test-clock"), allow(clippy::while_let_on_iterator))]
fn parse(args: impl Iterator<Item = String>) -> Result<(Options, bool), String> {
    let (mut recovery_key, mut check_only, mut stdin) = (false, false, false);
    #[cfg_attr(not(feature = "test-clock"), allow(unused_mut))]
    let mut now_ms: Option<i64> = None;
    let mut files = Vec::new();
    let mut args = args;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--recovery-key" => recovery_key = true,
            "--check" => check_only = true,
            "--stdin" => stdin = true,
            #[cfg(feature = "test-clock")]
            "--now-ms" => {
                now_ms = Some(args.next().and_then(|v| v.parse::<i64>().ok()).ok_or("--now-ms needs a number")?);
            }
            "--help" | "-h" => return Err(String::new()),
            flag if flag.starts_with("--") => return Err(format!("Unknown option {flag}.")),
            _ => files.push(arg),
        }
    }
    let mut files = files.into_iter();
    let input = files.next().ok_or("Name the old file.")?.into();
    let output = files.next().map(Into::into);
    if files.next().is_some() {
        return Err("Too many file names.".into());
    }
    let now_ms =
        now_ms.unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64));
    Ok((Options { input, output, recovery_key, check_only, stdout_is_terminal: io::stdout().is_terminal(), now_ms }, stdin))
}

fn main() -> ExitCode {
    let (options, stdin) = match parse(std::env::args().skip(1)) {
        Ok(parsed) => parsed,
        Err(message) => {
            if !message.is_empty() {
                eprintln!("{message}");
            }
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    if !stdin && !io::stdin().is_terminal() {
        eprintln!("Secrets are asked on a terminal. Use --stdin to give them as lines on stdin.");
        return ExitCode::from(2);
    }
    // A Windows console can't be read without its own line buffer, which would keep the secret.
    if cfg!(windows) && stdin && io::stdin().is_terminal() {
        eprintln!("--stdin is for piped input. On a terminal, leave it out: the secrets are then asked without echo.");
        return ExitCode::from(2);
    }
    let mut stdout = io::stdout();
    let result = if stdin {
        let Ok(input) = prompt::unbuffered_stdin() else {
            eprintln!("Standard input could not be opened.");
            return ExitCode::from(1);
        };
        cli::run(&options, &mut prompt::Lines(input), &mut stdout)
    } else {
        cli::run(&options, &mut prompt::Terminal, &mut stdout)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(failure) => {
            eprintln!("{}", failure.0);
            ExitCode::from(1)
        }
    }
}
