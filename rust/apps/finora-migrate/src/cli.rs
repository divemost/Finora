//! The flow of the tool, from the arguments to the new file. `run` takes its prompter and output as arguments so tests drive it.
use crate::output::{self, OutputError};
use crate::prompt::Prompter;
use kb_crypto::transfer::{AuthMode, TransferHeader, TransferKind};
use kb_legacy::{convert, Converted, Refusal, Secret, MAX_INPUT};
use std::io::{Read, Write};
use std::path::PathBuf;
use zeroize::Zeroizing;

const TRIES: usize = 3;

pub const USAGE: &str = "Usage: finora-migrate [--recovery-key] [--check] [--stdin] <old.kasboek> [<new.finora>]

Turns a Kasboek export or backup into a Finora export, with a new password and a new recovery key.
  --recovery-key  open the old file with its recovery key instead of the password
  --check         open and verify the old file only; write nothing
  --stdin         read the secrets as lines on stdin instead of from the terminal
The new file is written next to the old one (same name, .finora) unless you give a name. An existing file is never replaced.
Exit codes: 0 done, 1 refused, 2 wrong use.";

pub struct Options {
    pub input: PathBuf,
    pub output: Option<PathBuf>,
    pub recovery_key: bool,
    pub check_only: bool,
    /// Whether stdout is a terminal; the new recovery key is only printed without a warning there.
    pub stdout_is_terminal: bool,
    /// Unix time in milliseconds.
    pub now_ms: i64,
}

/// A refusal (exit 1) with the text for the person.
#[derive(Debug)]
pub struct Failure(pub String);

impl From<Refusal> for Failure {
    fn from(r: Refusal) -> Self {
        Self(r.to_string())
    }
}

impl From<OutputError> for Failure {
    fn from(e: OutputError) -> Self {
        Self(e.to_string())
    }
}

fn say(out: &mut dyn Write, text: &str) -> Result<(), Failure> {
    writeln!(out, "{text}").map_err(|_| Failure("The output could not be written.".into()))
}

fn read_input(path: &std::path::Path) -> Result<Vec<u8>, Failure> {
    let cannot = |_| Failure("The file could not be read.".into());
    let file = std::fs::File::open(path).map_err(cannot)?;
    let mut bytes = Vec::new();
    file.take(MAX_INPUT + 1).read_to_end(&mut bytes).map_err(cannot)?;
    if bytes.len() as u64 > MAX_INPUT {
        return Err(Failure("This file is too large to be a Kasboek export.".into()));
    }
    Ok(bytes)
}

/// Text from the file reduced to printable ASCII, so it can't move the cursor, rewrite the screen or reorder text (bidi
/// overrides, zero-width and other format characters are dropped with the rest).
fn plain(text: &str) -> String {
    text.chars().filter(|c| c.is_ascii_graphic() || *c == ' ').collect()
}

/// Only for a header that [`open_old`] has authenticated: before that, nothing in it is trusted.
pub(crate) fn describe(header: &TransferHeader) -> String {
    let mode = match header.mode {
        AuthMode::Password => "password",
        AuthMode::Device => "this computer only (recovery key needed)",
    };
    let kind = match header.kind {
        TransferKind::Export => "export",
        TransferKind::Backup => "backup",
    };
    format!(
        "Kasboek {kind} from {date}, made by version {version}, schema {schema}, login: {mode}, 2FA: {twofa}",
        date = plain(&header.created_at),
        version = plain(&header.app_version),
        schema = header.schema_version,
        twofa = if header.two_factor { "yes" } else { "no" },
    )
}

fn ask(p: &mut dyn Prompter, question: &str) -> Result<Zeroizing<String>, Failure> {
    p.secret(question).ok().flatten().ok_or_else(|| Failure("No answer was given.".into()))
}

/// Up to three tries at the old file's secret.
fn open_old(
    file: &[u8],
    header: &TransferHeader,
    by_recovery_key: bool,
    p: &mut dyn Prompter,
    now_ms: i64,
) -> Result<kb_crypto::transfer::TransferContents, Failure> {
    if !by_recovery_key && header.slots.password.is_none() {
        return Err(Refusal::NeedsRecovery.into());
    }
    for attempt in 1..=TRIES {
        let result = if by_recovery_key {
            let key = ask(p, "Recovery key of the old file: ")?;
            convert::open(file, &Secret::RecoveryKey(&key), now_ms as f64 / 1000.0)
        } else {
            let password = ask(p, "Password of the old file: ")?;
            let code = if header.two_factor { Some(ask(p, "2FA code: ")?) } else { None };
            convert::open(
                file,
                &Secret::Password { password: &password, code: code.as_deref().map(String::as_str) },
                now_ms as f64 / 1000.0,
            )
        };
        match result {
            Err(Refusal::WrongCredentials) if attempt < TRIES => eprintln!("{} Try again.", Refusal::WrongCredentials),
            other => return other.map_err(Failure::from),
        }
    }
    Err(Refusal::WrongCredentials.into())
}

/// Two matching entries that pass the password rules, in up to three tries.
fn new_password(p: &mut dyn Prompter) -> Result<Zeroizing<String>, Failure> {
    for _ in 0..TRIES {
        let first = ask(p, "New password for the Finora file: ")?;
        let check = kb_rules::password::check_password(&first);
        if !check.ok {
            let issues: Vec<&str> = check.issues.iter().map(|i| i.as_str()).collect();
            eprintln!(
                "That password is too weak ({}). Use 12 or more characters of three kinds, nothing common or patterned.",
                issues.join(", ")
            );
            continue;
        }
        if *ask(p, "New password again: ")? != *first {
            eprintln!("The two entries differ.");
            continue;
        }
        return Ok(first);
    }
    Err(Failure("No usable new password was given.".into()))
}

pub fn run(options: &Options, p: &mut dyn Prompter, out: &mut dyn Write) -> Result<(), Failure> {
    let target = match (&options.output, options.check_only) {
        (_, true) => None,
        (Some(path), false) => Some(path.clone()),
        (None, false) => Some(output::default_output(&options.input)),
    };
    if let Some(target) = &target {
        output::check_paths(&options.input, target)?;
    }
    let file = read_input(&options.input)?;
    let header = convert::read_header(&file)?;

    let old = open_old(&file, &header, options.recovery_key, p, options.now_ms)?;
    // The encrypted file is no longer needed; the opened copy is what is converted.
    drop(file);
    say(out, &describe(&old.header))?;
    let report = convert::check_database(&old.db_file, &old.vault, old.header.schema_version)?;
    let total: i64 = report.counts.iter().map(|(_, n)| n).sum();
    say(
        out,
        &format!(
            "The old file opens and its database is sound: schema {}, {} rows in {} tables.",
            report.schema,
            total,
            report.counts.len()
        ),
    )?;
    let Some(target) = target else {
        return say(out, "Check only: nothing was written.");
    };

    let password = new_password(p)?;
    let converted = convert::build(&old, &password, options.now_ms, env!("CARGO_PKG_VERSION"))?;
    convert::round_trip(&converted.bytes, &old, &password, &converted.recovery_key, options.now_ms)?;
    let two_factor = old.header.two_factor;
    drop(old);
    output::write_noclobber(&target, &converted.bytes)?;
    let Converted { bytes, recovery_key } = converted;
    drop(bytes);

    say(out, &format!("Written: {}", target.display()))?;
    say(out, "The new file opens with your new password and with the new recovery key (checked).")?;
    say(out, "Your new recovery key. Write it down now; it is shown only this once:")?;
    if !options.stdout_is_terminal {
        eprintln!("Warning: the recovery key is being written to something that is not a terminal. It may end up in a log or a file.");
    }
    say(out, &recovery_key)?;
    if two_factor {
        say(out, "Your 2FA carried over: use the same authenticator entry (it may still be labelled Kasboek).")?;
    }
    say(out, "Next: open Finora, choose Import and pick the new file.")
}
