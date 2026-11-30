//! Settings -> About: the version, the data folder, the licence with the notices of the libraries, and the update row. The update
//! operations are not wired yet: the row shows the "not available" text and its button stays off.
use super::transfer::call;
use crate::app::{s, with, Ctl};
use crate::desktop::SystemDesktop;
use crate::{AboutState, App};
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
const NOTICES_URL: &str = "https://github.com/divemost/finora/blob/main/THIRD_PARTY_NOTICES.md";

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
}

/// The page is opened: the version and the data folder come from `app.info`.
pub fn show(ctl: &Ctl, ui: &App) {
    ui.global::<AboutState>().set_update_hint(s(ctl.cat.tv("native.opNotPorted", &[("op", "update.check")])));
    call(ctl, "app.info", json!({}), |c, ui, res| {
        if let Ok(info) = res {
            c.show_about(ui, &info);
        }
    });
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

    #[test]
    fn the_version_carries_the_commit_when_there_is_one() {
        assert_eq!(version_text(&json!({ "version": "0.23.0", "commit": "native" })), "0.23.0 (native)");
        assert_eq!(version_text(&json!({ "version": "0.23.0", "commit": null })), "0.23.0");
        assert_eq!(version_text(&json!({ "version": "0.23.0", "commit": "" })), "0.23.0");
    }
}
