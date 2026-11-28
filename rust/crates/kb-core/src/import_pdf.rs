//! Import sessions from PDF statements (`openPdfSession` in src/main/pdf/open.ts and `analyzeGrid` in src/core/import.ts).
//!
//! Reading the file is the service's business (`import.analyzePdf` runs the reader process on a job thread, ops/pdf.rs in
//! kb-service); this module holds what happens on either side of it: checking the request and the account before the read,
//! and opening the session from the statement the text gives (`kb_pdf::analyze_pdf`) after it. The session itself, its
//! preview and its commit are in `import.rs`, shared with CSV and XML files.
use crate::core::Core;
use crate::error::{AppError, AppResult};
use crate::import::{open_session, ImportPreview, Kind, Opening};
use crate::input::{parse_input, Id, Text};
use crate::ops::import::decode_base64;
use kb_db::Store;
use kb_pdf::{is_pdf, PdfAnalysis};
use serde::Deserialize;
use serde_json::Value;

/// The input of `import.analyzePdf`, checked the way its contract does.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AnalyzePdfIn {
    file_name: Text<1, 260>,
    content_base64: Text<1, 14_000_000>,
    account_id: Id,
}

pub struct PdfRequest {
    pub file_name: String,
    pub bytes: Vec<u8>,
    pub account_id: i64,
}

/// Checks the input of `import.analyzePdf` (`op.invalid_input` otherwise) and decodes the file (`Buffer.from(text, 'base64')`).
pub fn parse_request(raw: Value) -> AppResult<PdfRequest> {
    let i: AnalyzePdfIn = parse_input(raw)?;
    Ok(PdfRequest { file_name: i.file_name.0, bytes: decode_base64(&i.content_base64.0), account_id: i.account_id.0 })
}

/// What `openPdfSession` checks before it reads: the file is a PDF, and the account exists. Gives the account's number, which
/// tells the statement's own account from another one.
pub fn check_request<S: Store>(core: &Core<S>, request: &PdfRequest) -> AppResult<Option<String>> {
    if !is_pdf(&request.bytes) {
        return Err(AppError::new("import.not_pdf", "This is not a PDF file."));
    }
    let account =
        core.db()?.account_get(request.account_id)?.ok_or_else(|| AppError::new("accounts.not_found", "Choose an account first."))?;
    Ok(account.iban)
}

/// `analyzeGrid`: opens the session from the grid and the session data of a PDF statement. When no table is found the session
/// still opens, with an empty grid.
pub fn analyze_grid<S: Store>(core: &Core<S>, file_name: &str, account_id: i64, analysis: PdfAnalysis) -> AppResult<ImportPreview> {
    core.db()?.account_get(account_id)?.ok_or_else(|| AppError::new("accounts.not_found", "Choose an account first."))?;
    if analysis.grid.len() < 2 && analysis.pdf.lines.is_empty() {
        return Err(AppError::new("import.empty", "This file has no rows to import."));
    }
    open_session(
        core,
        Opening {
            file_name: file_name.to_owned(),
            account_id,
            encoding: "pdf",
            rows: analysis.grid,
            kind: Kind::Pdf,
            delimiter: ',',
            xml: None,
            pdf: Some(analysis.pdf),
            mapping: None,
        },
    )
}
