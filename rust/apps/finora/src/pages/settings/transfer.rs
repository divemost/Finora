//! Settings -> Transfer: export (`transfer.export`) and import (`transfer.pick`, `transfer.import`), and the import dialog that
//! "Restore a backup" (backups.rs) shares (ImportFlow.tsx with `replacing`). What the person types for the file (its password or
//! recovery key, the 2FA code, a new password) is secret: it goes to the operation and is wiped from the screen after every
//! answer, when the dialog closes and when the app locks; it is never logged and never in a toast.
//!
//! Not here: joining a sync folder or a WebDAV server from the dialog (Sync, `sync.pickJoin`), and the import on the first screen
//! of a new installation (Setup).
use crate::app::{s, with, Ctl};
use crate::errors::Ctx;
use crate::view::Res;
use crate::{App, TransferState};
use kb_service::AppEvent;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

thread_local! {
    /// The token of the file that was picked (the operations never see its path again).
    static TOKEN: RefCell<String> = const { RefCell::new(String::new()) };
}

pub fn wire(ctl: &Rc<Ctl>, ui: &App) {
    let st = ui.global::<TransferState>();
    st.on_export(|| with(|c| c.export_data()));
    st.on_import_open(|| with(|c| c.open_import(&c.cat.t("transfer.import"))));
    st.on_choose_file(|| with(|c| c.choose_import_file()));
    st.on_fields_edited(|| with(|c| c.import_fields_edited()));
    st.on_new_password_edited(|t| with(|c| c.import_new_password_edited(&t)));
    st.on_toggle_recovery(|| with(|c| c.import_toggle_recovery()));
    st.on_submit(|| with(|c| c.submit_import()));
    st.on_cancel(|| with(|c| c.close_import()));
    st.on_notice_done(|| with(|c| c.import_done()));
    // A lock drops what was typed here (`pages::on_lock` only reaches Security).
    let sink = Mutex::new(ui.as_weak());
    ctl.service.subscribe(Arc::new(move |event| {
        if matches!(event, AppEvent::Locked { .. }) {
            let weak = sink.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let _ = weak.upgrade_in_event_loop(|ui| with(|c| c.close_import_in(&ui)));
        }
    }));
}

/// Nothing to set when Settings opens.
pub fn show(_ctl: &Ctl, _ui: &App) {}

pub fn on_data_changed(_ctl: &Rc<Ctl>, _ui: &App) {}

/// Runs an operation off the UI thread; `then` runs on it with the answer. A test has no event loop: its answers come back through
/// a queue the test empties (`testkit::hook::pump`).
pub(crate) fn call(ctl: &Ctl, op: &'static str, input: Value, then: impl FnOnce(&Rc<Ctl>, &App, Res) + Send + 'static) {
    #[cfg(test)]
    if crate::testkit::hook::active() {
        crate::testkit::hook::run(
            ctl.service.clone(),
            op,
            input,
            Box::new(move |res| {
                with(|c| {
                    if let Some(ui) = c.ui.upgrade() {
                        then(c, &ui, res)
                    }
                })
            }),
        );
        return;
    }
    ctl.run(op, input, then);
}

/// What the dialog shows of a picked file (`describeTransfer`): the answer of `transfer.pick` or `backup.pick`.
struct Picked {
    token: String,
    file_name: String,
    export: bool,
    created_at: String,
    has_password: bool,
    two_factor: bool,
    needs_new_password: bool,
}

impl Picked {
    fn parse(v: &Value) -> Option<Self> {
        Some(Self {
            token: v["token"].as_str()?.to_owned(),
            file_name: v["fileName"].as_str().unwrap_or("").to_owned(),
            export: v["kind"] == "export",
            created_at: v["createdAt"].as_str().unwrap_or("").to_owned(),
            has_password: v["hasPassword"].as_bool().unwrap_or(false),
            two_factor: v["twoFactor"].as_bool().unwrap_or(false),
            needs_new_password: v["needsNewPassword"].as_bool().unwrap_or(false),
        })
    }
}

/// Whether a recovery key is typed in full: 32 letters and digits of the key's alphabet, whatever the dashes and spaces.
fn recovery_key_complete(typed: &str) -> bool {
    typed.chars().filter(|c| matches!(c, 'A'..='Z' | 'a'..='z' | '2'..='7')).count() >= 32
}

/// The texts of the items an import left out, for the notice.
pub(crate) fn reset_notice(cat: &kb_i18n::Catalog, reset: &Value) -> Option<String> {
    let items: Vec<String> = reset.as_array()?.iter().filter_map(Value::as_str).map(|r| cat.t(&format!("transfer.reset.{r}"))).collect();
    (!items.is_empty()).then(|| cat.tv("transfer.resetNotice", &[("items", &items.join(", "))]))
}

impl Ctl {
    fn export_data(self: &Rc<Self>) {
        call(self, "transfer.export", json!({}), |c, _, res| match res {
            Ok(r) => {
                // A cancelled dialog answers `null`: nothing to say.
                if let Some(file) = r["file"].as_str() {
                    c.toast("success", c.cat.tv("transfer.exported", &[("file", file)]));
                }
            }
            Err(e) => c.toast("error", c.error_shown(&e)),
        });
    }

    /// The dialog opens at its first step, with nothing typed.
    pub(crate) fn open_import(&self, title: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.wipe_import(&ui);
        let st = ui.global::<TransferState>();
        st.set_dialog_title(s(title));
        st.set_step(s("choose"));
        st.set_dialog_open(true);
    }

    /// A file that was picked: the dialog asks for the login details it was made with.
    pub(super) fn show_picked(&self, ui: &App, picked: &Value) {
        let Some(p) = Picked::parse(picked) else { return };
        TOKEN.with(|t| *t.borrow_mut() = p.token);
        let st = ui.global::<TransferState>();
        self.wipe_import_fields(ui);
        let local = kb_service::to_local_iso(&p.created_at);
        let when = self.fmt.borrow().date_time(local.as_deref().unwrap_or(&p.created_at));
        st.set_file_name(s(p.file_name));
        st.set_file_info(s(format!("{} · {when}", self.cat.t(if p.export { "transfer.kindExport" } else { "transfer.kindBackup" }))));
        st.set_has_password(p.has_password);
        st.set_two_factor(p.two_factor);
        st.set_needs_new_password(p.needs_new_password);
        st.set_use_recovery(!p.has_password);
        st.set_step(s("login"));
        self.import_fields_edited();
    }

    fn choose_import_file(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<TransferState>().set_busy(true);
        call(self, "transfer.pick", json!({}), |c, ui, res| {
            ui.global::<TransferState>().set_busy(false);
            match res {
                // Cancelled in the file dialog: the first step stays.
                Ok(Value::Null) => {}
                Ok(picked) => c.show_picked(ui, &picked),
                Err(e) => c.toast("error", c.error_shown(&e)),
            }
        });
    }

    fn import_fields_edited(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<TransferState>();
        let credentials = if st.get_use_recovery() {
            recovery_key_complete(&st.get_recovery_key())
        } else {
            !st.get_password().is_empty() && (!st.get_two_factor() || st.get_code().chars().count() == 6)
        };
        let new_password = !st.get_needs_new_password() || (st.get_strength() >= 4 && st.get_new_a() == st.get_new_b());
        st.set_can_submit(credentials && new_password);
        st.set_error(s(""));
    }

    fn import_new_password_edited(&self, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<TransferState>();
        let (strength, word, rules) = self.strength_view(text);
        st.set_strength(strength);
        st.set_strength_text(word);
        st.set_rules(ModelRc::new(VecModel::from(rules)));
        self.import_fields_edited();
    }

    fn import_toggle_recovery(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<TransferState>();
        st.set_use_recovery(!st.get_use_recovery());
        st.set_password(s(""));
        st.set_code(s(""));
        st.set_recovery_key(s(""));
        self.import_fields_edited();
    }

    fn submit_import(self: &Rc<Self>) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<TransferState>();
        if !st.get_can_submit() || st.get_busy() {
            return;
        }
        let mut input = json!({ "token": TOKEN.with(|t| t.borrow().clone()) });
        if st.get_use_recovery() {
            input["recoveryKey"] = json!(st.get_recovery_key().as_str());
        } else {
            input["password"] = json!(st.get_password().as_str());
            if st.get_two_factor() {
                input["code"] = json!(st.get_code().as_str());
            }
        }
        if st.get_needs_new_password() {
            input["newPassword"] = json!(st.get_new_a().as_str());
        }
        // The old error goes first, so that the same one again is a change a screen reader announces.
        st.set_error(s(""));
        st.set_busy(true);
        call(self, "transfer.import", input, |c, ui, res| {
            let st = ui.global::<TransferState>();
            st.set_busy(false);
            // After every answer, whatever it was: the secrets are not kept on the screen.
            c.wipe_import_fields(ui);
            match res {
                Ok(r) => {
                    c.toast("success", c.cat.t("transfer.imported"));
                    match reset_notice(&c.cat, &r["reset"]) {
                        // The data is replaced by now: only "Continue" closes the dialog.
                        Some(text) => {
                            st.set_notice(s(text));
                            st.set_step(s("notice"));
                        }
                        None => c.import_done(),
                    }
                }
                Err(e) => {
                    c.import_fields_edited();
                    let ctx = Ctx::Import { two_factor: st.get_two_factor(), recovery: st.get_use_recovery() };
                    st.set_error(s(c.error_shown_in(ctx, &e)));
                }
            }
        });
    }

    /// The import is over: the dialog closes and the app takes up the new data (the status says it is unlocked, and the book is
    /// loaded again).
    fn import_done(self: &Rc<Self>) {
        if let Some(ui) = self.ui.upgrade() {
            self.close_import_in(&ui);
        }
        self.start();
    }

    pub(super) fn close_import(&self) {
        if let Some(ui) = self.ui.upgrade() {
            self.close_import_in(&ui);
        }
    }

    pub(super) fn close_import_in(&self, ui: &App) {
        self.wipe_import(ui);
        ui.global::<TransferState>().set_dialog_open(false);
    }

    fn wipe_import(&self, ui: &App) {
        self.wipe_import_fields(ui);
        TOKEN.with(|t| t.borrow_mut().clear());
        let st = ui.global::<TransferState>();
        st.set_busy(false);
        st.set_can_submit(false);
        st.set_error(s(""));
        st.set_notice(s(""));
        st.set_step(s("choose"));
    }

    fn wipe_import_fields(&self, ui: &App) {
        let st = ui.global::<TransferState>();
        st.set_password(s(""));
        st.set_code(s(""));
        st.set_recovery_key(s(""));
        st.set_new_a(s(""));
        st.set_new_b(s(""));
        let (strength, word, rules) = self.strength_view("");
        st.set_strength(strength);
        st.set_strength_text(word);
        st.set_rules(ModelRc::new(VecModel::from(rules)));
    }
}

#[cfg(test)]
mod tests;
