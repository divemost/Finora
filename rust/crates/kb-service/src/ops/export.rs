//! Service operations: export.csv (src/main/export.ts): the transactions as CSV for an accountant or a spreadsheet, written to
//! the file the person picks in the save dialog. The CSV itself is `kb_core::export`.
use crate::jobs::{JobCtx, ServiceTable};
use crate::AppError;
use kb_core::export::{parse_csv_request, transactions_csv};
use kb_core::{Actor, AppResult};
use serde_json::{json, Value};

const FILTER: [(&str, &[&str]); 1] = [("CSV", &["csv"])];

pub(super) fn register(table: &mut ServiceTable) {
    table.add("export.csv", export_csv);
}

fn export_csv(ctx: &JobCtx, input: Value) -> Result<Value, AppError> {
    let request = parse_csv_request(input)?;
    let default_name = request.default_name.clone();
    let (csv, rows) = ctx.with_core(move |w| -> AppResult<(String, usize)> {
        let prefs = w.core().dispatch("prefs.get", json!({}), Actor::User)?;
        let decimal = prefs["formats"]["decimal"].as_str().unwrap_or(".").to_owned();
        transactions_csv(w.core().db()?, &request.filter, &decimal, &request.labels)
    })??;
    let Some(file) = ctx.desktop().save_file("Export transactions", &default_name, &FILTER) else {
        return Ok(json!({ "file": null, "rows": rows }));
    };
    std::fs::write(&file, csv).map_err(|_| AppError::failed())?;
    Ok(json!({ "file": super::transfer::json_string(&file), "rows": rows }))
}
