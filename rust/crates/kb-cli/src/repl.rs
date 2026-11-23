//! `kb-cli service-repl <dataDir>`: one long-lived service on its own data folder, driven line by line (the mixed-fleet sync test
//! of `rust/parity/sync.spec.ts` needs a Rust computer that lives between the steps of a TypeScript one). It reads one JSON command per
//! line from stdin and prints one JSON answer per line: `{"op", "input"?}` runs an operation as the person and answers
//! `{"ok":true,"data"}` or `{"ok":false,"error"}`. Harness commands: `@clock {"ms"}` moves the clock, `@dialogs [path|null, ...]`
//! queues the answers of the file and folder dialogs, `@dump` prints every table (columns and rows). The network is the real client:
//! only for a WebDAV server on this computer. The account has the invented password of the scenarios.
use crate::commands::CliError;
use kb_db::{Cell, Store};
use kb_service::{block_on, AppService, CoreService, Desktop, Filter, UreqHttp};
use kb_session::time::ManualClock;
use serde_json::{json, Map, Value};
use std::collections::VecDeque;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Answers every dialog from a shared queue (`None` cancels).
#[derive(Default)]
struct QueueDesktop(Mutex<VecDeque<Option<PathBuf>>>);

impl QueueDesktop {
    fn next(&self) -> Option<PathBuf> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).pop_front().flatten()
    }
}

impl Desktop for QueueDesktop {
    fn save_file(&self, _title: &str, _default_name: &str, _filters: &[Filter<'_>]) -> Option<PathBuf> {
        self.next()
    }
    fn open_file(&self, _title: &str, _filters: &[Filter<'_>]) -> Option<PathBuf> {
        self.next()
    }
    fn pick_folder(&self, _title: &str) -> Option<PathBuf> {
        self.next()
    }
    fn open_path(&self, _path: &Path) -> bool {
        false
    }
    fn open_url(&self, _url: &str) -> bool {
        false
    }
}

fn cell_json(cell: &Cell) -> Value {
    match cell {
        Cell::Null => Value::Null,
        Cell::Int(i) => json!(i),
        Cell::Real(r) => kb_core::numbers::js_number(*r),
        Cell::Text(t) => json!(t),
        Cell::Blob(b) => json!(hex::encode(b)),
    }
}

pub fn run(dir: &str) -> Result<String, CliError> {
    let clock = Arc::new(ManualClock::new(1_794_650_400_000));
    let desktop = Arc::new(QueueDesktop::default());
    let service = CoreService::scenario_with_clock(PathBuf::from(dir), clock.clone(), desktop.clone(), Arc::new(UreqHttp::new()))?;
    let mut out = std::io::stdout();
    for line in std::io::stdin().lock().lines() {
        let command: Value = serde_json::from_str(&line?)?;
        let op = command["op"].as_str().unwrap_or_default();
        let input = command.get("input").cloned().unwrap_or(Value::Null);
        let answer: Result<Value, kb_core::AppError> = match op {
            "@clock" => {
                clock.set(input["ms"].as_i64().unwrap_or(0));
                Ok(Value::Null)
            }
            "@dialogs" => {
                let paths = input.as_array().into_iter().flatten().map(|v| v.as_str().map(PathBuf::from));
                desktop.0.lock().unwrap_or_else(|e| e.into_inner()).extend(paths);
                Ok(Value::Null)
            }
            "@dump" => service
                .with_core(|w| {
                    let mut tables = Map::new();
                    for t in w.core().db()?.dump_tables()? {
                        let rows: Vec<Value> = t.rows.iter().map(|r| Value::Array(r.iter().map(cell_json).collect())).collect();
                        tables.insert(t.name, json!({ "columns": t.columns, "rows": rows }));
                    }
                    Ok::<_, kb_core::AppError>(Value::Object(tables))
                })
                .and_then(|r| r),
            _ => block_on(service.invoke(op, input)),
        };
        let line = match answer {
            Ok(data) => json!({ "ok": true, "data": data }),
            Err(e) => json!({ "ok": false, "error": e.to_json() }),
        };
        writeln!(out, "{line}")?;
        out.flush()?;
    }
    Ok(String::new())
}
