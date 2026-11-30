//! What every test that touches Slint shares. Slint keeps its platform, its timers and its windows per thread, a component is
//! not `Send`, and the platform can be installed once per thread: so all of these tests run, one after the other, on ONE
//! thread of their own (`run`), and the test that asked gets the result or the panic back. The waits are bounded: a test that
//! hangs fails with its name and place instead of keeping the job busy until the runner cancels it.
//! There is no event loop in such a test: the answers of the background calls come back through the queue of `hook`, which
//! the test empties (`pump`).
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::platform::WindowEvent;
use slint::PhysicalSize;
use std::any::Any;
use std::cell::OnceCell;
use std::panic::{catch_unwind, AssertUnwindSafe, Location};
use std::rc::Rc;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

/// How long one test may run on the Slint thread.
const TEST_LIMIT: Duration = Duration::from_secs(120);

type Task = Box<dyn FnOnce() + Send>;

struct Running {
    name: String,
    since: Instant,
}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);
static THREAD: OnceLock<Sender<Task>> = OnceLock::new();

fn running() -> std::sync::MutexGuard<'static, Option<Running>> {
    RUNNING.lock().unwrap_or_else(PoisonError::into_inner)
}

fn thread() -> &'static Sender<Task> {
    THREAD.get_or_init(|| {
        let (tx, rx) = channel::<Task>();
        // A roomy stack: the generated components are large and the debug build keeps their frames.
        std::thread::Builder::new()
            .name("slint-tests".into())
            .stack_size(64 << 20)
            .spawn(move || rx.into_iter().for_each(|task| task()))
            .expect("start the Slint test thread");
        tx
    })
}

fn message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "the test panicked".to_owned())
}

/// Runs `test` on the Slint thread and waits for it. A panic of the test is the panic of the caller; a test that runs longer than
/// `TEST_LIMIT` (or sits behind one that does) fails by name.
#[track_caller]
pub fn run(test: impl FnOnce() + Send + 'static) {
    let name = format!("{} at {}", std::thread::current().name().unwrap_or("a test"), Location::caller());
    let (answer, result) = channel::<Result<(), String>>();
    let label = name.clone();
    thread()
        .send(Box::new(move || {
            *running() = Some(Running { name: label, since: Instant::now() });
            let outcome = catch_unwind(AssertUnwindSafe(test)).map_err(|p| message(&*p));
            *running() = None;
            let _ = answer.send(outcome);
        }))
        .expect("the Slint test thread has ended");
    loop {
        match result.recv_timeout(Duration::from_secs(1)) {
            Ok(Ok(())) => return,
            Ok(Err(text)) => panic!("{text}"),
            Err(RecvTimeoutError::Timeout) => {
                if let Some(r) = running().as_ref().filter(|r| r.since.elapsed() > TEST_LIMIT) {
                    panic!(
                        "{name}: the Slint test thread has been busy for more than {} s with {} and runs no other test",
                        TEST_LIMIT.as_secs(),
                        r.name
                    );
                }
            }
            Err(RecvTimeoutError::Disconnected) => panic!("{name}: the Slint test thread ended without an answer"),
        }
    }
}

/// The headless window of the Slint thread, in the state of a new one. The platform can be installed once per thread, so the
/// window is made once and every test gets it back.
pub fn window() -> Rc<MinimalSoftwareWindow> {
    thread_local! {
        static WINDOW: OnceCell<Rc<MinimalSoftwareWindow>> = const { OnceCell::new() };
    }
    let window = WINDOW.with(|w| w.get_or_init(kb_ui::shot::install).clone());
    let _ = window.hide();
    window.dispatch_event(WindowEvent::WindowActiveChanged(false));
    window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    window.set_size(PhysicalSize::new(0, 0));
    window
}

/// The queue the answers of the background calls come back through. Per thread: only the Slint thread uses it.
pub mod hook {
    use crate::view::Res;
    use kb_service::{block_on, AppService};
    use serde_json::Value;
    use std::cell::{Cell, RefCell};
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    /// How long a test waits for the answer of a call.
    const CALL_LIMIT: Duration = Duration::from_secs(30);

    type Job = Box<dyn FnOnce() + Send>;

    thread_local! {
        static OUTSTANDING: Cell<usize> = const { Cell::new(0) };
        static CHANNEL: RefCell<Option<Sender<Job>>> = const { RefCell::new(None) };
        static RX: RefCell<Option<Receiver<Job>>> = const { RefCell::new(None) };
        static CONTROLLER: Cell<bool> = const { Cell::new(false) };
    }

    pub fn install() {
        let (tx, rx) = channel();
        CHANNEL.with(|c| *c.borrow_mut() = Some(tx));
        RX.with(|r| *r.borrow_mut() = Some(rx));
        OUTSTANDING.with(|o| o.set(0));
        CONTROLLER.with(|c| c.set(false));
    }

    /// From now on the calls of the controller itself (`Ctl::run`: unlock, Security) come back through the queue too. Until
    /// `install` is called again.
    pub fn route_controller_calls() {
        CONTROLLER.with(|c| c.set(true));
    }

    pub fn routes_controller_calls() -> bool {
        active() && CONTROLLER.with(Cell::get)
    }

    pub fn active() -> bool {
        CHANNEL.with(|c| c.borrow().is_some())
    }

    pub fn run(service: Arc<dyn AppService>, op: &'static str, input: Value, then: Box<dyn FnOnce(Res) + Send>) {
        OUTSTANDING.with(|o| o.set(o.get() + 1));
        let tx = CHANNEL.with(|c| c.borrow().clone()).expect("installed");
        std::thread::spawn(move || {
            // A call that panics still answers, with a panic the test sees at once.
            let job: Job = match catch_unwind(AssertUnwindSafe(|| block_on(service.invoke(op, input)))) {
                Ok(res) => Box::new(move || then(res)),
                Err(_) => Box::new(move || panic!("the background call {op} panicked")),
            };
            let _ = tx.send(job);
        });
    }

    fn next(wait: Duration) -> Option<Job> {
        RX.with(|r| r.borrow().as_ref().and_then(|rx| rx.recv_timeout(wait).ok()))
    }

    /// Runs the answers that have arrived, without waiting for the others.
    pub fn poll() {
        while let Some(job) = next(Duration::ZERO) {
            job();
            OUTSTANDING.with(|o| o.set(o.get() - 1));
        }
    }

    /// Runs the answers until no call is outstanding (an answer may start the next call). Panics when one does not come in time.
    pub fn pump() {
        let mut last = Instant::now();
        while OUTSTANDING.with(Cell::get) > 0 {
            if let Some(job) = next(Duration::from_millis(20)) {
                job();
                OUTSTANDING.with(|o| o.set(o.get() - 1));
                last = Instant::now();
            } else if last.elapsed() > CALL_LIMIT {
                let n = OUTSTANDING.with(Cell::get);
                panic!("{n} background call(s) gave no answer within {} s", CALL_LIMIT.as_secs());
            }
        }
    }
}
