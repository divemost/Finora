//! The report dialog, the About rows and the Report button of error toasts, against the real core in a temporary folder, driven
//! through the callbacks of the globals the way the controls call them. There is no event loop in a test: the answers of the
//! background calls come back through the queue of `hook` (`pump`), and the delay of the preview is skipped by asking for it
//! (`refresh_report`). All data is invented. Also here, ignored by default: the screenshots (`REPORT_SHOTS=dir`).
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::testkit::hook;
use crate::{AboutState, App, DateCheck, ErrorReport, ReportState, Rules, ShellState};
use kb_service::{AppError, AppService, CoreService, DesktopCall, FakeDesktop, NoHttp};
use slint::{ComponentHandle, Model};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

/// 2026-11-14T10:00:00Z: the clock of the service stands still here.
const NOW_MS: i64 = 1_794_650_400_000;
/// The shared fixture of the redaction tests, as one line of text.
const PRIVATE: &str = "Failed for 'Albert Heijn' NL91ABNA0417164300 jan.jansen@example.org";

struct Harness {
    ui: App,
    ctl: Rc<Ctl>,
    desktop: Arc<FakeDesktop>,
    _dir: tempfile::TempDir,
}

impl Harness {
    fn new(theme: &str, answers: Vec<Option<PathBuf>>) -> Self {
        let dir = tempfile::tempdir().expect("dir");
        let desktop = Arc::new(FakeDesktop::new(answers));
        let service = Arc::new(CoreService::scenario(dir.path().join("data"), NOW_MS, desktop.clone(), Arc::new(NoHttp)).expect("service"));
        let _window = crate::testkit::window();
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: theme.into(), language: "en".into(), ..Prefs::default() };
        let cfg = Config {
            data_dir: dir.path().join("app"),
            today: (2026, 11, 14),
            #[cfg(feature = "dev-start")]
            fake_device: false,
            caption_inset: 148.0,
            device_in_service: false,
        };
        let svc: Arc<dyn AppService> = service;
        let ctl = Ctl::attach(&ui, svc, cfg, &prefs);
        hook::install();
        Self { ui, ctl, desktop, _dir: dir }
    }

    fn open_settings(&self) {
        crate::pages::show(&self.ctl, &self.ui, "settings");
        self.ui.global::<ShellState>().set_page("settings".into());
        self.ui.set_screen("shell".into());
        hook::pump();
    }

    fn messages(&self) -> Vec<String> {
        let plain = self.ui.get_toasts();
        let with_button = self.ui.get_action_toasts();
        let mut all: Vec<String> = (0..plain.row_count()).filter_map(|i| plain.row_data(i)).map(|t| t.message.to_string()).collect();
        all.extend((0..with_button.row_count()).filter_map(|i| with_button.row_data(i)).map(|t| t.message.to_string()));
        all
    }
}

fn denied() -> AppError {
    AppError::new("auth.device_failed", "The device check failed.")
}

#[test]
fn the_about_rows_open_the_log_folder_and_save_the_log() {
    crate::testkit::run(|| {
        let target = tempfile::tempdir().unwrap();
        let file = target.path().join("log.txt");
        let h = Harness::new("light", vec![Some(file.clone()), None]);
        h.open_settings();
        let about = h.ui.global::<AboutState>();
        about.invoke_open_log_folder();
        hook::pump();
        let calls = h.desktop.calls();
        assert!(matches!(calls.as_slice(), [DesktopCall::OpenPath(p)] if p.ends_with("logs")), "{calls:?} {:?}", h.messages());
        about.invoke_save_log();
        hook::pump();
        assert!(std::fs::read_to_string(&file).unwrap().starts_with("Finora "));
        assert_eq!(h.messages(), vec!["Log saved.".to_owned()]);
        // Cancelled in the dialog: no toast.
        about.invoke_save_log();
        hook::pump();
        assert_eq!(h.messages().len(), 1);
    });
}

#[test]
fn the_about_page_names_its_rows_with_texts_that_exist_in_every_language() {
    let page = include_str!("../../ui/pages/settings/about.slint");
    for key in ["settings.log", "settings.openLogFolder", "settings.saveLog", "settings.reportProblem", "settings.reportProblemButton"] {
        assert!(page.contains(&format!("Tx.tr(\"{key}\")")), "{key} is not on the About page");
    }
    for lang in kb_i18n::LANGUAGES {
        let cat = kb_i18n::Catalog::new(lang);
        for key in [
            "settings.log",
            "settings.logHint",
            "settings.reportProblemHint",
            "report.title",
            "report.intro",
            "report.public",
            "report.what",
            "report.whatWarning",
            "report.contents",
            "report.save",
            "report.github",
            "report.action",
            "report.reportThis",
            "report.saved",
            "report.openFailed",
        ] {
            let text = cat.t(key);
            assert_ne!(text, key, "{lang} {key}");
            assert!(!text.to_lowercase().contains("finora") && !text.to_lowercase().contains("kasboek"), "{lang} {key} names the app");
        }
    }
}

#[test]
fn the_dialog_shows_the_report_follows_the_text_and_saves_and_reports_without_the_text() {
    crate::testkit::run(|| {
        let target = tempfile::tempdir().unwrap();
        let file = target.path().join("report.txt");
        let h = Harness::new("light", vec![Some(file.clone())]);
        h.open_settings();
        h.ui.global::<ErrorReport>().invoke_open("AUTH-013".into());
        hook::pump();
        let state = h.ui.global::<ReportState>();
        assert!(state.get_open(), "{}", state.get_failure());
        let preview = state.get_preview().to_string();
        assert!(preview.contains("Code: AUTH-013") && preview.contains("Finora "), "{preview}");
        assert!(preview.contains("(nothing written)"));
        // The person writes: the preview follows, filtered.
        state.set_what(PRIVATE.into());
        state.invoke_edited();
        h.ctl.refresh_report();
        hook::pump();
        let preview = state.get_preview().to_string();
        assert!(preview.contains("Failed for [text] [iban] [email]"), "{preview}");
        for value in ["Heijn", "NL91", "jan.jansen"] {
            assert!(!preview.contains(value), "{value}");
        }
        state.invoke_save();
        hook::pump();
        let saved = std::fs::read_to_string(&file).unwrap();
        assert_eq!(saved, preview);
        assert_eq!(h.messages(), vec![h.ctl.cat.t("report.saved")]);
        state.invoke_github();
        hook::pump();
        let Some(DesktopCall::OpenUrl(url)) = h.desktop.calls().into_iter().last() else { panic!("no address") };
        assert!(
            url.starts_with("https://github.com/divemost/Finora/issues/new?template=problem-report.yml&") && url.contains("code=AUTH-013")
        );
        assert!(url.len() <= 1500 && !url.contains("Heijn") && !url.contains("Failed"));
        // Closing forgets the text and tells the button that opened the dialog to take the focus back.
        let closed = h.ui.global::<ErrorReport>().get_closed();
        state.invoke_close();
        assert!(!state.get_open() && state.get_what().is_empty());
        assert_eq!(h.ui.global::<ErrorReport>().get_closed(), closed + 1);
    });
}

#[test]
fn an_error_toast_with_a_code_offers_report_and_stays_until_closed() {
    crate::testkit::run(|| {
        let h = Harness::new("light", vec![]);
        h.open_settings();
        let text = h.ctl.error_shown(&denied());
        h.ctl.toast("error", text.clone());
        let toasts = h.ui.get_action_toasts();
        assert_eq!(toasts.row_count(), 1);
        let toast = toasts.row_data(0).unwrap();
        assert_eq!((toast.tone.as_str(), toast.action.as_str(), toast.message.as_str()), ("error", "Report", text.as_str()));
        assert_eq!(h.ui.get_toasts().row_count(), 0);
        // Its button opens the report for that error, and the toast is gone.
        h.ui.invoke_toast_action(toast.id);
        hook::pump();
        assert_eq!(h.ui.get_action_toasts().row_count(), 0);
        assert!(h.ui.global::<ReportState>().get_open());
        assert!(h.ui.global::<ReportState>().get_preview().contains("Code: AUTH-005"), "{}", h.ui.global::<ReportState>().get_failure());
        // While the dialog is open an error is a plain toast: the button would be out of reach.
        h.ctl.toast("error", text);
        assert_eq!((h.ui.get_toasts().row_count(), h.ui.get_action_toasts().row_count()), (1, 0));
    });
}

#[test]
fn errors_without_a_code_and_other_toasts_stay_as_they_were() {
    crate::testkit::run(|| {
        let h = Harness::new("light", vec![]);
        h.ctl.toast("error", "The notices could not be opened.".into());
        h.ctl.toast("success", "Saved.".into());
        assert_eq!((h.ui.get_toasts().row_count(), h.ui.get_action_toasts().row_count()), (2, 0));
        let code = h.ui.global::<ErrorReport>().invoke_code_in("Something went wrong.\nCode: AUTH-013".into());
        assert_eq!(code, "AUTH-013");
        assert_eq!(h.ui.global::<ErrorReport>().invoke_code_in("UTF-800 is not a code".into()), "");
        assert_eq!(h.ui.global::<ErrorReport>().get_label(), "Report");
    });
}

/// The report dialog, light and dark (`REPORT_SHOTS=dir`).
#[test]
#[ignore = "writes screenshots: needs REPORT_SHOTS"]
fn screenshots() {
    use kb_ui::shot;
    crate::testkit::run(|| {
        let Ok(dir) = std::env::var("REPORT_SHOTS") else { return };
        for theme in ["light", "dark"] {
            let h = Harness::new(theme, vec![]);
            h.ctl.set_theme(&h.ui, theme == "dark");
            h.open_settings();
            let logs = h._dir.path().join("data").join("logs");
            std::fs::create_dir_all(&logs).unwrap();
            let line = serde_json::json!({ "t": "2026-11-14T09:58:00.000Z", "lvl": "warn", "area": "ipc", "code": "AUTH-013", "id": "auth.failed", "op": "auth.unlock", "msg": "The password is incorrect." });
            std::fs::write(logs.join("app.log"), line.to_string() + "\n").unwrap();
            h.ui.global::<ErrorReport>().invoke_open("AUTH-013".into());
            hook::pump();
            h.ui.global::<ReportState>().set_what("I typed my password and it said it was wrong.".into());
            h.ctl.refresh_report();
            hook::pump();
            let window = crate::testkit::window();
            shot::open(&window, &h.ui, 1100, 820, 1.0);
            slint::platform::update_timers_and_animations();
            shot::write_png(&window, &PathBuf::from(&dir).join(format!("report-{theme}.png")));
            shot::open(&window, &h.ui, 640, 480, 1.0);
            slint::platform::update_timers_and_animations();
            shot::write_png(&window, &PathBuf::from(&dir).join(format!("report-{theme}-small.png")));
        }
    });
}
