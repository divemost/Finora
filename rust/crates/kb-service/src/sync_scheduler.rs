//! When a sync round runs (`startSyncScheduler`, `changedLocally` and `afterUnlock` of src/main/ipc.ts and src/main/sync/service.ts):
//!   - right after the person logs in,
//!   - every minute,
//!   - eight seconds after a change to the data (changes in a row go out together),
//!   - and right before Kasboek locks or quits, what changed is written to the outbox (it goes up at the next sync).
//!
//! One thread per login does the waiting; it ends when the app locks (the generation counter moves on), and the round it runs is a
//! job, so the lock cancels it too. A round does nothing when this data does not sync.
use crate::backup_scheduler::BackupScheduler;
use crate::desktop::Desktop;
use crate::http::Http;
use crate::jobs::{CoreJob, JobCtx, Jobs};
use crate::{Listeners, Worker};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// After a change to the data.
const AFTER_CHANGE: Duration = Duration::from_secs(8);
/// Between the regular rounds.
const EVERY: Duration = Duration::from_secs(60);

/// How a thread reaches the database worker and the app.
pub(crate) struct Env {
    pub jobs: Arc<Jobs>,
    pub desktop: Arc<dyn Desktop>,
    pub http: Arc<dyn Http>,
    pub listeners: Arc<Listeners>,
    pub submit: Arc<dyn Fn(CoreJob) -> bool + Send + Sync>,
    pub backups: BackupScheduler,
}

#[derive(Default)]
struct State {
    /// The thread of this login ends once the generation has moved on.
    generation: u64,
    running: bool,
    soon_at: Option<Instant>,
    next_at: Option<Instant>,
}

struct Inner {
    env: Env,
    state: Mutex<State>,
    wake: Condvar,
}

#[derive(Clone)]
pub(crate) struct SyncScheduler(Arc<Inner>);

impl SyncScheduler {
    pub(crate) fn new(env: Env) -> Self {
        Self(Arc::new(Inner { env, state: Mutex::new(State::default()), wake: Condvar::new() }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The person logged in: a round now.
    pub(crate) fn unlocked(&self) {
        let mut state = self.state();
        self.ensure_running(&mut state);
        state.soon_at = Some(Instant::now());
        self.0.wake.notify_all();
    }

    /// After a change to the data: a round a few seconds later (changes in a row restart the wait).
    pub(crate) fn changed(&self) {
        let mut state = self.state();
        if !state.running {
            return;
        }
        state.soon_at = Some(Instant::now() + AFTER_CHANGE);
        self.0.wake.notify_all();
    }

    /// The app locked or the service ends: the thread of this login ends.
    pub(crate) fn stop(&self) {
        let mut state = self.state();
        state.generation += 1;
        state.running = false;
        state.soon_at = None;
        state.next_at = None;
        self.0.wake.notify_all();
    }

    /// Right before the database closes (lock, auto-lock, quit): writes what changed into the outbox, under this computer's own id.
    /// Runs on the database worker, with the database still open.
    pub(crate) fn before_lock(&self, worker: &mut Worker) {
        let dir = worker.session().paths().data_dir.clone();
        let now = worker.now_ms();
        let Ok(db) = worker.core().db() else { return };
        if let Err(e) = kb_sync::push_before_lock(db, &dir, now) {
            eprintln!("[sync] before lock failed: {}", e.code);
        }
    }

    fn ensure_running(&self, state: &mut State) {
        if state.running {
            return;
        }
        state.running = true;
        state.generation += 1;
        state.next_at = Some(Instant::now() + EVERY);
        let (this, generation) = (self.clone(), state.generation);
        if std::thread::Builder::new().name("kb-sync-scheduler".into()).spawn(move || this.wait_and_run(generation)).is_err() {
            state.running = false;
        }
    }

    /// One round as a job (the lock cancels it).
    fn run(&self) {
        let env = &self.0.env;
        let (_guard, cancel) = env.jobs.start();
        let ctx =
            JobCtx::new(cancel, env.desktop.clone(), env.http.clone(), env.listeners.clone(), env.submit.clone(), env.backups.clone());
        crate::ops::run_sync_round(&ctx);
    }

    fn wait_and_run(&self, generation: u64) {
        let mut state = self.state();
        loop {
            if state.generation != generation {
                return;
            }
            let due = [state.soon_at, state.next_at].into_iter().flatten().min();
            let Some(at) = due else {
                state = self.0.wake.wait(state).unwrap_or_else(|e| e.into_inner());
                continue;
            };
            let now = Instant::now();
            if at > now {
                state = self.0.wake.wait_timeout(state, at - now).unwrap_or_else(|e| e.into_inner()).0;
                continue;
            }
            state.soon_at = None;
            state.next_at = Some(now + EVERY);
            drop(state);
            self.run();
            state = self.state();
        }
    }
}
