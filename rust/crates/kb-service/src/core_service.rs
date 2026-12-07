//! `CoreService`: the real service. One worker thread owns a `kb-session` `Session` (account, unlock, lock, throttle,
//! 2FA) and a `kb-core` `Core` (all other operations) on the data folder; requests travel to it over a channel (the
//! "one DB worker" of the plan). The dispatch rules are those of `dispatch` in src/main/ipc.ts:
//!
//! - `app.*` and `prefs.*` go ahead of the session (they only need `prefs.json`);
//! - every other operation waits until the account file was read (the worker reads it first, the queue holds the rest);
//! - while locked only the login operations run, everything else answers `auth.locked`;
//! - service operations (`ops/`: dialogs, files, network) are answered first, on a job thread of their own and not on the
//!   worker; they reach the database through `JobCtx::with_core`, and the lock cancels them. Then the `auth.*` operations, then
//!   `kb-core`.
//!
//! The database is opened by the session on unlock (the vault's key), the core gets its own handle to the same file,
//! and both are dropped when the session locks (the session wipes its key material; the core's copy of the key is a
//! `DbKey`, wiped on drop, and only lives while the handle is opened). The idle timer and the lock/suspend events of
//! the system lock the session from the same worker.
use crate::backup_scheduler::{os_zone, BackupScheduler, BackupTiming, Env};
use crate::desktop::{Desktop, NoDesktop};
use crate::http::{Http, NoHttp, UreqHttp};
use crate::jobs::{CoreJob, JobCtx, Jobs, ServiceHandler, ServiceTable};
use crate::ops::{PdfReader, UpdateState};
use crate::prefs_store::PrefsStore;
use crate::sync_scheduler::{Env as SyncEnv, SyncScheduler};
use crate::{AppError, AppEvent, AppService, Listener, Listeners, LoadStep, NoOpLog, OpFuture, OpLog, DEMO_PASSWORD};
use kb_assistant::chat::Chat;
use kb_core::backup_tiers::LocalZone;
use kb_core::{locked_refusal, Actor, Core, CoreConfig, Rng, SeededRng};
use kb_crypto::slot::Argon2Cost;
use kb_db::{DbKey, OpenOptions, SqliteStore, Store, SCHEMA_VERSION};
use kb_mcp::McpSetup;
use kb_session::account::{Attempts, AuthMode};
use kb_session::device::{DeviceAuth, NoDevice};
use kb_session::ops::{register_ops, OpHandler, NATIVE_OPS};
use kb_session::seal::{FileSeal, OsSeal, Unsupported};
use kb_session::session::{Event, Hint, LockReason};
use kb_session::time::{iso, Clock as SessionClock, ManualClock, OsRng, SystemClock as SessionSystemClock};
use kb_session::{Config, Paths, Session};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

type Reply = Sender<Result<Value, AppError>>;

enum Msg {
    Op(Actor, String, Value, Reply),
    /// Work of a job thread that needs the session or the core.
    Core(CoreJob),
    /// The idle timer: check the auto-lock.
    Tick,
    /// The system locked the screen or went to sleep.
    SystemLock,
    /// The service is dropped.
    Stop,
}

/// What the operating system tells about the person being away. The real sources (idle time, screen lock, suspend)
/// are platform code; [`NoOsEvents`] is the stand-in until they exist.
pub trait OsEvents: Send + Sync {
    /// Seconds since the last keyboard or pointer input of the person, if the system can tell.
    fn idle_seconds(&self) -> Option<u64>;
    /// Calls `on_lock` whenever the system locks the screen or goes to sleep. Called once, at start.
    fn on_system_lock(&self, on_lock: Box<dyn Fn() + Send + Sync>);
}

/// No system events: the idle timer counts from the last thing the person did in the app (service calls and
/// [`AppService::activity`]), and nothing reports a lock.
pub struct NoOsEvents;

impl OsEvents for NoOsEvents {
    fn idle_seconds(&self) -> Option<u64> {
        None
    }

    fn on_system_lock(&self, _on_lock: Box<dyn Fn() + Send + Sync>) {}
}

/// Random numbers of the core (transfer pair keys, import session ids) from the operating system.
struct OsRandom;

impl Rng for OsRandom {
    fn next_u64(&self) -> u64 {
        u64::from_le_bytes(kb_crypto::random_bytes::<8>())
    }
}

/// Lets the core read the same (injectable) time as the session.
pub struct ClockAdapter {
    pub clock: Arc<dyn SessionClock>,
    pub utc_offset_minutes: i32,
}

impl kb_core::Clock for ClockAdapter {
    fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    fn utc_offset_minutes(&self) -> i32 {
        self.utc_offset_minutes
    }
}

pub struct CoreOptions {
    pub data_dir: PathBuf,
    /// The seal around account.json. `Unsupported` writes `seal: 'none'` and cannot open `seal: 'os'` files.
    pub seal: Box<dyn OsSeal>,
    pub device: Box<dyn DeviceAuth>,
    pub os_events: Arc<dyn OsEvents>,
    /// Time of the session and the core (tests move it by hand). The system clock when `None`.
    pub clock: Option<Arc<dyn SessionClock>>,
    /// Argon2id cost for new password slots (tests lower it).
    pub cost: Option<Argon2Cost>,
    /// How often the idle timer looks (15 seconds in the app).
    pub tick: Duration,
    /// Minutes the person's clock is ahead of UTC.
    pub utc_offset_minutes: i32,
    /// Dialogs and "open with the system" for the service operations. The app sets its own; none by default.
    pub desktop: Arc<dyn Desktop>,
    /// The network for the service operations: the real client from `native`, none from `new`.
    pub http: Arc<dyn Http>,
    /// The service operations (`ops::table()`); a test may add its own.
    pub service_ops: ServiceTable,
    /// The time zone of the computer, for the names of backup files (the operating system's by default).
    pub backup_zone: Arc<dyn LocalZone>,
    /// The waits of the automatic backups (a test shortens them).
    pub backup_timing: BackupTiming,
    /// The program that reads PDF files when started with `--pdf-reader`: this program's own executable when `None`. Only a
    /// test sets it.
    pub pdf_reader: Option<PathBuf>,
    /// The computer as the MCP setup sees it (config files of Claude Desktop, the `claude` command, the helper program). The
    /// real one from `native`; `new` gives one that stays inside `data_dir` and runs nothing.
    pub mcp: Arc<McpSetup>,
    /// Told about every operation that answers with an error (the app writes its log there); nothing by default.
    pub op_log: Arc<dyn OpLog>,
    /// Where Kasboek keeps its data on this computer. Only `native` looks it up, so that a test never sees a real one.
    pub legacy_dir: Option<PathBuf>,
    /// The version of the program: only the app knows it (this crate's own is not it). It is the version of `app.info`, the
    /// updater, the files the app exports and the problem report.
    pub version: &'static str,
    /// The keys the update check trusts instead of the ones built into the program (`keys.txt`). Only a test sets it.
    pub update_keys: Option<Vec<kb_update::Key>>,
}

impl CoreOptions {
    /// The real thing for `data_dir`: the operating system's seal.
    pub fn native(data_dir: PathBuf) -> Self {
        let mut options = Self::new(data_dir);
        options.seal = kb_oseal::select_os_seal_for(&options.data_dir);
        options.http = Arc::new(UreqHttp::new());
        options.mcp = Arc::new(McpSetup::real(options.data_dir.clone()));
        options.legacy_dir = crate::paths::legacy_dir();
        options
    }

    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            mcp: Arc::new(McpSetup::isolated(data_dir.clone())),
            op_log: Arc::new(NoOpLog),
            version: env!("CARGO_PKG_VERSION"),
            legacy_dir: None,
            update_keys: None,
            data_dir,
            seal: Box::new(Unsupported),
            device: Box::new(NoDevice),
            os_events: Arc::new(NoOsEvents),
            clock: None,
            cost: None,
            tick: Duration::from_secs(15),
            utc_offset_minutes: 0,
            desktop: Arc::new(NoDesktop),
            http: Arc::new(NoHttp),
            service_ops: crate::ops::table(),
            backup_zone: os_zone(),
            backup_timing: BackupTiming::default(),
            pdf_reader: None,
        }
    }
}

pub struct CoreService {
    tx: Mutex<Sender<Msg>>,
    listeners: Arc<Listeners>,
    prefs: Arc<PrefsStore>,
    data_dir: PathBuf,
    last_activity: Arc<Mutex<Instant>>,
    services: ServiceTable,
    jobs: Arc<Jobs>,
    chat: Arc<Chat>,
    backups: BackupScheduler,
    syncs: SyncScheduler,
    pdf: Arc<PdfReader>,
    update: Arc<UpdateState>,
    version: &'static str,
    desktop: Arc<dyn Desktop>,
    http: Arc<dyn Http>,
    mcp: Arc<McpSetup>,
    op_log: Arc<dyn OpLog>,
    legacy_dir: Option<PathBuf>,
    worker: Mutex<Option<JoinHandle<()>>>,
    // Dropping this stops the idle timer thread (`shutdown` drops it too).
    ticker: Mutex<Option<Sender<()>>>,
    // Keeps the folder of `temporary` alive; it is deleted after the worker has closed the database.
    _temp: Option<tempfile::TempDir>,
}

/// 2026-11-14T10:00:00Z, the day of the invented household.
const NOW_MS: i64 = 1_794_650_400_000;

/// `nl_BE.UTF-8` -> `nl-BE`: the system's preferred languages, for the first start.
pub(crate) fn system_languages() -> Vec<String> {
    let lang =
        ["LC_ALL", "LC_MESSAGES", "LANG"].iter().find_map(|v| std::env::var(v).ok().filter(|l| !l.is_empty() && l != "C" && l != "POSIX"));
    lang.map(|l| vec![l.split(['.', '@']).next().unwrap_or("en").replace('_', "-")]).unwrap_or_default()
}

fn hint_from(prefs: &PrefsStore) -> Option<Hint> {
    let last = prefs.raw().remove("lastAuth")?;
    let mode = match last["mode"].as_str()? {
        "password" => AuthMode::Password,
        "device" => AuthMode::Device,
        _ => return None,
    };
    Some(Hint {
        mode,
        two_factor: last["twoFactor"].as_bool().unwrap_or(false),
        remembered_until: last["rememberedUntil"].as_str().map(str::to_owned),
        attempts: Attempts {
            failed: last["attempts"]["failed"].as_u64().unwrap_or(0),
            last_failed_at: last["attempts"]["lastFailedAt"].as_str().map(str::to_owned),
        },
        backup_password: last["backupPassword"].as_bool().unwrap_or(false),
    })
}

impl CoreService {
    pub fn open(options: CoreOptions) -> Result<Self, AppError> {
        Self::start(options, Box::new(OsRandom), None)
    }

    fn start(options: CoreOptions, rng: Box<dyn Rng>, temp: Option<tempfile::TempDir>) -> Result<Self, AppError> {
        let CoreOptions {
            data_dir,
            seal,
            device,
            os_events,
            clock,
            cost,
            tick,
            utc_offset_minutes,
            desktop,
            http,
            service_ops,
            backup_zone,
            backup_timing,
            pdf_reader,
            mcp,
            op_log,
            legacy_dir,
            version,
            update_keys,
        } = options;
        crate::paths::create_private_dir(&data_dir).map_err(|_| AppError::failed())?;
        let listeners = Arc::new(Listeners::default());
        let prefs = Arc::new(PrefsStore::new(data_dir.join("prefs.json"), system_languages(), utc_offset_minutes));
        let hint = hint_from(&prefs);
        let attempts = hint.as_ref().map(|h| h.attempts.clone()).unwrap_or(Attempts { failed: 0, last_failed_at: None });
        let session_clock: Arc<dyn SessionClock> = clock.unwrap_or_else(|| Arc::new(SessionSystemClock));
        let mut config = Config::new(Paths::in_dir(&data_dir), Box::new(session_clock.clone()), Box::new(OsRng), seal, device);
        if let Some(cost) = cost {
            config.cost = cost;
        }
        let (tx, rx) = channel::<Msg>();
        let (stop_tx, stop_rx) = channel::<()>();
        let activity = Arc::new(Mutex::new(Instant::now()));
        let jobs = Arc::new(Jobs::default());
        let chat = Arc::new(Chat::new());
        let backups = {
            let tx = Mutex::new(tx.clone());
            let submit = move |job: CoreJob| tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Core(job)).is_ok();
            BackupScheduler::new(Env {
                jobs: jobs.clone(),
                desktop: desktop.clone(),
                http: http.clone(),
                listeners: listeners.clone(),
                submit: Arc::new(submit),
                zone: backup_zone,
                timing: backup_timing,
            })
        };
        let syncs = {
            let tx = Mutex::new(tx.clone());
            let submit = move |job: CoreJob| tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Core(job)).is_ok();
            SyncScheduler::new(SyncEnv {
                jobs: jobs.clone(),
                desktop: desktop.clone(),
                http: http.clone(),
                listeners: listeners.clone(),
                submit: Arc::new(submit),
                backups: backups.clone(),
            })
        };
        let worker = {
            let (listeners, prefs, data_dir) = (listeners.clone(), prefs.clone(), data_dir.clone());
            let (activity, os_events, jobs, backups, syncs, chat) =
                (activity.clone(), os_events.clone(), jobs.clone(), backups.clone(), syncs.clone(), chat.clone());
            let clock = session_clock.clone();
            std::thread::Builder::new()
                .name("kb-service".into())
                .spawn(move || {
                    let mut session = Session::<SqliteStore>::new(config);
                    let sink = listeners.clone();
                    session.set_event_sink(move |event| {
                        sink.emit(match event {
                            Event::Locked(reason) => AppEvent::Locked { reason: reason.as_str().into() },
                            Event::Refresh => AppEvent::AuthRefresh,
                        })
                    });
                    session.set_qr_renderer(qr_svg);
                    session.init(hint);
                    let core = Core::new(
                        None,
                        Box::new(ClockAdapter { clock: session_clock, utc_offset_minutes }),
                        rng,
                        CoreConfig { prefs_file: Some(data_dir.join("prefs.json")), system_languages: system_languages() },
                    );
                    let auth = register_ops::<SqliteStore>()
                        .into_iter()
                        .filter(|o| o.in_contract || NATIVE_OPS.contains(&o.name))
                        .map(|o| (o.name, (o.mutates, o.handler)))
                        .collect();
                    Worker {
                        session,
                        core,
                        auth,
                        listeners,
                        jobs,
                        chat,
                        backups,
                        syncs,
                        prefs,
                        activity,
                        os_events,
                        clock,
                        attempts,
                        version,
                    }
                    .run(rx);
                })
                .map_err(|_| AppError::failed())?
        };
        // The idle timer and the system's lock events both only send a message; the worker decides.
        {
            let tx = tx.clone();
            std::thread::spawn(move || loop {
                match stop_rx.recv_timeout(tick) {
                    Err(RecvTimeoutError::Timeout) => {
                        if tx.send(Msg::Tick).is_err() {
                            return;
                        }
                    }
                    _ => return,
                }
            });
        }
        {
            let tx = Mutex::new(tx.clone());
            os_events.on_system_lock(Box::new(move || {
                let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::SystemLock);
            }));
        }
        Ok(Self {
            tx: Mutex::new(tx),
            listeners,
            prefs,
            update: Arc::new(UpdateState::new(data_dir.clone(), version, update_keys)),
            version,
            data_dir,
            last_activity: activity,
            services: service_ops,
            jobs,
            chat,
            backups,
            syncs,
            pdf: Arc::new(PdfReader::new(pdf_reader)),
            desktop,
            http,
            mcp,
            op_log,
            legacy_dir,
            worker: Mutex::new(Some(worker)),
            ticker: Mutex::new(Some(stop_tx)),
            _temp: temp,
        })
    }

    /// A service on a fresh database in a temporary folder with one account (password `DEMO_PASSWORD`, no 2FA, a cheap
    /// key derivation) and two accounts of the invented household; unlocked when `unlocked`. For the screenshots, the
    /// `--service core --state ...` flags and tests of the screens.
    pub fn temporary(unlocked: bool) -> Result<Self, AppError> {
        Self::temporary_with_reader(unlocked, None)
    }

    /// `temporary` with the program that reads PDF files (`CoreOptions::pdf_reader`), for tests of the screens.
    pub fn temporary_with_reader(unlocked: bool, pdf_reader: Option<PathBuf>) -> Result<Self, AppError> {
        let dir = tempfile::tempdir().map_err(|_| AppError::failed())?;
        let mut options = CoreOptions::new(dir.path().to_path_buf());
        options.pdf_reader = pdf_reader;
        options.seal = Box::new(FileSeal::new([7; 32]));
        options.clock = Some(Arc::new(ManualClock::new(NOW_MS)));
        options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
        let service = Self::start(options, Box::new(SeededRng::new(1)), Some(dir))?;
        let call = |op: &str, input: Value| crate::block_on(service.invoke(op, input));
        call("auth.setup", json!({ "mode": "password", "password": DEMO_PASSWORD }))?;
        call(
            "accounts.create",
            json!({ "name": "Everyday account", "kind": "current", "bank": "Example Bank", "iban": "BE68 5390 0754 7034", "currency": "EUR", "openingBalanceCents": 198540 }),
        )?;
        call(
            "accounts.create",
            json!({ "name": "Savings", "kind": "savings", "bank": "Example Bank", "iban": "BE71 0961 2345 6769", "currency": "EUR", "openingBalanceCents": 1353970 }),
        )?;
        if !unlocked {
            call("auth.lock", json!({}))?;
        }
        Ok(service)
    }

    /// A service for the scenario harness (`kb-cli scenario` with `"service": true`): `data_dir` holds one account (password
    /// `DEMO_PASSWORD`, no 2FA, a cheap key derivation) and the service is unlocked, on a clock that stands still at `clock_ms`,
    /// with a seeded random source and the given desktop and network.
    pub fn scenario(data_dir: PathBuf, clock_ms: i64, desktop: Arc<dyn Desktop>, http: Arc<dyn Http>) -> Result<Self, AppError> {
        Self::scenario_with_clock(data_dir, Arc::new(ManualClock::new(clock_ms)), desktop, http)
    }

    /// `scenario` on a clock the caller moves (the `@clock` step of the harness).
    pub fn scenario_with_clock(
        data_dir: PathBuf,
        clock: Arc<ManualClock>,
        desktop: Arc<dyn Desktop>,
        http: Arc<dyn Http>,
    ) -> Result<Self, AppError> {
        let mcp = Arc::new(McpSetup::isolated(data_dir.clone()));
        Self::scenario_with_mcp(data_dir, clock, desktop, http, mcp, os_zone(), None)
    }

    /// `scenario` that trusts these keys for update manifests instead of the built-in ones (for tests of the update check).
    pub fn scenario_with_update_keys(
        data_dir: PathBuf,
        clock_ms: i64,
        desktop: Arc<dyn Desktop>,
        http: Arc<dyn Http>,
        update_keys: Option<Vec<kb_update::Key>>,
    ) -> Result<Self, AppError> {
        let mcp = Arc::new(McpSetup::isolated(data_dir.clone()));
        Self::scenario_with_mcp(data_dir, Arc::new(ManualClock::new(clock_ms)), desktop, http, mcp, os_zone(), update_keys)
    }

    /// `scenario_with_clock` on the given computer for the MCP setup (the `exec` key of the harness) and the given time zone
    /// for the names of backup files. `update_keys` replaces the keys the update check trusts (see `CoreOptions::update_keys`).
    pub fn scenario_with_mcp(
        data_dir: PathBuf,
        clock: Arc<ManualClock>,
        desktop: Arc<dyn Desktop>,
        http: Arc<dyn Http>,
        mcp: Arc<McpSetup>,
        zone: Arc<dyn LocalZone>,
        update_keys: Option<Vec<kb_update::Key>>,
    ) -> Result<Self, AppError> {
        let mut options = CoreOptions::new(data_dir);
        options.update_keys = update_keys;
        options.mcp = mcp;
        options.backup_zone = zone;
        options.seal = Box::new(FileSeal::new([7; 32]));
        options.clock = Some(clock);
        options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
        options.tick = Duration::from_secs(3600);
        options.desktop = desktop;
        options.http = http;
        let service = Self::start(options, Box::new(SeededRng::new(1)), None)?;
        crate::block_on(service.invoke("auth.setup", json!({ "mode": "password", "password": DEMO_PASSWORD })))?;
        Ok(service)
    }

    /// Runs `f` on the database worker, like `JobCtx::with_core` does for a service operation (for tests and the scenario
    /// harness, which are not jobs). `op.failed` when the worker has ended.
    pub fn with_core<R: Send + 'static>(&self, f: impl FnOnce(&mut Worker) -> R + Send + 'static) -> Result<R, AppError> {
        let (reply, answer) = channel();
        let job: CoreJob = Box::new(move |worker| {
            let _ = reply.send(f(worker));
        });
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Core(job)).map_err(|_| AppError::failed())?;
        answer.recv().map_err(|_| AppError::failed())
    }

    pub fn data_dir(&self) -> &std::path::Path {
        &self.data_dir
    }

    /// Runs a service operation on a job thread and waits for its answer (the caller's thread may block, see `invoke`). The
    /// job is registered before the lock state is read, so a lock in between cancels it.
    fn run_service(&self, op: &str, handler: ServiceHandler, input: Value) -> Result<Value, AppError> {
        if !is_background_read(op) {
            self.activity();
        }
        let (guard, cancel) = self.jobs.start();
        let tx = Mutex::new(self.tx.lock().unwrap_or_else(|e| e.into_inner()).clone());
        let submit = move |job: CoreJob| tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Core(job)).is_ok();
        let ctx =
            JobCtx::new(cancel, self.desktop.clone(), self.http.clone(), self.listeners.clone(), Arc::new(submit), self.backups.clone())
                .with_pdf(self.pdf.clone())
                .with_update(self.update.clone())
                .with_chat(self.chat.clone())
                .with_jobs(self.jobs.clone())
                .with_mcp(self.mcp.clone())
                .with_prefs(self.prefs.clone())
                .with_legacy(self.legacy_dir.clone());
        let (reply, answer) = channel();
        let name = op.to_owned();
        let listeners = self.listeners.clone();
        let backups = self.backups.clone();
        let syncs = self.syncs.clone();
        let important = BackupScheduler::is_important(op, &input);
        std::thread::Builder::new()
            .name(format!("kb-job {op}"))
            .spawn(move || {
                let _guard = guard;
                // Finora's own operations of the log and the report work on the error screens too.
                let locked = if crate::ops::is_own(&name) {
                    Ok(None)
                } else {
                    ctx.with_core({
                        let name = name.clone();
                        move |worker| locked_refusal(&name, worker.session.is_unlocked())
                    })
                };
                let result = match locked {
                    Ok(Some(refusal)) => Err(refusal),
                    Ok(None) => handler(&ctx, input),
                    Err(e) => Err(e),
                };
                let mutates = kb_core::table::OPS.iter().any(|(n, m, _)| *n == name && *m);
                // Only while unlocked (and not cancelled): a lock that came meanwhile must not start a backup or tell the screens.
                if result.is_ok() && mutates && ctx.with_core(|w| w.session.is_unlocked()).unwrap_or(false) {
                    backups.data_changed(important);
                    syncs.changed();
                    listeners.emit(AppEvent::DataChanged { actor: "user".into() });
                }
                let _ = reply.send(result);
            })
            .map_err(|_| AppError::failed())?;
        answer.recv().map_err(|_| AppError::failed())?
    }

    fn send(&self, actor: Actor, op: String, input: Value) -> Result<Value, AppError> {
        let (reply, answer) = channel();
        self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Op(actor, op, input, reply)).map_err(|_| AppError::failed())?;
        answer.recv().map_err(|_| AppError::failed())?
    }
}

impl CoreService {
    /// Stops the idle timer, tells the worker to end (it locks the session and closes the database first) and waits for it
    /// at most `timeout`. A worker that is still busy after that (a long key derivation) is left alone: it is never joined
    /// later, so a destructor at process exit has nothing to wait for. `true` when the worker has ended. Safe to call twice.
    fn stop(&self, timeout: Duration) -> bool {
        self.ticker.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(handle) = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take() else { return true };
        let _ = self.tx.lock().unwrap_or_else(|e| e.into_inner()).send(Msg::Stop);
        let deadline = Instant::now() + timeout;
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        // Only a worker that has ended is joined (the join then returns at once); otherwise the handle is dropped (detached).
        let ended = handle.is_finished();
        if ended {
            let _ = handle.join();
            // The backup the worker made on its way out is written by a thread of its own.
            self.backups.wait_for_writes(deadline.saturating_duration_since(Instant::now()));
        }
        ended
    }
}

impl Drop for CoreService {
    fn drop(&mut self) {
        self.stop(Duration::from_secs(5));
    }
}

/// The reads the app makes by itself every few minutes (the new warnings): they are not the person using the app, so they do not
/// keep it from locking when idle.
fn is_background_read(op: &str) -> bool {
    matches!(op, "notices.state" | "alerts.list")
}

impl CoreService {
    /// `invoke` for an asker that is not the person: the assistant (in-app or MCP) or Finora itself. Only the operations of
    /// `kb-core` run for them, and for the assistant only those the table offers it (`assistant: true`); the operations of
    /// the app, the login and the desktop (dialogs, files, network) are the person's alone.
    pub fn invoke_as(&self, actor: Actor, op: &str, input: Value) -> OpFuture<'_> {
        let op = op.to_string();
        Box::pin(async move {
            let result = self.answer(actor, &op, input);
            if let Err(e) = &result {
                self.op_log.failed(&op, e);
            }
            result
        })
    }

    /// The answer to one operation; `invoke_as` logs it when it is an error.
    fn answer(&self, actor: Actor, op: &str, input: Value) -> Result<Value, AppError> {
        if actor != Actor::User && (self.services.get(op).is_some() || self.is_person_only(op)) {
            return Err(AppError::new("op.denied", "This operation is not available to the assistant."));
        }
        // Ahead of the session: the app and preference operations.
        if op.starts_with("app.") || op.starts_with("prefs.") {
            return self.app_or_prefs(op, input);
        }
        if op != "auth.status" && !is_background_read(op) {
            self.activity();
        }
        if let Some(handler) = self.services.get(op) {
            return self.run_service(op, handler, input);
        }
        self.send(actor, op.to_owned(), input)
    }

    /// The operations of the app and the login, which are never offered to anyone but the person.
    fn is_person_only(&self, op: &str) -> bool {
        op.starts_with("app.") || op.starts_with("prefs.") || op.starts_with("auth.")
    }
}

impl AppService for CoreService {
    fn invoke(&self, op: &str, input: Value) -> OpFuture<'_> {
        self.invoke_as(Actor::User, op, input)
    }

    fn subscribe(&self, listener: Listener) {
        self.listeners.add(listener);
    }

    fn activity(&self) {
        *self.last_activity.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    fn cache_pref(&self, key: &str, value: Value) -> bool {
        self.prefs.set_key(key, Some(value));
        true
    }

    fn shutdown(&self, timeout: Duration) -> bool {
        self.stop(timeout)
    }
}

impl CoreService {
    fn app_or_prefs(&self, op: &str, input: Value) -> Result<Value, AppError> {
        match op {
            "app.info" => {
                let entry = self.mcp.server_entry();
                Ok(json!({
                "name": "Finora",
                "version": self.version,
                "commit": "native",
                "platform": std::env::consts::OS,
                "dataDir": self.data_dir.display().to_string(),
                // `graphicsStatus()` of src/main/graphics.ts. The native app always draws with Slint's software renderer, whatever
                // the preference says, so it is never "hardware"; "setting" is the nearest reason of the contract.
                "graphics": { "hardware": false, "reason": "setting" },
                    "mcpCommand": { "command": entry.command, "args": entry.args },
                }))
            }
            "app.ready" | "app.milestone" => Ok(json!({ "ok": true })),
            "app.restart" => {
                kb_core::input::parse_input::<kb_core::input::Empty>(input)?;
                // Answer first; the app gets the event a moment later (`setTimeout(…, 100)` of src/main/ipc.ts).
                let listeners = self.listeners.clone();
                std::thread::Builder::new()
                    .name("kb-restart".into())
                    .spawn(move || {
                        std::thread::sleep(Duration::from_millis(100));
                        listeners.emit(AppEvent::Restart);
                    })
                    .map_err(|_| AppError::failed())?;
                Ok(json!({ "ok": true }))
            }
            _ => self.prefs.dispatch(op, input),
        }
    }
}

/// The thread that owns the session and the core. Service operations reach it through `JobCtx::with_core`.
pub struct Worker {
    session: Session<SqliteStore>,
    core: Core<SqliteStore>,
    auth: HashMap<&'static str, (bool, OpHandler<SqliteStore>)>,
    listeners: Arc<Listeners>,
    /// The running service jobs; the lock cancels them.
    jobs: Arc<Jobs>,
    /// The assistant's conversation: cleared when the app locks.
    chat: Arc<Chat>,
    /// The automatic backups: told about changes, unlocks and locks.
    backups: BackupScheduler,
    /// The sync rounds: told about changes, unlocks and locks.
    syncs: SyncScheduler,
    prefs: Arc<PrefsStore>,
    /// When the person last did something in the app.
    activity: Arc<Mutex<Instant>>,
    os_events: Arc<dyn OsEvents>,
    clock: Arc<dyn SessionClock>,
    /// The wrong tries of the login, kept in `lastAuth` so that the next start can throttle before a sealed account file
    /// is opened (the session does not tell its counter).
    attempts: Attempts,
    version: &'static str,
}

impl Worker {
    /// The version of the program (`CoreOptions::version`).
    pub fn version(&self) -> &'static str {
        self.version
    }

    pub fn core(&self) -> &Core<SqliteStore> {
        &self.core
    }

    pub fn session(&mut self) -> &mut Session<SqliteStore> {
        &mut self.session
    }

    /// The time of the session and the core (a test moves it by hand).
    pub fn now_ms(&self) -> i64 {
        self.clock.now_ms()
    }

    /// For an operation that replaces the database file (an import): cancels every other job, closes the core's handle,
    /// runs `f` with the session (which closes its own handle, moves the file and opens the new one), and opens the core's
    /// handle on whatever the session holds afterwards. Nothing else touches the database meanwhile: this runs on the worker.
    /// `own` is the calling job's flag, which stays set.
    pub fn replace_database<R>(&mut self, own: &crate::Cancel, f: impl FnOnce(&mut Session<SqliteStore>) -> R) -> Result<R, AppError> {
        match self.replace_database_keeping_result(own, f) {
            (result, None) => Ok(result),
            (_, Some(e)) => Err(e),
        }
    }

    /// `replace_database`, but the answer of `f` is kept when the core's own handle could not be opened on the new database
    /// afterwards (the second part): by then `f` may have replaced the data, and the caller must still hear that. The app is
    /// locked in that case.
    pub fn replace_database_keeping_result<R>(
        &mut self,
        own: &crate::Cancel,
        f: impl FnOnce(&mut Session<SqliteStore>) -> R,
    ) -> (R, Option<AppError>) {
        self.jobs.cancel_all_except(own);
        let was_unlocked = self.session.is_unlocked();
        self.close_core();
        let result = f(&mut self.session);
        match self.sync_core() {
            Ok(()) => {
                // `f` failed after it closed the database: the screens must learn that the app is locked now.
                if was_unlocked && !self.session.is_unlocked() {
                    self.listeners.emit(AppEvent::Locked { reason: "user".into() });
                }
                crate::ops::clear_picked(&self.session.paths().data_dir);
                self.settle_new_account();
                (result, None)
            }
            Err(e) => {
                // The database could not be opened a second time: do not stay unlocked half way.
                self.session.lock(LockReason::User, true);
                let _ = self.sync_core();
                if was_unlocked {
                    self.listeners.emit(AppEvent::Locked { reason: "user".into() });
                }
                crate::ops::clear_picked(&self.session.paths().data_dir);
                (result, Some(e))
            }
        }
    }

    fn run(mut self, rx: Receiver<Msg>) {
        while let Ok(msg) = rx.recv() {
            match msg {
                Msg::Stop => break,
                Msg::Op(actor, op, input, reply) => {
                    let answer = self.op(actor, &op, input);
                    let _ = reply.send(answer);
                }
                Msg::Core(job) => job(&mut self),
                Msg::Tick => self.tick(),
                Msg::SystemLock => self.system_lock(),
            }
        }
        // The service is gone (or its channel): no key stays in memory, the database is closed.
        self.backup_before_lock();
        self.session.lock(LockReason::User, true);
        let _ = self.sync_core();
    }

    pub(crate) fn op(&mut self, actor: Actor, op: &str, input: Value) -> Result<Value, AppError> {
        if let Some(refusal) = locked_refusal(op, self.session.is_unlocked()) {
            return Err(refusal);
        }
        let important = BackupScheduler::is_important(op, &input);
        let assistant_off = op == "settings.update" && input.get("assistantEnabled") == Some(&Value::Bool(false));
        let result = match self.auth.get(op).copied() {
            Some(_) if actor != Actor::User => Err(AppError::new("op.denied", "This operation is not available to the assistant.")),
            Some((mutates, handler)) => self.auth_op(op, mutates, handler, input),
            None => self.core.dispatch_checked(op, input, actor),
        };
        // Switching the assistant off stops what it is doing at once and clears the conversation (`stopAssistant` of ipc.ts).
        if assistant_off && result.is_ok() {
            // The jobs of the import and Overview screens stop too, each still telling its screen how it ended.
            self.chat.ai().cancel_all();
            self.chat.reset();
        }
        // `ipc.ts`: pages refresh after an operation that changed something.
        let mutates = kb_core::table::OPS.iter().any(|(n, m, _)| *n == op && *m);
        if result.is_ok() && mutates && !op.starts_with("auth.") {
            self.backups.data_changed(important);
            self.syncs.changed();
            self.listeners.emit(AppEvent::DataChanged { actor: actor.as_str().into() });
        }
        result
    }

    fn progress(&self, step: LoadStep, done: u64, total: u64) {
        self.listeners.emit(AppEvent::LoadProgress { step, done, total });
    }

    fn auth_op(&mut self, op: &str, mutates: bool, handler: OpHandler<SqliteStore>, input: Value) -> Result<Value, AppError> {
        // Operations that end with an open database report the steps of the loading screen. The session opens the file
        // and migrates it in one call, so a migration step is reported as a whole (done 0 of n, then n of n).
        let opens = matches!(op, "auth.setup" | "auth.unlock" | "auth.unlockRecovery");
        let total = u64::from(SCHEMA_VERSION);
        if opens {
            self.progress(LoadStep::Opening, 0, 1);
            self.progress(LoadStep::Migrating, 0, total);
        }
        // The core's own handle to the database goes first: erasing moves the file, and restoring brings one back.
        if matches!(op, "auth.erase" | "auth.restoreErased") {
            self.close_core();
        }
        if matches!(op, "auth.lock" | "auth.erase") {
            self.backup_before_lock();
        }
        let result = handler(&mut self.session, input);
        self.count_attempt(op, &result);
        let synced = self.sync_core();
        let result = match (result, synced) {
            (Ok(value), Ok(())) => Ok(value),
            (Ok(_), Err(e)) => {
                // The database could not be opened a second time: do not stay unlocked half way.
                self.session.lock(LockReason::User, true);
                let _ = self.sync_core();
                Err(e)
            }
            (Err(e), _) => {
                let mut error = AppError::new(&e.code, e.message);
                // A wrong try and the throttle: the Lock screen counts down from the seconds the session reports.
                let seconds = self.session.status().throttle_seconds;
                if opens && seconds > 0 {
                    error.details = Some(json!({ "throttleSeconds": seconds }));
                }
                Err(error)
            }
        };
        if result.is_ok() && matches!(op, "auth.unlock" | "auth.unlockRecovery") {
            self.backups.unlocked();
            self.syncs.unlocked();
        }
        if result.is_ok() && opens {
            self.progress(LoadStep::Opening, 1, 1);
            self.progress(LoadStep::Migrating, total, total);
        }
        self.remember_auth();
        if result.is_ok() && mutates {
            self.listeners.emit(AppEvent::DataChanged { actor: "user".into() });
        }
        result
    }

    fn close_core(&mut self) {
        if self.core.is_unlocked() {
            self.core.set_store(None);
            self.core.set_unlocked(false);
        }
    }

    /// Counts the wrong tries of the login the way the session does (a wrong password, code or recovery key), and
    /// forgets them after a correct one or an erase.
    fn count_attempt<T>(&mut self, op: &str, result: &Result<T, kb_session::SessionError>) {
        let clean = Attempts { failed: 0, last_failed_at: None };
        match (op, result) {
            (
                "auth.unlock"
                | "auth.unlockRecovery"
                | "auth.setBackupPassword"
                | "auth.removeBackupPassword"
                | "auth.newRecoveryKey"
                | "auth.changePassword"
                | "auth.usePasswordless",
                Err(e),
            ) if e.code == "auth.failed" => {
                self.attempts = Attempts { failed: self.attempts.failed + 1, last_failed_at: Some(iso(self.clock.now_ms())) };
            }
            (
                "auth.unlock"
                | "auth.unlockRecovery"
                | "auth.setup"
                | "auth.erase"
                | "auth.setBackupPassword"
                | "auth.removeBackupPassword"
                | "auth.newRecoveryKey"
                | "auth.changePassword"
                | "auth.usePasswordless",
                Ok(_),
            ) => self.attempts = clean,
            _ => {}
        }
    }

    /// Keeps the core's database handle in step with the session: opened with the vault's key after an unlock or
    /// setup, dropped when the session is locked.
    fn sync_core(&mut self) -> Result<(), AppError> {
        let open = self.session.is_unlocked();
        if !open {
            self.close_core();
            // `cancelRunningJobs`: nothing keeps running against a locked app, and the backup timer stops.
            self.jobs.cancel_all();
            // The conversation is held in memory only and ends with the login; so does what the jobs of the import and Overview
            // screens know.
            self.chat.ai().cancel_all();
            self.chat.ai().clear();
            self.chat.reset();
            self.backups.stop();
            self.syncs.stop();
            crate::ops::clear_picked(&self.session.paths().data_dir);
            return Ok(());
        }
        if self.core.is_unlocked() {
            return Ok(());
        }
        #[cfg(test)]
        if crate::ops::fail_reopen_in(&self.session.paths().data_dir) {
            return Err(AppError::failed());
        }
        let (_, _, vault) = self.session.secrets().map_err(|e| AppError::new(&e.code, e.message))?;
        let key = DbKey::from_hex(&vault.db_key)?;
        // The session migrated the file while it opened it.
        let store = SqliteStore::open(&self.session.paths().db_file, &key, OpenOptions { migrate: false })?;
        self.core.set_store(Some(store));
        self.core.set_unlocked(true);
        Ok(())
    }

    /// A new account is in place: no wrong tries yet, and the next start's Lock screen is drawn from this one. For a caller of
    /// [`Worker::replace_database_keeping_result`] whose replacement worked but whose reopen did not (the app is locked then).
    pub fn settle_new_account(&mut self) {
        self.attempts = Attempts { failed: 0, last_failed_at: None };
        self.remember_auth();
    }

    /// The facts the Lock screen of the next start is drawn from (`lastAuth` in prefs.json).
    fn remember_auth(&mut self) {
        let status = self.session.status();
        let value = (status.state != "setup").then(|| {
            json!({
                "mode": status.mode,
                "device": status.device,
                "twoFactor": status.two_factor,
                "rememberedUntil": status.remembered_until,
                "attempts": { "failed": self.attempts.failed, "lastFailedAt": self.attempts.last_failed_at },
                "backupPassword": status.backup_password,
            })
        });
        self.prefs.set_key("lastAuth", value);
    }

    fn tick(&mut self) {
        if !self.session.is_unlocked() {
            return;
        }
        // The system's idle time when it can tell; else the time since the person last did something in the app.
        let idle =
            self.os_events.idle_seconds().unwrap_or_else(|| self.activity.lock().unwrap_or_else(|e| e.into_inner()).elapsed().as_secs());
        let minutes = self.prefs.auto_lock_minutes();
        if minutes > 0 && idle >= minutes * 60 {
            self.backup_before_lock();
        }
        self.session.auto_lock_tick(idle, minutes);
        let _ = self.sync_core();
    }

    /// Last chance for a backup of what changed since the last one: the database is still open (`onLock` of the scheduler).
    fn backup_before_lock(&mut self) {
        if self.session.is_unlocked() && self.core.is_unlocked() {
            let backups = self.backups.clone();
            backups.before_lock(self);
            let syncs = self.syncs.clone();
            syncs.before_lock(self);
        }
    }

    fn system_lock(&mut self) {
        self.backup_before_lock();
        self.session.on_system_lock();
        let _ = self.sync_core();
    }
}

/// The QR code of `auth.totpBegin` as an SVG document, from the `otpauth://` URI.
fn qr_svg(uri: &str) -> String {
    use qrcode::render::svg;
    qrcode::QrCode::new(uri.as_bytes())
        .map(|code| {
            code.render::<svg::Color>()
                .min_dimensions(200, 200)
                .quiet_zone(true)
                .dark_color(svg::Color("#000000"))
                .light_color(svg::Color("#ffffff"))
                .build()
        })
        .unwrap_or_default()
}
