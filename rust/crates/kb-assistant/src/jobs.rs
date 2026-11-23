//! What the assistant does for an open import (checking a CSV file, reading a PDF statement) and for the Overview (writing tips)
//! runs as a job (src/main/assistant/jobs.ts): one per import, stoppable, reporting its progress and its end, and cut short when a
//! part takes too long. This file keeps the state of those jobs; the service starts and ends them and tells the screens.
//!
//! The state lives in memory only. The lock stops every job and forgets their state; switching the assistant off stops them (each
//! job still reports its end).
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// Each part of a job that runs too long is stopped, so the import screen never waits forever.
pub const TIME_LIMIT: Duration = Duration::from_secs(4 * 60);
/// Model calls at the same time: a big file is handled in parts.
pub const PARALLEL: usize = 3;

/// The longest one model call may take (`limitMs`). Debug builds only: `KASBOEK_CHECK_LIMIT_MS` makes it shorter, to test what
/// happens when a part runs out of time.
pub fn limit() -> Duration {
    if cfg!(debug_assertions) {
        if let Some(ms) = std::env::var("KASBOEK_CHECK_LIMIT_MS").ok().and_then(|v| v.trim().parse::<u64>().ok()).filter(|ms| *ms > 0) {
            return Duration::from_millis(ms);
        }
    }
    TIME_LIMIT
}

/// Where a job stands, so the import screen can pick it up again after switching tabs (`AssistState`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssistState {
    /// `check` (a CSV check) or `pdf` (the reading of a PDF statement).
    pub kind: &'static str,
    pub running: bool,
    pub started_at: i64,
    pub groups_done: usize,
    pub groups_total: usize,
    pub parts_total: usize,
    pub error: Option<String>,
}

/// One running job.
#[derive(Debug)]
pub struct Job {
    id: u64,
    session: String,
    stop: AtomicBool,
}

impl Job {
    /// The job was stopped (the Stop button, a newer job for the same import, the lock, the assistant switched off).
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    pub fn session(&self) -> &str {
        &self.session
    }
}

/// The tips being written: one at a time.
#[derive(Debug)]
pub struct InsightsJob {
    id: u64,
    stop: AtomicBool,
    month: String,
    started_at: String,
}

impl InsightsJob {
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct Inner {
    running: HashMap<String, Arc<Job>>,
    states: HashMap<String, (u64, AssistState)>,
    insights: Option<Arc<InsightsJob>>,
}

/// The state of every job of one service.
#[derive(Default)]
pub struct AiJobs {
    inner: Mutex<Inner>,
    next: AtomicU64,
}

impl AiJobs {
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts the job of this import; one already running for it is stopped first.
    pub fn begin(&self, session: &str, kind: &'static str, started_at: i64) -> Arc<Job> {
        let id = self.next.fetch_add(1, Ordering::SeqCst);
        let job = Arc::new(Job { id, session: session.to_owned(), stop: AtomicBool::new(false) });
        let mut i = self.lock();
        if let Some(old) = i.running.insert(session.to_owned(), job.clone()) {
            old.stop.store(true, Ordering::SeqCst);
        }
        let state = AssistState { kind, running: true, started_at, groups_done: 0, groups_total: 0, parts_total: 0, error: None };
        i.states.insert(session.to_owned(), (id, state));
        job
    }

    /// Where the job of this import stands, if it has had one.
    pub fn status(&self, session: &str) -> Option<AssistState> {
        self.lock().states.get(session).map(|(_, s)| s.clone())
    }

    /// Stops a running job for this import (the "Stop" button).
    pub fn cancel(&self, session: &str) {
        if let Some(job) = self.lock().running.get(session) {
            job.stop.store(true, Ordering::SeqCst);
        }
    }

    /// Stops every job (the lock, the assistant switched off).
    pub fn cancel_all(&self) {
        let i = self.lock();
        for job in i.running.values() {
            job.stop.store(true, Ordering::SeqCst);
        }
        if let Some(job) = &i.insights {
            job.stop.store(true, Ordering::SeqCst);
        }
    }

    /// Forgets the state of every job (the lock: nothing of an import outlives the login).
    pub fn clear(&self) {
        let mut i = self.lock();
        i.states.clear();
        i.running.clear();
    }

    /// Records the progress of a job that is still the one of its import; returns whether it is.
    pub fn progress(&self, job: &Job, done: usize, total: usize, parts: usize) -> bool {
        let mut i = self.lock();
        match i.states.get_mut(&job.session) {
            Some((id, s)) if *id == job.id => {
                s.groups_done = done;
                s.groups_total = total;
                s.parts_total = parts;
                true
            }
            _ => false,
        }
    }

    /// Ends a job. Returns whether it still owned the state of its import: a newer job for the same import owns it (and the
    /// screen) now, and the old one ends silently.
    pub fn finish(&self, job: &Job, error: Option<&str>) -> bool {
        let mut i = self.lock();
        if i.running.get(&job.session).is_some_and(|j| j.id == job.id) {
            i.running.remove(&job.session);
        }
        match i.states.get_mut(&job.session) {
            Some((id, s)) if *id == job.id => {
                s.running = false;
                s.error = error.map(str::to_owned);
                true
            }
            _ => false,
        }
    }

    /// Starts writing tips for a month; `None` while tips are already being written.
    pub fn begin_insights(&self, month: &str, started_at: String) -> Option<Arc<InsightsJob>> {
        let mut i = self.lock();
        if i.insights.is_some() {
            return None;
        }
        let job = Arc::new(InsightsJob {
            id: self.next.fetch_add(1, Ordering::SeqCst),
            stop: AtomicBool::new(false),
            month: month.to_owned(),
            started_at,
        });
        i.insights = Some(job.clone());
        Some(job)
    }

    pub fn insights_busy(&self) -> bool {
        self.lock().insights.is_some()
    }

    pub fn end_insights(&self, job: &InsightsJob) {
        let mut i = self.lock();
        if i.insights.as_ref().is_some_and(|j| j.id == job.id) {
            i.insights = None;
        }
    }

    /// Stops the tips being written; nothing happens when none are.
    pub fn cancel_insights(&self) {
        if let Some(job) = &self.lock().insights {
            job.stop.store(true, Ordering::SeqCst);
        }
    }

    /// Whether tips are being written, for which month and since when.
    pub fn insights_status(&self) -> (bool, Option<String>, Option<String>) {
        match &self.lock().insights {
            Some(j) => (true, Some(j.month.clone()), Some(j.started_at.clone())),
            None => (false, None, None),
        }
    }
}

/// `pool`: runs `work` over the items with at most `limit` at a time, on threads; the results come back in the order of the
/// items. Failures are the work's own results.
pub fn pool<T: Sync, R: Send>(items: &[T], limit: usize, work: &(dyn Fn(&T) -> R + Sync)) -> Vec<R> {
    let next = AtomicU64::new(0);
    let results: Mutex<Vec<Option<R>>> = Mutex::new(items.iter().map(|_| None).collect());
    std::thread::scope(|scope| {
        for _ in 0..limit.min(items.len()) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::SeqCst) as usize;
                let Some(item) = items.get(i) else { return };
                let r = work(item);
                results.lock().unwrap_or_else(|e| e.into_inner())[i] = Some(r);
            });
        }
    });
    results.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_newer_job_for_the_same_import_stops_the_old_one_and_owns_the_state() {
        let jobs = AiJobs::default();
        let a = jobs.begin("s", "check", 1);
        let b = jobs.begin("s", "pdf", 2);
        assert!(a.stopped() && !b.stopped());
        assert!(!jobs.finish(&a, Some("old")));
        assert_eq!(jobs.status("s").map(|s| (s.kind, s.running, s.error)), Some(("pdf", true, None)));
        assert!(jobs.finish(&b, None));
        assert!(!jobs.status("s").unwrap().running);
    }

    #[test]
    fn cancel_stops_and_the_lock_forgets() {
        let jobs = AiJobs::default();
        let a = jobs.begin("s", "check", 1);
        jobs.cancel("other");
        assert!(!a.stopped());
        jobs.cancel("s");
        assert!(a.stopped());
        jobs.clear();
        assert_eq!(jobs.status("s"), None);
    }

    #[test]
    fn one_run_of_tips_at_a_time() {
        let jobs = AiJobs::default();
        let a = jobs.begin_insights("2026-11", "t".into()).unwrap();
        assert!(jobs.begin_insights("2026-10", "t".into()).is_none());
        assert_eq!(jobs.insights_status(), (true, Some("2026-11".into()), Some("t".into())));
        jobs.cancel_all();
        assert!(a.stopped());
        jobs.end_insights(&a);
        assert_eq!(jobs.insights_status(), (false, None, None));
    }

    #[test]
    fn the_pool_keeps_the_order() {
        let items: Vec<u32> = (0..10).collect();
        assert_eq!(pool(&items, 3, &|n| n * 2), (0..10).map(|n| n * 2).collect::<Vec<_>>());
    }
}
