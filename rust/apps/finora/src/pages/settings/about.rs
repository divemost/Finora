//! Settings -> About: the version, the data folder, the licence with the notices of the libraries, and the updates (Update.tsx and
//! AboutSection.tsx): check, download with its progress, install and restart, what went wrong in the person's language with its
//! code, and the folder with the update's logs. The words are chosen here from the status of the update service
//! (`update.changed`); the folder of the logs is opened by the service, the screen never names a path.
use super::transfer::call;
use crate::app::{s, with, Ctl};
use crate::desktop::SystemDesktop;
use crate::errors::update_error_view;
use crate::format::Formats;
use crate::{AboutState, App};
use kb_i18n::Catalog;
use kb_service::Desktop;
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

/// The notices of the libraries, as the release packages carry them next to the program.
const NOTICES_FILE: &str = "THIRD-PARTY-NOTICES.txt";
/// Where they are read when the file is not there (a build that is not a release package).
const NOTICES_URL: &str = "https://github.com/divemost/Finora/blob/main/THIRD_PARTY_NOTICES.md";

thread_local! {
    /// What opens the notices (a test stands in for the system).
    static DESKTOP: RefCell<Arc<dyn Desktop>> = RefCell::new(Arc::new(SystemDesktop::new()));
}

/// A test puts its own desktop in the place of the system's.
#[cfg(test)]
pub(super) fn use_desktop(desktop: Arc<dyn Desktop>) {
    DESKTOP.with(|d| *d.borrow_mut() = desktop);
}

/// Opens a web address in the browser; `true` when it worked.
pub(crate) fn open_url(url: &str) -> bool {
    let desktop = DESKTOP.with(|d| d.borrow().clone());
    desktop.open_url(url)
}

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let about = ui.global::<AboutState>();
    about.on_open_notices(|| with(|c| c.open_notices()));
    about.on_open_log_folder(|| with(|c| c.open_log_folder()));
    about.on_save_log(|| with(|c| c.save_log()));
    about.on_check_update(|| with(|c| c.update_call("update.check")));
    about.on_download_update(|| with(|c| c.update_call("update.download")));
    about.on_install_update(|| with(|c| c.update_call("update.install")));
    about.on_open_update_page(|| with(|c| c.update_open("update.openPage", None)));
    about.on_open_update_log(|| with(|c| c.update_open("update.openLogs", Some("settings.logFolderFailed"))));
}

/// The page is opened: the version and the data folder come from `app.info`, the update row from `update.status`.
pub fn show(ctl: &Ctl, _ui: &App) {
    call(ctl, "app.info", json!({}), |c, ui, res| {
        if let Ok(info) = res {
            c.show_about(ui, &info);
        }
    });
    call(ctl, "update.status", json!({}), |c, ui, res| {
        if let Ok(status) = res {
            c.show_update(ui, &status);
        }
    });
}

/// `update.changed`: the service says what the update is doing (progress comes a few times a second).
pub fn on_update(ctl: &Ctl, ui: &App, status: &Value) {
    ctl.show_update(ui, status);
}

/// What the update row shows for a status of the update service.
#[derive(Debug, Default, PartialEq)]
struct UpdateView {
    /// Under the label: what the update is doing.
    hint: String,
    /// The error, in the person's language with its code line (empty: none).
    warn: String,
    /// 0..=1 while downloading, else negative (no bar).
    progress: f32,
    can_check: bool,
    /// The button of the next step: "download" (also to try again), "install", or "" for none.
    action: &'static str,
    action_text: String,
    /// The program is getting ready to close, or closing: nothing may be clicked.
    busy: bool,
    /// The release page has more to say (a version is waiting).
    page: bool,
    /// The update left logs (the status names the folder, the service opens it).
    logs: bool,
}

/// "90 MB" (`mb` of Update.tsx).
fn size_text(bytes: Option<u64>) -> String {
    bytes.map(|b| format!("{} MB", ((b as f64 / 1_000_000.0).round() as u64).max(1))).unwrap_or_default()
}

/// `UpdateRow` of AboutSection.tsx and the buttons of `UpdateModal` for `status`.
fn update_view(cat: &Catalog, fmt: &Formats, status: &Value) -> UpdateView {
    let text = |key: &str| status[key].as_str().unwrap_or_default();
    let (state, kind) = (text("state"), text("kind"));
    let latest = text("latest");
    let supported = status["supported"].as_bool().unwrap_or(false);
    let restart = kind == "msi" || kind == "appimage";
    let percent = ((status["progress"].as_f64().unwrap_or(0.0) * 100.0).round() as i64).clamp(0, 100).to_string();
    let when = status["lastCheckedAt"].as_str().filter(|t| !t.is_empty()).map(|at| {
        let local = kb_service::to_local_iso(at);
        fmt.date_time(local.as_deref().unwrap_or(at))
    });
    let mut v = UpdateView { progress: -1.0, ..UpdateView::default() };
    if !supported {
        v.hint = cat.t("update.devOnly");
        return v;
    }
    v.can_check = !["checking", "downloading", "preparing", "installing"].contains(&state);
    v.busy = state == "preparing" || state == "installing";
    v.page = !latest.is_empty() && ["available", "ready", "error"].contains(&state);
    v.hint = match state {
        "checking" => cat.t("update.checking"),
        "downloading" => {
            v.progress = status["progress"].as_f64().unwrap_or(0.0).clamp(0.0, 1.0) as f32;
            cat.tv("update.downloading", &[("percent", &percent), ("size", &size_text(status["sizeBytes"].as_u64()))])
        }
        "ready" if restart => format!(
            "{}{}",
            cat.t("update.readyRestart"),
            if kind == "msi" { format!(" {}", cat.t("update.bridgesNote")) } else { String::new() }
        ),
        "ready" => cat.t(&format!("update.ready.{kind}")),
        "preparing" => cat.t("update.preparing"),
        "installing" => cat.t("update.installing"),
        "opened" => cat.t(&format!("update.opened.{kind}")),
        "available" if kind.is_empty() => {
            format!("{} {}", cat.tv("native.about.updateAvailable", &[("version", latest)]), cat.t("update.noFile"))
        }
        "available" => cat.tv("native.about.updateAvailable", &[("version", latest)]),
        "none" if when.is_some() => cat.tv("update.upToDate", &[("when", when.as_deref().unwrap_or_default())]),
        _ => cat.t("native.about.updateIdle"),
    };
    if state == "error" || status["errorCode"].is_string() {
        let code = text("errorCode");
        v.warn = update_error_view(cat, if code.is_empty() { "op.failed" } else { code }, &status["errorVars"]).shown(cat);
    }
    v.logs = status["logDir"].is_string();
    match state {
        "available" | "error" if !kind.is_empty() && status["errorCode"].as_str() != Some("update.no_checksum") => {
            v.action = "download";
            v.action_text = if state == "error" {
                cat.t("update.retry")
            } else if let Some(bytes) = status["sizeBytes"].as_u64() {
                cat.tv("update.downloadSize", &[("size", &size_text(Some(bytes)))])
            } else {
                cat.t("update.download")
            };
        }
        "ready" | "preparing" => {
            v.action = "install";
            v.action_text = cat.t(if restart { "update.installRestart" } else { "update.openInstaller" });
        }
        _ => {}
    }
    v
}

pub fn on_data_changed(_ctl: &Rc<Ctl>, _ui: &App) {}

/// The version as the Electron page shows it: with the commit when there is one.
fn version_text(info: &Value) -> String {
    let version = info["version"].as_str().unwrap_or("");
    match info["commit"].as_str().filter(|c| !c.is_empty()) {
        Some(commit) => format!("{version} ({commit})"),
        None => version.to_owned(),
    }
}

/// The notices file next to the program, when there is one.
fn notices_file() -> Option<PathBuf> {
    let file = std::env::current_exe().ok()?.parent()?.join(NOTICES_FILE);
    file.is_file().then_some(file)
}

impl Ctl {
    fn show_update(&self, ui: &App, status: &Value) {
        let v = update_view(&self.cat, &self.fmt.borrow(), status);
        let st = ui.global::<AboutState>();
        st.set_update_hint(s(v.hint));
        st.set_update_warn(s(v.warn));
        st.set_update_progress(v.progress);
        st.set_update_can_check(v.can_check);
        st.set_update_action(s(v.action));
        st.set_update_action_text(s(v.action_text));
        st.set_update_busy(v.busy);
        st.set_update_page(v.page);
        st.set_update_logs(v.logs);
    }

    /// An update step the person asked for (check, download, install). The service answers with the status, and with the same
    /// through `update.changed` while it works; a refusal is also a toast with its code.
    fn update_call(&self, op: &'static str) {
        call(self, op, json!({}), |c, ui, res| match res {
            Ok(status) => c.show_update(ui, &status),
            Err(e) => c.toast("error", c.error_shown(&e)),
        });
    }

    /// An operation that opens something outside the app (`update.openPage`, `update.openLogs`); `failed` is the text key for
    /// "it could not be opened".
    fn update_open(&self, op: &'static str, failed: Option<&'static str>) {
        call(self, op, json!({}), move |c, _, res| match res {
            Ok(r) if r["ok"].as_bool() == Some(false) => {
                if let Some(key) = failed {
                    c.toast("error", c.cat.t(key));
                }
            }
            Ok(_) => {}
            Err(e) => c.toast("error", c.error_shown(&e)),
        });
    }

    fn show_about(&self, ui: &App, info: &Value) {
        let st = ui.global::<AboutState>();
        st.set_version(s(self.cat.tv("settings.version", &[("version", &version_text(info))])));
        st.set_data_dir(s(info["dataDir"].as_str().unwrap_or("")));
    }

    fn open_notices(&self) {
        let desktop = DESKTOP.with(|d| d.borrow().clone());
        let opened = match notices_file() {
            Some(file) => desktop.open_path(&file),
            None => desktop.open_url(NOTICES_URL),
        };
        if !opened {
            self.toast("error", self.cat.t("native.about.noticesFailed"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::Formats;

    fn en() -> (Catalog, Formats) {
        (Catalog::new("en"), Formats::from_json(&json!({})))
    }

    fn view(status: Value) -> UpdateView {
        let (cat, fmt) = en();
        let mut full = json!({ "state": "idle", "current": "0.1.0", "latest": null, "kind": null, "sizeBytes": null, "progress": 0,
            "error": null, "errorCode": null, "errorVars": null, "logDir": null, "lastCheckedAt": null, "supported": true });
        full.as_object_mut().unwrap().extend(status.as_object().unwrap().clone());
        update_view(&cat, &fmt, &full)
    }

    #[test]
    fn the_update_row_follows_the_state_of_the_update() {
        let (cat, _) = en();
        let dev = view(json!({ "supported": false }));
        assert_eq!((dev.hint.as_str(), dev.can_check, dev.action), (cat.t("update.devOnly").as_str(), false, ""));
        let idle = view(json!({}));
        assert!(idle.can_check && idle.action.is_empty() && idle.warn.is_empty() && idle.progress < 0.0 && !idle.logs);
        assert!(!view(json!({ "state": "checking" })).can_check);
        let available = view(json!({ "state": "available", "latest": "0.2.0", "kind": "msi", "sizeBytes": 90_000_000u64 }));
        assert_eq!((available.action, available.action_text.as_str()), ("download", "Download (90 MB)"));
        assert!(available.page && available.hint.contains("0.2.0"));
        let no_file = view(json!({ "state": "available", "latest": "0.2.0" }));
        assert!(no_file.action.is_empty() && no_file.hint.contains(&cat.t("update.noFile")));
        let downloading =
            view(json!({ "state": "downloading", "latest": "0.2.0", "kind": "msi", "sizeBytes": 90_000_000u64, "progress": 0.4 }));
        assert!((downloading.progress - 0.4).abs() < 1e-6 && !downloading.can_check);
        assert!(downloading.hint.contains("40%") && downloading.hint.contains("90 MB"), "{}", downloading.hint);
        let ready = view(json!({ "state": "ready", "latest": "0.2.0", "kind": "msi" }));
        assert_eq!((ready.action, ready.action_text.as_str()), ("install", "Install and restart"));
        assert!(!ready.busy && view(json!({ "state": "preparing", "latest": "0.2.0", "kind": "msi" })).busy);
        let deb = view(json!({ "state": "ready", "latest": "0.2.0", "kind": "deb" }));
        assert_eq!(deb.action_text, cat.t("update.openInstaller"));
        let none = view(json!({ "state": "none", "lastCheckedAt": "2026-11-14T10:00:00.000Z" }));
        assert!(none.hint.starts_with("You have the latest version"), "{}", none.hint);
    }

    #[test]
    fn an_update_error_shows_its_text_and_code_and_offers_the_log_folder_and_a_new_try() {
        let failed = view(json!({
            "state": "error", "latest": "0.2.0", "kind": "msi", "errorCode": "update.helper_timeout", "errorVars": {},
            "error": "English for the log", "logDir": "/data/updates"
        }));
        assert!(failed.warn.contains("did not respond in time") && failed.warn.ends_with("Error code: UPD-014"), "{}", failed.warn);
        assert!(!failed.warn.contains("English for the log"));
        assert!(failed.logs && failed.page);
        assert_eq!((failed.action, failed.action_text.as_str()), ("download", "Try again"));
        let msi = view(
            json!({ "state": "error", "latest": "0.2.0", "errorCode": "update.msi_failed", "errorVars": { "version": "0.2.0", "exitCode": "1603" }}),
        );
        assert!(msi.warn.contains("0.2.0") && msi.warn.contains("1603") && msi.warn.contains("UPD-024"), "{}", msi.warn);
        // A failed check has nothing to download again.
        let check = view(json!({ "state": "error", "errorCode": "update.check_failed", "errorVars": {} }));
        assert!(check.action.is_empty() && check.warn.contains("UPD-028") && check.can_check && !check.logs);
    }

    /// The page against the real service and a recorded GitHub: Check now finds a release and offers the download; a GitHub that
    /// answers 503 is said with its code.
    #[test]
    fn check_now_offers_the_download_and_a_failed_check_says_why() {
        use crate::pages::assistant::tests::Harness;
        use kb_service::Recorded;
        crate::testkit::run(|| {
            let api = "https://api.github.com/repos/divemost/Finora/releases/latest";
            // The file of every platform and architecture: the page offers the one of the machine the test runs on.
            let names = [
                "Finora-0.31.0-win-x64.msi",
                "Finora-0.31.0-win-arm64.msi",
                "Finora-0.31.0-mac-x64.dmg",
                "Finora-0.31.0-mac-arm64.dmg",
                "Finora-0.31.0-x86_64.AppImage",
                "Finora-0.31.0-arm64.AppImage",
                "finora_0.31.0_amd64.deb",
                "finora_0.31.0_arm64.deb",
            ];
            let assets: Vec<Value> = names
            .iter()
            .map(|name| json!({ "name": name, "size": 5_000_000, "browser_download_url": format!("https://github.com/divemost/Finora/releases/download/v0.31.0/{name}") }))
            .collect();
            let release = json!({
                "tag_name": "v0.31.0", "html_url": "https://github.com/divemost/Finora/releases/tag/v0.31.0", "body": "", "draft": false,
                "prerelease": false, "assets": assets
            });
            // The release's signed manifest (TEST-ONLY key), which the check reads before it offers anything.
            let base = "https://github.com/divemost/Finora/releases/download/v0.31.0";
            // It lists the file of every platform, so the page offers a download on whichever machine the test runs.
            let lines: String = names.iter().map(|name| format!("file {} 5000000 {name}\n", "ab".repeat(32))).collect();
            let manifest = format!("finora-update 1\nversion 0.31.0\n{lines}");
            let key = kb_update::signing::PrivateKey::test_only();
            let signature = String::from_utf8(key.sign_manifest(manifest.as_bytes()).unwrap()).unwrap();
            let mut release = release;
            for file in ["finora-update.txt", "finora-update.txt.minisig"] {
                release["assets"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({ "name": file, "size": 1, "browser_download_url": format!("{base}/{file}") }));
            }
            let h = Harness::with_update_keys(
                vec![
                    Recorded::new(api, 503, ""),
                    Recorded::new(api, 200, &release.to_string()),
                    Recorded::new(&format!("{base}/finora-update.txt"), 200, &manifest),
                    Recorded::new(&format!("{base}/finora-update.txt.minisig"), 200, &signature),
                ],
                "light",
                "en",
                Some(vec![key.public()]),
            );
            h.ui.global::<crate::ShellState>().set_page("settings".into());
            crate::pages::show(&h.ctl, &h.ui, "settings");
            let st = h.ui.global::<AboutState>();
            h.settle("the status", |_| st.get_update_can_check() && !st.get_update_hint().is_empty());
            assert!(st.get_update_action().is_empty() && st.get_update_warn().is_empty());
            st.invoke_check_update();
            h.settle("the failed check", |_| st.get_update_warn().contains("UPD-003"));
            assert!(st.get_update_warn().ends_with("Error code: UPD-003"), "{}", st.get_update_warn());
            st.invoke_check_update();
            h.settle("the release", |_| st.get_update_action() == "download");
            assert_eq!(st.get_update_action_text(), "Download (5 MB)");
            assert!(st.get_update_hint().contains("0.31.0") && st.get_update_warn().is_empty() && st.get_update_page());
        });
    }

    #[test]
    fn the_version_carries_the_commit_when_there_is_one() {
        assert_eq!(version_text(&json!({ "version": "0.23.0", "commit": "native" })), "0.23.0 (native)");
        assert_eq!(version_text(&json!({ "version": "0.23.0", "commit": null })), "0.23.0");
        assert_eq!(version_text(&json!({ "version": "0.23.0", "commit": "" })), "0.23.0");
    }
}
