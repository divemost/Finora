//! Dev-only command line for the differential checks (`rust/parity`). Never shipped.
//!
//! Every command prints one JSON document (or, for `db-dump`, text) on stdout. On failure it prints
//! `{"error":{"code","message"}}` and exits with 1. Secrets are arguments or stdin: use invented ones only.
//! `kb-cli help` lists the commands.
mod commands;
mod repl;
mod scenario;

use serde_json::json;
use std::process::ExitCode;

/// The memory cap of the reader process (`--pdf-reader` below), as in the app: a hostile PDF in a parity run must not eat the machine.
#[global_allocator]
static ALLOC: kb_pdf::cap::CappedAlloc = kb_pdf::cap::CappedAlloc;

fn main() -> ExitCode {
    // The PDF reader process a service scenario starts (this program is the service's executable): nothing else runs.
    if std::env::args_os().nth(1).is_some_and(|a| a == kb_pdf::process::READER_ARG) {
        kb_pdf::run_reader_process();
        return ExitCode::SUCCESS;
    }
    let args: Vec<String> = std::env::args().skip(1).collect();
    match commands::run(&args) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            println!("{}", json!({ "error": { "code": error.code, "message": error.message } }));
            ExitCode::FAILURE
        }
    }
}
