//! The PDF reader process of the app: `kasboek --pdf-reader`, run as the real binary. It must be the very first thing `main` does (no
//! window, no log, no preferences, no data folder), read the PDF from stdin and answer in JSON lines; and the service that starts
//! it (`import.analyzePdf`) must come to the same previews and error codes with it. The memory cap (1 GiB, the allocator is
//! installed in this binary only) is reached with a decompression bomb. Everything here is invented; no PDF text is printed.
use kb_crypto::slot::Argon2Cost;
use kb_service::{block_on, AppError, AppService, CoreOptions, CoreService};
use kb_session::seal::FileSeal;
use kb_session::time::ManualClock;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;

#[path = "../../../crates/kb-pdf/tests/support/mod.rs"]
mod support;
use support::*;

const EXE: &str = env!("CARGO_BIN_EXE_kasboek");

fn rig() -> (CoreService, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let mut options = CoreOptions::new(dir.path().to_path_buf());
    options.seal = Box::new(FileSeal::new([3; 32]));
    options.clock = Some(Arc::new(ManualClock::new(1_794_650_400_000)));
    options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
    options.pdf_reader = Some(PathBuf::from(EXE));
    let service = CoreService::open(options).unwrap();
    call(&service, "auth.setup", json!({ "mode": "password", "password": "Tulip-Harbour-Lantern-48" })).unwrap();
    let account = json!({ "name": "Checking", "bank": "Invented Bank", "iban": "BE68 5390 0754 7034", "currency": "EUR" });
    call(&service, "accounts.create", account).unwrap();
    (service, dir)
}

fn call(service: &CoreService, op: &str, input: Value) -> Result<Value, AppError> {
    block_on(service.invoke(op, input))
}

fn base64(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { A[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

fn analyze(service: &CoreService, bytes: &[u8]) -> Result<Value, AppError> {
    call(service, "import.analyzePdf", json!({ "fileName": "statement.pdf", "contentBase64": base64(bytes), "accountId": 1 }))
}

#[cfg(target_os = "linux")]
/// A one-page PDF whose content stream is `mib` MiB of zeros, a few hundred KB deflated: each MiB is compressed on its own (full
/// flush) and the compressed piece is repeated.
fn bomb(mib: usize) -> Vec<u8> {
    use flate2::{Compress, Compression, FlushCompress};
    let mut piece = Vec::with_capacity(1 << 16);
    let mut deflate = Compress::new(Compression::best(), false);
    let zeros = vec![0_u8; 1 << 20];
    while deflate.total_in() < zeros.len() as u64 || piece.len() == piece.capacity() {
        piece.reserve(1 << 16);
        let before = deflate.total_in() as usize;
        deflate.compress_vec(&zeros[before..], &mut piece, FlushCompress::Full).unwrap();
    }
    let mut stream = vec![0x78, 0x9c];
    for _ in 0..mib {
        stream.extend_from_slice(&piece);
    }
    stream.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    // The checksum of zeros: the sum stays 1 and the second sum counts the bytes.
    let adler = (((mib as u64) << 20) % 65521) as u32;
    stream.extend_from_slice(&((adler << 16) | 1).to_be_bytes());
    let objects: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>".to_vec(),
        [format!("<< /Length {} /Filter /FlateDecode >>\nstream\n", stream.len()).into_bytes(), stream, b"\nendstream".to_vec()].concat(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    out
}

#[test]
fn the_app_started_as_the_reader_touches_nothing_and_answers_in_json_lines() {
    // An empty environment but for a home that must stay empty: no preferences, no data folder, no log, no window.
    let home = tempfile::tempdir().unwrap();
    let mut command = Command::new(EXE);
    command.arg("--pdf-reader").env_clear();
    // Windows does not start a process without its system folder.
    for name in ["SystemRoot", "WINDIR"].into_iter().filter(|_| cfg!(windows)) {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    let mut child = command
        .env("HOME", home.path())
        .env("XDG_CONFIG_HOME", home.path())
        .env("XDG_DATA_HOME", home.path())
        .env("APPDATA", home.path())
        .current_dir(home.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let bytes = make_pdf(&statement_pages(), &Opts::default());
    let writer = std::thread::spawn(move || stdin.write_all(&bytes));
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
    let mut err = String::new();
    child.stderr.take().unwrap().read_to_string(&mut err).unwrap();
    assert!(child.wait().unwrap().success());
    writer.join().unwrap().unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 4, "{} lines", lines.len());
    assert!(lines[..3].iter().all(|l| l.starts_with("{\"progress\":{\"page\":")));
    assert!(lines[3].starts_with("{\"ok\":true,\"result\":{\"pages\":["));
    assert_eq!(err, "");
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0, "the reader created something");
}

#[test]
fn the_service_reads_a_statement_with_the_app_as_the_reader() {
    let (service, _dir) = rig();
    let preview = analyze(&service, &make_pdf(&statement_pages(), &Opts::default())).unwrap();
    assert_eq!(preview["fileKind"], "pdf");
    assert_eq!(preview["stats"]["ready"], 4);
    assert_eq!(preview["pdf"]["reconciliation"]["differenceCents"], 0.0);
    assert_eq!(call(&service, "import.commit", json!({ "sessionId": preview["sessionId"] })).unwrap()["imported"], 4);
}

#[test]
fn a_damaged_or_hostile_file_gets_an_error_code_and_never_hangs_the_app() {
    let (service, _dir) = rig();
    let code = |bytes: &[u8]| analyze(&service, bytes).map(|_| "ok".to_owned()).unwrap_or_else(|e| e.code);
    assert_eq!(code(b"%PDF-1.4\nthis is not a PDF"), "import.pdf_broken");
    assert_eq!(code(&make_pdf(&statement_pages(), &Opts { encrypted: true, ..Opts::default() })), "import.pdf_password");
    // Seeded damage to a good file: an answer in every case, one of the protocol's codes or a statement.
    let good = make_pdf(&statement_pages(), &Opts { flate: true, ..Opts::default() });
    let mut seed = 0x2545_f491_4f6c_dd1d_u64;
    for _ in 0..12 {
        let mut bytes = good.clone();
        for _ in 0..8 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let at = 9 + (seed as usize) % (bytes.len() - 9);
            bytes[at] = (seed >> 32) as u8;
        }
        let answer = code(&bytes);
        assert!(
            ["ok", "import.pdf_broken", "import.pdf_scanned", "import.pdf_password", "import.pdf_too_large"].contains(&answer.as_str()),
            "{answer}"
        );
    }
    // The reader is free for the next file after all of them.
    assert_eq!(analyze(&service, &make_pdf(&statement_pages(), &Opts::default())).unwrap()["stats"]["ready"], 4);
}

#[cfg(target_os = "linux")]
#[test]
fn a_decompression_bomb_hits_the_memory_cap_of_the_app() {
    use std::time::{Duration, Instant};
    let (service, _dir) = rig();
    // 1.25 GiB of zeros in one content stream, under 2 MB deflated; the cap is 1 GiB of live memory.
    let bomb = bomb(1280);
    assert!(bomb.len() < 4 * 1024 * 1024, "{}", bomb.len());
    let started = Instant::now();
    let e = analyze(&service, &bomb).unwrap_err();
    assert_eq!(
        (e.code.as_str(), e.message.as_str()),
        ("import.pdf_too_large", "This PDF is too large or too complex to read. Try a PDF of one statement.")
    );
    // The cap answers; the 60 s limit would give the same code.
    assert!(started.elapsed() < Duration::from_secs(50), "{:?}", started.elapsed());
}
