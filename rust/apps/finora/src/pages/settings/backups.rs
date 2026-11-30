//! Settings -> Backups: the automatic backups, their folder, "Back up now", the list of backups and "Restore…" (`backup.*`).
//! A restore uses the import dialog of transfer.rs, with the backup's file prepared by `backup.pick` (the page never sends a path).
use super::transfer::call;
use crate::app::{s, with, Ctl};
use crate::{App, BackupRow, BackupsState};
use kb_service::AppEvent;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// The backups listed before "Show all".
const SHOWN: usize = 6;

#[derive(Default)]
struct State {
    /// `backup.list`, newest first.
    list: Vec<Value>,
    show_all: bool,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn wire(ctl: &Rc<Ctl>, ui: &App) {
    let st = ui.global::<BackupsState>();
    st.on_auto_toggled(|on| with(|c| c.backup_auto_toggled(on)));
    st.on_choose_folder(|| with(|c| c.backup_choose_folder()));
    st.on_open_folder(|| with(|c| c.backup_reveal_folder()));
    st.on_run_now(|| with(|c| c.backup_run_now()));
    st.on_restore(|i| with(|c| c.backup_restore(i as usize)));
    st.on_toggle_all(|| {
        with(|c| {
            STATE.with(|st| {
                let mut st = st.borrow_mut();
                st.show_all = !st.show_all;
            });
            if let Some(ui) = c.ui.upgrade() {
                c.show_backup_list(&ui);
            }
        })
    });
    // `backup.completed` (the scheduler made one) is not one of the events the window routes to the pages.
    let sink = Mutex::new(ui.as_weak());
    ctl.service.subscribe(Arc::new(move |event| {
        if matches!(event, AppEvent::BackupCompleted { .. }) {
            let weak = sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let _ = weak.upgrade_in_event_loop(|_| with(|c| c.reload_backups()));
        }
    }));
}

/// The page is opened: the status and the list are read.
pub fn show(ctl: &Ctl, _ui: &App) {
    ctl.reload_backups();
}

pub fn on_data_changed(ctl: &Rc<Ctl>, _ui: &App) {
    ctl.reload_backups();
}

/// "12 KB" (`kb` of BackupSection.tsx).
fn size_text(bytes: u64) -> String {
    format!("{} KB", ((bytes as f64 / 1024.0).round() as u64).max(1))
}

impl Ctl {
    pub(crate) fn reload_backups(&self) {
        call(self, "backup.status", json!({}), |c, ui, res| {
            if let Ok(status) = res {
                c.show_backup_status(ui, &status);
            }
        });
        call(self, "backup.list", json!({}), |c, ui, res| {
            if let Ok(list) = res {
                STATE.with(|st| st.borrow_mut().list = list.as_array().cloned().unwrap_or_default());
                c.show_backup_list(ui);
            }
        });
    }

    fn show_backup_status(&self, ui: &App, status: &Value) {
        let st = ui.global::<BackupsState>();
        let folder = status["folder"].as_str().unwrap_or("");
        st.set_auto_enabled(status["autoEnabled"].as_bool().unwrap_or(false));
        st.set_folder(s(folder));
        st.set_folder_text(s(if folder.is_empty() { self.cat.t("settings.noFolder") } else { folder.to_owned() }));
    }

    fn show_backup_list(&self, ui: &App) {
        let st = ui.global::<BackupsState>();
        let (list, all) = STATE.with(|st| {
            let st = st.borrow();
            (st.list.clone(), st.show_all)
        });
        let fmt = self.fmt.borrow();
        let rows: Vec<BackupRow> = list
            .iter()
            .take(if all { usize::MAX } else { SHOWN })
            .map(|b| {
                let at = b["createdAt"].as_str().unwrap_or("");
                let local = kb_service::to_local_iso(at);
                let tier = b["tier"].as_str().unwrap_or("recent");
                BackupRow {
                    when: s(fmt.date_time(local.as_deref().unwrap_or(at))),
                    tier: s(self.cat.t(&format!("settings.tier.{tier}"))),
                    recent: tier == "recent",
                    size: s(size_text(b["size"].as_u64().unwrap_or(0))),
                }
            })
            .collect();
        st.set_rows(ModelRc::new(VecModel::from(rows)));
        st.set_more_text(s(if list.len() <= SHOWN {
            String::new()
        } else if all {
            self.cat.t("settings.showFewer")
        } else {
            self.cat.tn("settings.showAllBackups", Some(list.len() as i64), &[])
        }));
    }

    /// The switch: turning it on without a folder asks for one first, and stays off when none is chosen.
    fn backup_auto_toggled(self: &Rc<Self>, on: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<BackupsState>().set_busy(true);
        if on && ui.global::<BackupsState>().get_folder().is_empty() {
            call(self, "backup.chooseFolder", json!({}), |c, _, res| match res {
                Ok(r) if r["folder"].is_string() => c.configure_backups(true),
                Ok(_) => c.backups_settled(),
                Err(e) => {
                    c.toast("error", c.error_shown(&e));
                    c.backups_settled();
                }
            });
        } else {
            self.configure_backups(on);
        }
    }

    fn configure_backups(self: &Rc<Self>, enabled: bool) {
        call(self, "backup.configureAuto", json!({ "enabled": enabled }), |c, _, res| {
            if let Err(e) = res {
                c.toast("error", c.error_shown(&e));
            }
            c.backups_settled();
        });
    }

    /// An action is over, whatever came of it: the page shows what the settings say now (`run` of BackupSection.tsx).
    fn backups_settled(&self) {
        if let Some(ui) = self.ui.upgrade() {
            ui.global::<BackupsState>().set_busy(false);
        }
        self.reload_backups();
    }

    fn backup_choose_folder(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<BackupsState>().set_busy(true);
        call(self, "backup.chooseFolder", json!({}), |c, _, res| {
            if let Err(e) = res {
                c.toast("error", c.error_shown(&e));
            }
            c.backups_settled();
        });
    }

    fn backup_reveal_folder(self: &Rc<Self>) {
        call(self, "backup.revealFolder", json!({}), |c, _, res| {
            if let Err(e) = res {
                c.toast("error", c.error_shown(&e));
            }
        });
    }

    fn backup_run_now(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<BackupsState>().set_busy(true);
        call(self, "backup.runNow", json!({}), |c, _, res| {
            match res {
                Ok(r) => c.toast("success", c.cat.tv("settings.backupSaved", &[("file", r["file"].as_str().unwrap_or(""))])),
                Err(e) => c.toast("error", c.error_shown(&e)),
            }
            c.backups_settled();
        });
    }

    /// "Restore…" of a row: the file is prepared, then the dialog asks for its login details.
    fn backup_restore(self: &Rc<Self>, index: usize) {
        let name = STATE.with(|st| st.borrow().list.get(index).and_then(|b| b["name"].as_str().map(str::to_owned)));
        let Some(name) = name else { return };
        call(self, "backup.pick", json!({ "name": name }), |c, ui, res| match res {
            Ok(picked) => {
                c.open_import(&c.cat.t("settings.restoreTitle"));
                c.show_picked(ui, &picked);
            }
            Err(e) => {
                c.toast("error", c.error_shown(&e));
                c.reload_backups();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::size_text;

    #[test]
    fn a_size_is_in_whole_kilobytes_and_at_least_one() {
        assert_eq!(size_text(0), "1 KB");
        assert_eq!(size_text(1023), "1 KB");
        assert_eq!(size_text(12 * 1024 + 300), "12 KB");
    }
}
