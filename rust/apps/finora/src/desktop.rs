//! The desktop of the real app: the file dialogs of the system (`rfd`) and opening paths and addresses with the system's own
//! program. The operations ask from their job thread (`kb_service::Desktop`). Windows and Linux (the XDG portal, no GTK) can show a
//! dialog from any thread; macOS only from the main thread, so there the dialog is handed to the Slint event loop and the job
//! thread waits for the answer.
use kb_service::{Desktop, Filter};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::channel;
use std::sync::Arc;

/// Runs a closure on the thread of the event loop; `false` when there is no loop to run it.
type MainThread = Arc<dyn Fn(Box<dyn FnOnce() + Send>) -> bool + Send + Sync>;

/// The dialogs themselves, so that a test can stand in for the system's.
trait Dialogs: Send + Sync {
    fn save_file(&self, title: &str, default_name: &str, filters: &[(String, Vec<String>)]) -> Option<PathBuf>;
    fn open_file(&self, title: &str, filters: &[(String, Vec<String>)]) -> Option<PathBuf>;
    /// `open_file` starting in a folder; dialogs that can't be told where to start use `open_file`.
    fn open_file_in(&self, title: &str, filters: &[(String, Vec<String>)], _start: &Path) -> Option<PathBuf> {
        self.open_file(title, filters)
    }
    fn pick_folder(&self, title: &str) -> Option<PathBuf>;
}

struct Rfd;

fn filtered(mut dialog: rfd::FileDialog, title: &str, filters: &[(String, Vec<String>)]) -> rfd::FileDialog {
    dialog = dialog.set_title(title);
    for (label, extensions) in filters {
        dialog = dialog.add_filter(label, extensions);
    }
    dialog
}

impl Dialogs for Rfd {
    fn save_file(&self, title: &str, default_name: &str, filters: &[(String, Vec<String>)]) -> Option<PathBuf> {
        filtered(rfd::FileDialog::new(), title, filters).set_file_name(default_name).save_file()
    }

    fn open_file(&self, title: &str, filters: &[(String, Vec<String>)]) -> Option<PathBuf> {
        filtered(rfd::FileDialog::new(), title, filters).pick_file()
    }

    fn open_file_in(&self, title: &str, filters: &[(String, Vec<String>)], start: &Path) -> Option<PathBuf> {
        filtered(rfd::FileDialog::new(), title, filters).set_directory(start).pick_file()
    }

    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        rfd::FileDialog::new().set_title(title).pick_folder()
    }
}

pub struct SystemDesktop {
    dialogs: Arc<dyn Dialogs>,
    /// Where dialogs must run (macOS: the main thread); `None` shows them on the calling thread.
    main_thread: Option<MainThread>,
}

impl SystemDesktop {
    pub fn new() -> Self {
        let main_thread: Option<MainThread> = cfg!(target_os = "macos")
            .then(|| Arc::new(|job: Box<dyn FnOnce() + Send>| slint::invoke_from_event_loop(job).is_ok()) as MainThread);
        Self { dialogs: Arc::new(Rfd), main_thread }
    }

    /// Shows a dialog where it has to be shown and waits for its answer; `None` when it was cancelled or could not be shown.
    fn ask(&self, dialog: impl FnOnce(&dyn Dialogs) -> Option<PathBuf> + Send + 'static) -> Option<PathBuf> {
        let Some(main_thread) = &self.main_thread else { return dialog(&*self.dialogs) };
        let (answer, wait) = channel();
        let dialogs = self.dialogs.clone();
        // A job that is dropped without running (the loop ended) closes the channel, which ends the wait.
        main_thread(Box::new(move || {
            let _ = answer.send(dialog(&*dialogs));
        }))
        .then(|| wait.recv().ok().flatten())
        .flatten()
    }
}

fn owned(filters: &[Filter<'_>]) -> Vec<(String, Vec<String>)> {
    filters.iter().map(|(label, extensions)| ((*label).to_owned(), extensions.iter().map(|e| (*e).to_owned()).collect())).collect()
}

impl Desktop for SystemDesktop {
    fn save_file(&self, title: &str, default_name: &str, filters: &[Filter<'_>]) -> Option<PathBuf> {
        let (title, default_name, filters) = (title.to_owned(), default_name.to_owned(), owned(filters));
        self.ask(move |d| d.save_file(&title, &default_name, &filters))
    }

    fn open_file(&self, title: &str, filters: &[Filter<'_>]) -> Option<PathBuf> {
        let (title, filters) = (title.to_owned(), owned(filters));
        self.ask(move |d| d.open_file(&title, &filters))
    }

    fn open_file_in(&self, title: &str, filters: &[Filter<'_>], start: Option<&Path>) -> Option<PathBuf> {
        let Some(start) = start.map(Path::to_owned) else { return self.open_file(title, filters) };
        let (title, filters) = (title.to_owned(), owned(filters));
        self.ask(move |d| d.open_file_in(&title, &filters, &start))
    }

    fn pick_folder(&self, title: &str) -> Option<PathBuf> {
        let title = title.to_owned();
        self.ask(move |d| d.pick_folder(&title))
    }

    fn open_path(&self, path: &Path) -> bool {
        open_with_system(path.as_os_str())
    }

    fn open_url(&self, url: &str) -> bool {
        open_with_system(url.as_ref())
    }
}

/// `shell.openPath` / `shell.openExternal`: the system's own opener, started without waiting for the program it opens.
fn open_with_system(target: &std::ffi::OsStr) -> bool {
    let mut command = if cfg!(target_os = "windows") {
        Command::new("explorer")
    } else if cfg!(target_os = "macos") {
        Command::new("open")
    } else {
        Command::new("xdg-open")
    };
    match command.arg(target).spawn() {
        Ok(mut child) => {
            // Reaped in the background, so that no zombie is left behind.
            std::thread::spawn(move || child.wait());
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::thread::ThreadId;

    /// Answers with a fixed path and notes which thread it was asked on.
    struct Fake {
        asked_on: Mutex<Vec<ThreadId>>,
        answer: Option<PathBuf>,
    }

    impl Dialogs for Fake {
        fn save_file(&self, title: &str, default_name: &str, filters: &[(String, Vec<String>)]) -> Option<PathBuf> {
            self.asked_on.lock().unwrap().push(std::thread::current().id());
            assert_eq!((title, default_name, filters), ("Export", "a.csv", &[("CSV".to_owned(), vec!["csv".to_owned()])][..]));
            self.answer.clone()
        }

        fn open_file(&self, _: &str, _: &[(String, Vec<String>)]) -> Option<PathBuf> {
            self.asked_on.lock().unwrap().push(std::thread::current().id());
            self.answer.clone()
        }

        fn pick_folder(&self, _: &str) -> Option<PathBuf> {
            self.asked_on.lock().unwrap().push(std::thread::current().id());
            self.answer.clone()
        }
    }

    fn fake(answer: Option<&str>) -> Arc<Fake> {
        Arc::new(Fake { asked_on: Mutex::new(Vec::new()), answer: answer.map(PathBuf::from) })
    }

    #[test]
    fn without_a_main_thread_the_dialog_is_shown_on_the_calling_thread() {
        let dialogs = fake(Some("/tmp/a.csv"));
        let desktop = SystemDesktop { dialogs: dialogs.clone(), main_thread: None };
        let saved = desktop.save_file("Export", "a.csv", &[("CSV", &["csv"])]);
        assert_eq!(saved, Some(PathBuf::from("/tmp/a.csv")));
        assert_eq!(*dialogs.asked_on.lock().unwrap(), [std::thread::current().id()]);
    }

    #[test]
    fn with_a_main_thread_the_dialog_runs_there_while_the_caller_waits() {
        let dialogs = fake(Some("/tmp/dir"));
        let (jobs, queue) = channel::<Box<dyn FnOnce() + Send>>();
        let jobs = Mutex::new(jobs);
        let post: MainThread = Arc::new(move |job| jobs.lock().unwrap().send(job).is_ok());
        let desktop = Arc::new(SystemDesktop { dialogs: dialogs.clone(), main_thread: Some(post) });
        let caller = std::thread::spawn({
            let desktop = desktop.clone();
            move || (desktop.pick_folder("Folder"), std::thread::current().id())
        });
        // This thread plays the event loop.
        queue.recv().unwrap()();
        let (folder, caller_id) = caller.join().unwrap();
        assert_eq!(folder, Some(PathBuf::from("/tmp/dir")));
        assert_eq!(*dialogs.asked_on.lock().unwrap(), [std::thread::current().id()]);
        assert_ne!(caller_id, std::thread::current().id());
    }

    #[test]
    fn a_dialog_that_starts_in_a_folder_is_shown_where_dialogs_are_shown_and_without_a_folder_is_the_plain_one() {
        let dialogs = fake(Some("/tmp/a.export"));
        let desktop = SystemDesktop { dialogs: dialogs.clone(), main_thread: None };
        assert_eq!(desktop.open_file_in("Open", &[], Some(Path::new("/tmp"))), Some(PathBuf::from("/tmp/a.export")));
        assert_eq!(desktop.open_file_in("Open", &[], None), Some(PathBuf::from("/tmp/a.export")));
        assert_eq!(dialogs.asked_on.lock().unwrap().len(), 2);
    }

    #[test]
    fn a_cancelled_dialog_and_a_missing_event_loop_both_answer_none() {
        let cancelled = SystemDesktop { dialogs: fake(None), main_thread: None };
        assert_eq!(cancelled.open_file("Open", &[]), None);
        let no_loop = SystemDesktop { dialogs: fake(Some("/x")), main_thread: Some(Arc::new(|_| false)) };
        assert_eq!(no_loop.open_file("Open", &[]), None);
        // The loop ended before it ran the job: the job is dropped and the wait ends.
        let dropped = SystemDesktop {
            dialogs: fake(Some("/x")),
            main_thread: Some(Arc::new(|job| {
                drop(job);
                true
            })),
        };
        assert_eq!(dropped.pick_folder("Folder"), None);
    }
}
