//! Service operations: import.analyzePdf and import.pdfCancel (src/main/ipc.ts, src/main/pdf/{open,run,handle,protocol}.ts).
//!
//! A PDF is an untrusted file read by a parser, so the text is read in a process of its own: the app's own executable started
//! with `--pdf-reader` (`kb_pdf::read_pdf_in_child`: empty environment, no output, memory cap, 60 s limit, every answer
//! checked). This job thread feeds it the bytes, passes its progress on as `import.pdfProgress` events, and kills it in every
//! case. One read at a time (`import.pdf_busy`); Cancel and the lock stop it (`import.pdf_cancelled`). The statement is then
//! read from the text and the session opened by kb-core (`import_pdf.rs`). Nothing the file says is logged.
use crate::jobs::{JobCtx, ServiceTable};
use crate::{AppError, AppEvent};
use kb_core::import_pdf::{analyze_grid, check_request, parse_request};
use kb_pdf::{analyze_pdf, read_pdf_in_child, ChildOptions, PdfError};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(super) fn register(table: &mut ServiceTable) {
    table.add("import.analyzePdf", analyze_pdf_op);
    table.add("import.pdfCancel", pdf_cancel);
}

/// The reader process and the one read in progress of a service (`createReadSlot` of src/main/pdf/handle.ts).
#[derive(Default)]
pub(crate) struct PdfReader {
    /// The executable to start with `--pdf-reader`: this program when `None`.
    exe: Option<PathBuf>,
    /// The cancel flag of the read in progress.
    current: Mutex<Option<Arc<AtomicBool>>>,
}

impl PdfReader {
    pub(crate) fn new(exe: Option<PathBuf>) -> Self {
        Self { exe, current: Mutex::new(None) }
    }

    /// Takes the slot for a new read; `None` when a read already holds it.
    fn claim(self: &Arc<Self>) -> Option<Claim> {
        let mut current = self.current.lock().unwrap_or_else(|e| e.into_inner());
        if current.is_some() {
            return None;
        }
        let flag = Arc::new(AtomicBool::new(false));
        *current = Some(flag.clone());
        Some(Claim { reader: self.clone(), flag })
    }

    /// Stops the read in progress (Cancel).
    fn abort(&self) {
        if let Some(flag) = self.current.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            flag.store(true, Ordering::SeqCst);
        }
    }

    fn exe(&self) -> Option<PathBuf> {
        self.exe.clone().or_else(|| std::env::current_exe().ok())
    }
}

/// The slot, held by one read; a read only ever frees its own.
struct Claim {
    reader: Arc<PdfReader>,
    flag: Arc<AtomicBool>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut current = self.reader.current.lock().unwrap_or_else(|e| e.into_inner());
        if current.as_ref().is_some_and(|f| Arc::ptr_eq(f, &self.flag)) {
            *current = None;
        }
    }
}

fn app_error(e: PdfError) -> AppError {
    AppError::new(&e.code, e.message)
}

/// Reads the text of the file in the reader process. The lock cancels the job: the watcher passes that on to the read.
fn read(ctx: &JobCtx, claim: &Claim, bytes: &[u8]) -> Result<kb_pdf::PdfText, AppError> {
    let Some(exe) = ctx.pdf().exe() else {
        return Err(AppError::new(
            "import.pdf_reader_unavailable",
            "The PDF reader could not be started. This is not a problem with the file.",
        ));
    };
    let (job, flag, over) = (ctx.cancel().clone(), claim.flag.clone(), AtomicBool::new(false));
    let mut on_page =
        |page: usize, pages: usize| ctx.emit(AppEvent::Other(json!({ "type": "import.pdfProgress", "page": page, "pages": pages })));
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !over.load(Ordering::SeqCst) {
                if job.is_cancelled() {
                    flag.store(true, Ordering::SeqCst);
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        });
        let read = read_pdf_in_child(
            &exe,
            bytes,
            ChildOptions { cancel: Some(&claim.flag), on_page: Some(&mut on_page), ..ChildOptions::default() },
        );
        over.store(true, Ordering::SeqCst);
        read.map_err(app_error)
    })
}

fn analyze_pdf_op(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let request = parse_request(input)?;
    let claim = ctx
        .pdf()
        .claim()
        .ok_or_else(|| AppError::new("import.pdf_busy", "Another PDF is still being read. Wait a moment and try again."))?;
    // The file and the account are checked before the read, so a wrong file is refused at once.
    let (request, iban) = ctx.with_core(move |w| check_request(w.core(), &request).map(|iban| (request, iban)))??;
    let text = read(ctx, &claim, &request.bytes)?;
    let (file_name, account_id) = (request.file_name, request.account_id);
    let analysis = analyze_pdf(&text, iban.as_deref());
    drop(text);
    ctx.with_core(move |w| {
        let preview = analyze_grid(w.core(), &file_name, account_id, analysis)?;
        serde_json::to_value(preview).map_err(|_| AppError::failed())
    })?
}

fn pdf_cancel(ctx: &JobCtx, _input: Value) -> Result<Value, AppError> {
    ctx.pdf().abort();
    Ok(json!({ "ok": true }))
}
