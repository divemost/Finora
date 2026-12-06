//! Job threads: how service operations (dialogs, files, network, child processes; `ops/`) run. They never run on the database
//! worker, which would freeze every other operation while a dialog is open or a PDF is read. Each call gets its own thread and
//! a [`JobCtx`]; the context hands closures to the worker when the operation needs the database ([`JobCtx::with_core`]),
//! carries the [`Cancel`] flag that the lock sets (`cancelRunningJobs` in the TypeScript app), and the desktop and the
//! network of the app.
use crate::backup_scheduler::BackupScheduler;
use crate::core_service::Worker;
use crate::desktop::Desktop;
use crate::http::Http;
use crate::ops::{PdfReader, UpdateState};
use crate::prefs_store::PrefsStore;
use crate::{AppError, AppEvent, Listeners};
use kb_assistant::chat::Chat;
use kb_mcp::McpSetup;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};

/// A flag that a running job looks at now and then. Cloning shares the flag.
#[derive(Clone, Debug, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Whether both are the same flag (a clone of each other).
    pub(crate) fn is_same(&self, other: &Cancel) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    /// `Err(job.cancelled)` once cancelled, for `?` between the steps of a job.
    pub fn check(&self) -> Result<(), AppError> {
        if self.is_cancelled() {
            Err(AppError::new("job.cancelled", "The job was cancelled."))
        } else {
            Ok(())
        }
    }
}

/// A service operation: runs on a job thread, with the context of the call and the operation's input.
pub type ServiceHandler = fn(&JobCtx, Value) -> Result<Value, AppError>;

/// The service operations by name. `ops::table()` fills it from the area files; a test may add its own.
#[derive(Clone, Default)]
pub struct ServiceTable {
    ops: Vec<(&'static str, ServiceHandler)>,
}

impl ServiceTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds an operation. A name twice is a programming error (two areas claiming one operation).
    pub fn add(&mut self, name: &'static str, handler: ServiceHandler) -> &mut Self {
        assert!(self.get(name).is_none(), "service operation {name} is registered twice");
        self.ops.push((name, handler));
        self
    }

    pub fn get(&self, name: &str) -> Option<ServiceHandler> {
        self.ops.iter().find(|(n, _)| *n == name).map(|(_, h)| *h)
    }

    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.ops.iter().map(|(n, _)| *n)
    }
}

/// Work for the database worker.
pub(crate) type CoreJob = Box<dyn FnOnce(&mut Worker) + Send>;

/// The running jobs, so that the lock can cancel them all.
#[derive(Default)]
pub(crate) struct Jobs {
    next: AtomicU64,
    running: Mutex<Vec<(u64, Cancel)>>,
}

impl Jobs {
    /// Registers a job; it stays registered until the guard is dropped. Register before looking at the lock state, so a lock in
    /// between cancels the job.
    pub(crate) fn start(self: &Arc<Self>) -> (JobGuard, Cancel) {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let cancel = Cancel::new();
        self.running.lock().unwrap_or_else(|e| e.into_inner()).push((id, cancel.clone()));
        (JobGuard { jobs: self.clone(), id }, cancel)
    }

    pub(crate) fn cancel_all(&self) {
        for (_, cancel) in self.running.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            cancel.cancel();
        }
    }

    /// Cancels every job but `keep` (the one that replaces the database and must go on).
    pub(crate) fn cancel_all_except(&self, keep: &Cancel) {
        for (_, cancel) in self.running.lock().unwrap_or_else(|e| e.into_inner()).iter() {
            if !cancel.is_same(keep) {
                cancel.cancel();
            }
        }
    }
}

pub(crate) struct JobGuard {
    jobs: Arc<Jobs>,
    id: u64,
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        self.jobs.running.lock().unwrap_or_else(|e| e.into_inner()).retain(|(id, _)| *id != self.id);
    }
}

/// What a service operation can use. One per call.
pub struct JobCtx {
    cancel: Cancel,
    desktop: Arc<dyn Desktop>,
    http: Arc<dyn Http>,
    listeners: Arc<Listeners>,
    /// Queues work on the database worker; `false` when the worker has ended.
    submit: Arc<dyn Fn(CoreJob) -> bool + Send + Sync>,
    backups: BackupScheduler,
    pdf: Arc<PdfReader>,
    mcp: Option<Arc<McpSetup>>,
    update: Option<Arc<UpdateState>>,
    /// The assistant's conversation, one per service (`assistant.*`).
    chat: Arc<Chat>,
    /// The running jobs, for work that outlives the call that started it ([`JobCtx::spawn_background`]).
    jobs: Option<Arc<Jobs>>,
    /// `prefs.json` of the service, for the keys that operations of Finora's own write (`movedAt`).
    prefs: Option<Arc<PrefsStore>>,
    /// The data folder of an installed Kasboek, when this computer has a place for one (`transfer.move*`).
    legacy_dir: Option<PathBuf>,
}

impl JobCtx {
    pub(crate) fn new(
        cancel: Cancel,
        desktop: Arc<dyn Desktop>,
        http: Arc<dyn Http>,
        listeners: Arc<Listeners>,
        submit: Arc<dyn Fn(CoreJob) -> bool + Send + Sync>,
        backups: BackupScheduler,
    ) -> Self {
        Self {
            cancel,
            desktop,
            http,
            listeners,
            submit,
            backups,
            pdf: Arc::new(PdfReader::default()),
            mcp: None,
            update: None,
            chat: Arc::new(Chat::new()),
            jobs: None,
            prefs: None,
            legacy_dir: None,
        }
    }

    /// The service's PDF reader (its one read at a time and the program that reads), for `import.analyzePdf`.
    pub(crate) fn with_pdf(mut self, pdf: Arc<PdfReader>) -> Self {
        self.pdf = pdf;
        self
    }

    /// The MCP setup of the service (Claude Desktop and Claude Code on this computer), for `mcp.*` operations.
    pub(crate) fn with_mcp(mut self, mcp: Arc<McpSetup>) -> Self {
        self.mcp = Some(mcp);
        self
    }

    /// The state of the updater (what the last check found, the download), for `update.*` operations.
    pub(crate) fn with_update(mut self, update: Arc<UpdateState>) -> Self {
        self.update = Some(update);
        self
    }

    /// The conversation of the in-app assistant.
    pub(crate) fn with_chat(mut self, chat: Arc<Chat>) -> Self {
        self.chat = chat;
        self
    }

    /// The registry of running jobs, so that [`JobCtx::spawn_background`] can register the work it starts.
    pub(crate) fn with_jobs(mut self, jobs: Arc<Jobs>) -> Self {
        self.jobs = Some(jobs);
        self
    }

    /// The preferences file of the service.
    pub(crate) fn with_prefs(mut self, prefs: Arc<PrefsStore>) -> Self {
        self.prefs = Some(prefs);
        self
    }

    /// Where Kasboek keeps its data on this computer, for `transfer.move*`.
    pub(crate) fn with_legacy(mut self, legacy_dir: Option<PathBuf>) -> Self {
        self.legacy_dir = legacy_dir;
        self
    }

    /// The preferences of the service; `op.failed` for a context that has none (the automatic backups).
    pub(crate) fn prefs(&self) -> Result<&PrefsStore, AppError> {
        self.prefs.as_deref().ok_or_else(AppError::failed)
    }

    /// The data folder of Kasboek, when there is a place where it would be.
    pub(crate) fn legacy_dir(&self) -> Option<&Path> {
        self.legacy_dir.as_deref()
    }

    pub(crate) fn chat(&self) -> &Arc<Chat> {
        &self.chat
    }

    /// Starts work that goes on after this call has answered (the assistant's turn): on a thread of its own, as a job of its own
    /// that the lock cancels. `work` gets that job's context. `op.failed` when there is no registry or no thread.
    pub(crate) fn spawn_background(&self, name: &str, work: impl FnOnce(&JobCtx) + Send + 'static) -> Result<(), AppError> {
        let jobs = self.jobs.as_ref().ok_or_else(AppError::failed)?;
        let (guard, cancel) = jobs.start();
        let ctx = JobCtx {
            cancel,
            desktop: self.desktop.clone(),
            http: self.http.clone(),
            listeners: self.listeners.clone(),
            submit: self.submit.clone(),
            backups: self.backups.clone(),
            pdf: self.pdf.clone(),
            mcp: self.mcp.clone(),
            update: self.update.clone(),
            chat: self.chat.clone(),
            jobs: self.jobs.clone(),
            prefs: self.prefs.clone(),
            legacy_dir: self.legacy_dir.clone(),
        };
        std::thread::Builder::new()
            .name(format!("kb-job {name}"))
            .spawn(move || {
                let _guard = guard;
                work(&ctx);
            })
            .map(|_| ())
            .map_err(|_| AppError::failed())
    }

    /// Runs `f` on the database worker (which owns the session and the core) and waits for its answer. Keep `f` short: the
    /// worker serves nothing else meanwhile. Gives up with `job.cancelled` once the job is cancelled, and with `op.failed`
    /// when the worker has ended.
    pub fn with_core<R: Send + 'static>(&self, f: impl FnOnce(&mut Worker) -> R + Send + 'static) -> Result<R, AppError> {
        self.cancel.check()?;
        let (reply, answer) = channel();
        let job: CoreJob = Box::new(move |worker| {
            let _ = reply.send(f(worker));
        });
        if !(self.submit)(job) {
            return Err(AppError::failed());
        }
        // A job the ended worker dropped unrun closes the channel.
        answer.recv().map_err(|_| AppError::failed())
    }

    /// Tells the listeners (the screens) something happened, from this thread.
    pub fn emit(&self, event: AppEvent) {
        self.listeners.emit(event);
    }

    /// Set when the lock (or the person) cancelled this job: look at it between steps and pass it to the network calls.
    pub fn cancel(&self) -> &Cancel {
        &self.cancel
    }

    pub fn desktop(&self) -> &dyn Desktop {
        &*self.desktop
    }

    pub fn http(&self) -> &dyn Http {
        &*self.http
    }

    /// The MCP setup; `op.failed` for a context that has none (the automatic backups).
    pub(crate) fn mcp(&self) -> Result<&McpSetup, AppError> {
        self.mcp.as_deref().ok_or_else(AppError::failed)
    }

    /// The updater's state; `op.failed` for a context that has none (the automatic backups).
    pub(crate) fn update(&self) -> Result<&UpdateState, AppError> {
        self.update.as_deref().ok_or_else(AppError::failed)
    }

    pub(crate) fn pdf(&self) -> &Arc<PdfReader> {
        &self.pdf
    }

    /// The automatic backups (the scheduler of `backup_scheduler.rs`).
    pub(crate) fn backups(&self) -> &BackupScheduler {
        &self.backups
    }
}
