//! Running another program (`claude`, the process list of the system), as a trait: the app runs the real one, tests and
//! scenarios answer from a queue. No shell is ever involved: the program is started with its arguments as they are.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// What a program printed and whether it ended well (`ok` is false for a failure to start, a timeout and a non-zero exit).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExecOutput {
    pub ok: bool,
    pub stdout: String,
    pub stderr: String,
}

pub trait Exec: Send + Sync {
    /// Runs `file` with `args` and waits at most `timeout`; the program is stopped when it takes longer.
    fn run(&self, file: &Path, args: &[String], timeout: Duration) -> ExecOutput;

    /// Starts `file` with `args` without waiting for it, apart from this program (it goes on when this one ends), with no
    /// console and no input or output. `None` when it could not be started (the default: nothing starts).
    fn spawn_detached(&self, _file: &Path, _args: &[String]) -> Option<Box<dyn Spawned>> {
        None
    }
}

/// A program started by [`Exec::spawn_detached`].
pub trait Spawned: Send {
    /// Whether the program has ended.
    fn has_ended(&mut self) -> bool;
    /// Stops the program.
    fn kill(&mut self);
}

/// Runs nothing: every program fails to start. The default of a service whose app gave it no way to run programs.
pub struct NoExec;

impl Exec for NoExec {
    fn run(&self, _file: &Path, _args: &[String], _timeout: Duration) -> ExecOutput {
        ExecOutput::default()
    }
}

/// A program that was run, as a [`FakeExec`] saw it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecCall {
    pub file: PathBuf,
    pub args: Vec<String>,
}

/// Answers each run from a queue, in order; an empty queue fails the run like a program that is not there. Every run is
/// recorded.
#[derive(Default)]
pub struct FakeExec {
    answers: Mutex<VecDeque<ExecOutput>>,
    calls: Mutex<Vec<ExecCall>>,
}

impl FakeExec {
    pub fn new(answers: Vec<ExecOutput>) -> Self {
        Self { answers: Mutex::new(answers.into()), calls: Mutex::new(Vec::new()) }
    }

    /// Every run so far, in order.
    pub fn calls(&self) -> Vec<ExecCall> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Exec for FakeExec {
    fn run(&self, file: &Path, args: &[String], _timeout: Duration) -> ExecOutput {
        self.calls.lock().unwrap_or_else(|e| e.into_inner()).push(ExecCall { file: file.to_owned(), args: args.to_vec() });
        self.answers.lock().unwrap_or_else(|e| e.into_inner()).pop_front().unwrap_or_default()
    }

    /// Takes the next answer like a run does: `ok` is a program that started and keeps running, anything else one that could
    /// not be started.
    fn spawn_detached(&self, file: &Path, args: &[String]) -> Option<Box<dyn Spawned>> {
        self.run(file, args, Duration::ZERO).ok.then(|| Box::new(Running) as Box<dyn Spawned>)
    }
}

/// A program a [`FakeExec`] started: it never ends by itself.
struct Running;

impl Spawned for Running {
    fn has_ended(&mut self) -> bool {
        false
    }

    fn kill(&mut self) {}
}

/// The real thing: a child process with piped output, killed when it outlives the timeout. The environment is the app's own
/// (as `execFile` of Node passes it on).
pub struct SystemExec;

impl Exec for SystemExec {
    fn run(&self, file: &Path, args: &[String], timeout: Duration) -> ExecOutput {
        run_child(file, args, timeout).unwrap_or_default()
    }

    fn spawn_detached(&self, file: &Path, args: &[String]) -> Option<Box<dyn Spawned>> {
        use std::process::Stdio;
        let mut c = command(file, args);
        c.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            c.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
        }
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut c, 0);
        c.spawn().ok().map(|child| Box::new(Child(child)) as Box<dyn Spawned>)
    }
}

/// A started child that is left running when this value is dropped.
struct Child(std::process::Child);

impl Spawned for Child {
    fn has_ended(&mut self) -> bool {
        self.0.try_wait().map_or(true, |status| status.is_some())
    }

    fn kill(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command(file: &Path, args: &[String]) -> std::process::Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let is_cmd = file.extension().is_some_and(|e| e.eq_ignore_ascii_case("cmd"));
        if is_cmd {
            // A .cmd shim needs cmd.exe; the arguments are Kasboek's own paths, quoted (quotes inside are dropped).
            let line: Vec<String> = std::iter::once(file.to_string_lossy().into_owned())
                .chain(args.iter().cloned())
                .map(|a| format!("\"{}\"", a.replace('"', "")))
                .collect();
            let mut c = std::process::Command::new(std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into()));
            c.args(["/d", "/s", "/c"]).raw_arg(line.join(" ")).creation_flags(CREATE_NO_WINDOW);
            return c;
        }
        let mut c = std::process::Command::new(file);
        c.args(args).creation_flags(CREATE_NO_WINDOW);
        c
    }
    #[cfg(not(windows))]
    {
        let mut c = std::process::Command::new(file);
        c.args(args);
        c
    }
}

fn run_child(file: &Path, args: &[String], timeout: Duration) -> std::io::Result<ExecOutput> {
    use std::io::Read;
    use std::process::Stdio;
    let mut child = command(file, args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    // The pipes are read on threads of their own, so that a program that fills one cannot block the wait.
    fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<String> {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.by_ref().take(1 << 20).read_to_end(&mut bytes);
                // Keep emptying the pipe so that the program is never stuck on a full one.
                let _ = std::io::copy(&mut p, &mut std::io::sink());
            }
            String::from_utf8_lossy(&bytes).into_owned()
        })
    }
    let out = drain(child.stdout.take());
    let err = drain(child.stderr.take());
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            // A grandchild may still hold the pipes: the readers are left to end by themselves.
            return Ok(ExecOutput::default());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    Ok(ExecOutput { ok: status.success(), stdout: out.join().unwrap_or_default(), stderr: err.join().unwrap_or_default() })
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn a_program_that_ends_well_is_ok_and_its_output_is_kept() {
        let r = SystemExec.run(Path::new("/bin/sh"), &["-c".into(), "echo out; echo err >&2".into()], Duration::from_secs(5));
        assert_eq!(r, ExecOutput { ok: true, stdout: "out\n".into(), stderr: "err\n".into() });
    }

    #[test]
    fn a_failing_or_missing_program_is_not_ok() {
        assert!(!SystemExec.run(Path::new("/bin/sh"), &["-c".into(), "exit 3".into()], Duration::from_secs(5)).ok);
        assert!(!SystemExec.run(Path::new("/nonexistent/claude"), &[], Duration::from_secs(5)).ok);
    }

    #[test]
    fn a_program_that_takes_too_long_is_stopped() {
        let started = std::time::Instant::now();
        let r = SystemExec.run(Path::new("/bin/sh"), &["-c".into(), "sleep 30".into()], Duration::from_millis(200));
        assert!(!r.ok);
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_program_can_be_started_apart_and_watched() {
        let mut child = SystemExec.spawn_detached(Path::new("/bin/sh"), &["-c".into(), "exit 0".into()]).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !child.has_ended() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(child.has_ended());
        let mut slow = SystemExec.spawn_detached(Path::new("/bin/sh"), &["-c".into(), "sleep 30".into()]).unwrap();
        assert!(!slow.has_ended());
        slow.kill();
        assert!(slow.has_ended());
        assert!(SystemExec.spawn_detached(Path::new("/nonexistent/helper"), &[]).is_none());
    }

    #[test]
    fn the_fake_starts_what_it_answers_ok_and_records_the_start() {
        let fake = FakeExec::new(vec![ExecOutput { ok: true, ..Default::default() }]);
        let mut running = fake.spawn_detached(Path::new("helper"), &["--apply-update".into()]).unwrap();
        assert!(!running.has_ended());
        assert!(fake.spawn_detached(Path::new("helper"), &[]).is_none());
        assert_eq!(fake.calls().len(), 2);
        assert_eq!(fake.calls()[0].args, ["--apply-update"]);
    }

    #[test]
    fn the_fake_answers_in_order_and_records_the_runs() {
        let fake = FakeExec::new(vec![ExecOutput { ok: true, stdout: "a".into(), stderr: String::new() }]);
        assert!(fake.run(Path::new("claude"), &["mcp".into()], Duration::from_secs(1)).ok);
        assert!(!fake.run(Path::new("claude"), &[], Duration::from_secs(1)).ok);
        assert_eq!(fake.calls().len(), 2);
        assert_eq!(fake.calls()[0].args, ["mcp"]);
    }
}
