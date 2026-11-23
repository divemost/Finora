//! `Core`: the state the operations run against, and `dispatch`, the one entry point (`dispatch` in src/main/ipc.ts and
//! `runOp` in src/core/ops.ts).
use crate::clock::{Clock, Rng};
use crate::error::{AppError, AppResult};
use crate::import::ImportState;
use crate::numbers;
use crate::ops;
use crate::prefs::PrefsFile;
use crate::recurring::RecurringSummary;
use crate::table::{OPS, PUBLIC_OPS};
use kb_db::Store;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;

/// Who asks: the person, the assistant (in-app or MCP), or Kasboek itself. Stored in the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Actor {
    User,
    Assistant,
    System,
}

impl Actor {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
        }
    }
}

/// What an operation hands back to `dispatch`: its result and the parsed input, which the audit log keeps.
pub struct Done {
    pub data: Value,
    pub audit: Value,
}

pub struct Core<S: Store> {
    store: Option<S>,
    unlocked: bool,
    pub(crate) clock: Box<dyn Clock>,
    /// For the operations that need ids of their own (the key of a transfer pair).
    pub(crate) rng: Box<dyn Rng>,
    pub(crate) prefs: RefCell<PrefsFile>,
    /// The last recurring-payments scan: `(day and change count it was made for, result)`.
    pub(crate) recurring_cache: RefCell<Option<(String, RecurringSummary)>>,
    /// The import that is open (CSV or XML file read, nothing written yet). Never outlives the login.
    pub(crate) import: RefCell<ImportState>,
    /// Who asked for the operation that is running (`dispatch` sets it; the import operations treat the assistant differently).
    actor: Cell<Actor>,
}

pub struct CoreConfig {
    /// Where `prefs.json` is (None: no file; reading gives the defaults and writing fails).
    pub prefs_file: Option<PathBuf>,
    /// The system's preferred languages, for the first start (`app.getPreferredSystemLanguages()`).
    pub system_languages: Vec<String>,
}

impl<S: Store> Core<S> {
    /// A core over an open database, unlocked.
    pub fn new(store: Option<S>, clock: Box<dyn Clock>, rng: Box<dyn Rng>, config: CoreConfig) -> Self {
        Self {
            unlocked: store.is_some(),
            store,
            clock,
            rng,
            prefs: RefCell::new(PrefsFile::new(config.prefs_file, config.system_languages)),
            recurring_cache: RefCell::new(None),
            import: RefCell::new(ImportState::default()),
            actor: Cell::new(Actor::User),
        }
    }

    /// Who asked for the operation that is running.
    pub(crate) fn actor(&self) -> Actor {
        self.actor.get()
    }

    /// Forgets the open import (`clearImportSessions`): its rows never outlive the login.
    pub fn clear_import(&self) {
        *self.import.borrow_mut() = ImportState::default();
    }

    pub fn is_unlocked(&self) -> bool {
        self.unlocked
    }

    /// Lock or unlock without touching the database handle (the session owns that in the app).
    pub fn set_unlocked(&mut self, unlocked: bool) {
        if !unlocked {
            self.clear_import();
        }
        self.unlocked = unlocked;
    }

    pub fn set_store(&mut self, store: Option<S>) {
        self.store = store;
        self.recurring_cache = RefCell::new(None);
        self.clear_import();
    }

    /// The database, or `auth.locked` when there is none (`session.db()`).
    pub fn db(&self) -> AppResult<&S> {
        self.store.as_ref().ok_or_else(AppError::locked)
    }

    pub fn today(&self) -> String {
        self.clock.local_today()
    }

    /// `runOp`: the operation as the table has it, for whoever asks. The scenarios of the parity suite use it, as the TypeScript
    /// tests use `runOp`, which does not look at who may ask.
    pub fn dispatch(&self, op: &str, input: Value, actor: Actor) -> Result<Value, AppError> {
        dispatch(self, op, input, actor)
    }

    /// `dispatch` of src/main/ipc.ts, the entry point of the app: first the guards for who asks. The assistant only gets the
    /// operations the table offers it (`assistant: true`; a tool list that leaves one out is not the only thing that keeps it
    /// away), and while the assistant is switched off everything that needs it is refused, so a page that ignores the setting
    /// still can't reach a provider.
    pub fn dispatch_checked(&self, op: &str, input: Value, actor: Actor) -> Result<Value, AppError> {
        if locked_refusal(op, self.is_unlocked()).is_none() {
            if let Some(&(name, _, offered)) = OPS.iter().find(|(n, _, _)| *n == op) {
                if actor == Actor::Assistant && !offered {
                    return Err(AppError::new("op.denied", "This operation is not available to the assistant."));
                }
                if self.is_unlocked() && needs_assistant(name, actor, &input) && !assistant_enabled(self) {
                    return Err(AppError::new("assistant.disabled", "The assistant is turned off. Turn it on in Settings → Assistant."));
                }
            }
        }
        dispatch(self, op, input, actor)
    }

    /// `assistantRefusal` of src/main/assistant-guard.ts for the operations the service answers itself (they do not pass
    /// `dispatch_checked`): `assistant.disabled` while the assistant is switched off and `op` needs it, else `None`.
    pub fn assistant_refusal(&self, op: &str, actor: Actor, input: &Value) -> Option<AppError> {
        (needs_assistant(op, actor, input) && !assistant_enabled(self))
            .then(|| AppError::new("assistant.disabled", "The assistant is turned off. Turn it on in Settings → Assistant."))
    }
}

/// The refusal for an operation that needs a login, or `None` when it may run: only the login operations work while locked.
pub fn locked_refusal(op: &str, unlocked: bool) -> Option<AppError> {
    (!unlocked && !PUBLIC_OPS.contains(&op)).then(AppError::locked)
}

/// Operations that only exist for the assistant and everything that sends text to an AI provider (`ASSISTANT_OPS` in
/// src/main/assistant-guard.ts). While the assistant is switched off each of them is refused, whoever asks.
const ASSISTANT_OPS: &[&str] = &[
    "assistant.status",
    "assistant.setKey",
    "assistant.models",
    "assistant.clearKey",
    "assistant.addProvider",
    "assistant.renameProvider",
    "assistant.removeProvider",
    "assistant.configure",
    "assistant.send",
    "assistant.confirm",
    "assistant.stop",
    "assistant.reset",
    "import.assist",
    "import.assistPreview",
    "import.assistStatus",
    "import.assistCancel",
    "import.pdfAssistPreview",
    "import.pdfAssist",
    "insights.preview",
    "insights.run",
    "insights.cancel",
    "insights.status",
    "memory.list",
    "memory.remember",
    "memory.add",
    "memory.update",
    "memory.forget",
    "memory.forgetAll",
    "memory.setEnabled",
];

/// Whether the operation needs the assistant to be switched on (`assistantRefusal`, but for the asker: `summary.review` is
/// open to the assistant itself, which reaches it over MCP, and is only refused for the app's own pages). `assistant.configure`
/// stays reachable for a patch that holds nothing but `mcpEnabled`.
fn needs_assistant(op: &str, actor: Actor, input: &Value) -> bool {
    if op == "summary.review" {
        return actor != Actor::Assistant;
    }
    if !ASSISTANT_OPS.contains(&op) {
        return false;
    }
    let mcp_only = op == "assistant.configure" && input.as_object().is_some_and(|m| !m.is_empty() && m.keys().all(|k| k == "mcpEnabled"));
    !mcp_only
}

/// `assistantEnabled` as JavaScript reads it (on unless the setting says otherwise; unreadable counts as off).
fn assistant_enabled<S: Store>(core: &Core<S>) -> bool {
    let Ok(settings) = core.db().and_then(crate::settings::get_settings) else { return false };
    match settings.get("assistantEnabled") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// Never store secrets in the audit log.
fn redacted(op: &str) -> bool {
    ["auth.", "transfer.", "backup.", "prefs.", "insights.", "sync."].iter().any(|p| op.starts_with(p))
}

/// Runs an operation: refuses it while locked (unless it is a login operation), validates the input, runs it and records
/// changes in the audit log. Operations of the contract that are not ported yet answer `op.not_ported`.
pub fn dispatch<S: Store>(core: &Core<S>, op: &str, input: Value, actor: Actor) -> Result<Value, AppError> {
    if let Some(refusal) = locked_refusal(op, core.is_unlocked()) {
        return Err(refusal);
    }
    let Some(&(name, mutates, _)) = OPS.iter().find(|(n, _, _)| *n == op) else {
        return Err(AppError::new("op.unknown", format!("Unknown operation: {op}")));
    };
    let Some(handler) = ops::handler::<S>(name) else {
        return Err(AppError::new("op.not_ported", format!("The operation {name} is not ported to the native app yet.")));
    };
    core.actor.set(actor);
    let Done { mut data, mut audit } = handler(core, input)?;
    if mutates {
        let details = if redacted(name) {
            "{}".to_owned()
        } else {
            numbers::normalize(&mut audit);
            audit.to_string()
        };
        match core.db().and_then(|db| Ok(db.audit_insert(actor.as_str(), name, &details)?)) {
            Ok(()) => {}
            // Locked (e.g. right after "erase"): nothing to log into.
            Err(e) if e.code == "auth.locked" => {}
            Err(_) => return Err(AppError::failed()),
        }
    }
    numbers::normalize(&mut data);
    Ok(data)
}
