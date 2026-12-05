//! Move from Kasboek (`ui/move.slint`), and the import of a file of this app on the first screen. The steps are the same on the
//! Setup screen (first start) and in the dialog over Settings; only where they are drawn differs. A file is picked with
//! `transfer.movePick` (a file of the old app, or one of this app), opened with `transfer.move` (one job: open, check, seal again,
//! safety copy, replace) or, for a file of this app, `transfer.import`. What the person types for the file is secret: it goes to
//! the operation and is wiped from the screen after every answer, when the flow ends and when the app locks. The new recovery key
//! travels as a `Zeroizing` string and leaves the screen and this controller with "Continue", or with a lock.
//!
//! Errors are shown inline with their code line. A file that cannot be used (not an export, damaged, too new, too costly, gone)
//! turns the primary button into "Choose file…"; a wrong password or code keeps the file and asks again.
use crate::app::{s, with, Ctl};
use crate::errors::{Ctx, ErrorView};
use crate::pages::settings::transfer::{call, reset_notice};
use crate::{App, Lock, MoveState, SettingsState, SetupState};
use kb_core::error_codes::public;
use kb_service::AppError;
use kb_session::time::parse_iso;
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::rc::Rc;
use zeroize::Zeroizing;

#[derive(Default)]
struct Flow {
    /// The token of the file that was picked (the operations never see its path).
    token: String,
    /// A file of the old app (else one of this app).
    legacy: bool,
    /// The flow runs in the dialog over Settings (else on the Setup screen).
    dialog: bool,
    /// The file needs a new password here (the pick said so, or the old one was refused).
    needs_new_pick: bool,
    weak: bool,
    /// Counts up when the flow is wiped: an answer of an earlier flow is dropped.
    generation: u64,
}

thread_local! {
    static FLOW: RefCell<Flow> = RefCell::new(Flow::default());
    /// The toast about the key that was never saved was shown: making a new key in Security clears the pending mark.
    static KEY_TOAST: RefCell<bool> = const { RefCell::new(false) };
}

fn generation() -> u64 {
    FLOW.with(|f| f.borrow().generation)
}

/// Whether the answer of a call belongs to the flow that asked.
fn current(generation_then: u64) -> bool {
    generation() == generation_then
}

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let st = ui.global::<MoveState>();
    st.on_open(|| with(|c| c.move_open_dialog()));
    st.on_choose(|safety| with(|c| c.move_choose(safety)));
    st.on_fields_edited(|| with(|c| c.move_fields_edited()));
    st.on_new_password_edited(|t| with(|c| c.move_new_password_edited(&t)));
    st.on_toggle_recovery(|| with(|c| c.move_toggle_recovery()));
    st.on_submit(|| with(|c| c.move_submit()));
    st.on_cancel(|| with(|c| c.move_cancel()));
    st.on_back(|| with(|c| c.move_back()));
    st.on_finish(|| with(|c| c.move_finish()));
    let setup = ui.global::<SetupState>();
    setup.on_move_clicked(|| with(|c| c.move_enter_setup()));
    setup.on_import_clicked(|| with(|c| c.setup_import()));
}

/// A lock drops the flow: what was typed, the picked file, the key on screen (the controller's own `hide_recovery` runs with it).
pub fn on_lock(ctl: &Ctl, ui: &App) {
    ctl.move_reset(ui, false);
    ui.global::<MoveState>().set_dialog_open(false);
}

/// The step of the progress the service reports (`transfer.moveProgress`).
pub fn on_progress(ctl: &Ctl, step: &str) {
    let Some(ui) = ctl.ui.upgrade() else { return };
    let st = ui.global::<MoveState>();
    if st.get_step() != "busy" {
        return;
    }
    let (key, value) = match step {
        "opening" => ("move.opening", 1.0 / 3.0),
        "checking" => ("move.checking", 2.0 / 3.0),
        "moving" => ("move.moving", 1.0),
        _ => return,
    };
    st.set_busy_text(s(ctl.cat.t(key)));
    st.set_busy_value(value);
    st.set_can_cancel(step != "moving");
}

/// "Continue" on the new recovery key, when it was the move's: the pending mark goes and the last step shows. False when the key
/// was not the move's.
pub fn key_done(ctl: &Ctl, ui: &App) -> bool {
    let st = ui.global::<MoveState>();
    if st.get_step() != "key" {
        return false;
    }
    ctl.cache_pref("moveKeyPending", json!(false));
    st.set_step(s("done"));
    true
}

/// Whether the file is older than a day, and by how many whole days.
fn age_days(created_ms: i64, now_ms: i64) -> Option<i64> {
    let days = (now_ms - created_ms).div_euclid(86_400_000);
    (days >= 1).then_some(days)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// What the dialog shows of a picked file.
struct Picked {
    token: String,
    file_name: String,
    legacy: bool,
    export: bool,
    created_at: String,
    device: bool,
    has_password: bool,
    two_factor: bool,
    needs_new_password: bool,
}

impl Picked {
    fn parse(v: &Value) -> Option<Self> {
        Some(Self {
            token: v["token"].as_str()?.to_owned(),
            file_name: v["fileName"].as_str().unwrap_or("").to_owned(),
            legacy: v["format"] == "legacy",
            export: v["kind"] == "export",
            created_at: v["createdAt"].as_str().unwrap_or("").to_owned(),
            device: v["mode"] == "device",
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

/// The text key of an error of the move, by its code.
fn error_key(code: &str, recovery: bool) -> Option<&'static str> {
    Some(match code {
        "move.not_legacy" => "move.err.notKasboek",
        "move.early" => "move.err.early",
        "move.damaged" => "move.err.damaged",
        "move.newer" => "move.err.newer",
        "move.too_costly" => "move.err.tooCostly",
        "transfer.too_large" => "move.err.tooLarge",
        "transfer.wrong_credentials" => {
            if recovery {
                "move.err.wrongRecovery"
            } else {
                "move.err.wrong"
            }
        }
        "move.weak_password" => "move.weakPassword",
        "move.needs_new_password" => "move.recoveryNewPassword",
        "op.failed" => "move.err.failed",
        _ => return None,
    })
}

/// The codes after which the file cannot be used again: the person chooses another one.
fn is_file_error(code: &str) -> bool {
    matches!(
        code,
        "move.not_legacy"
            | "move.early"
            | "move.damaged"
            | "move.newer"
            | "move.too_costly"
            | "transfer.too_large"
            | "transfer.expired"
            | "transfer.changed"
    )
}

impl Ctl {
    /// Asks whether Kasboek is on this computer and whether the move was done: the lock screen's link, the first start's order
    /// of choices and the folder of safety copies follow.
    pub(crate) fn refresh_move_status(&self) {
        self.run("transfer.moveStatus", json!({}), |_, ui, res| {
            let Ok(st) = res else { return };
            let flag = |k: &str| st[k].as_bool().unwrap_or(false);
            ui.global::<Lock>().set_move_link(flag("legacyFound") && !flag("moved"));
            ui.global::<SetupState>().set_move_found(flag("legacyFound"));
            ui.global::<MoveState>().set_safety_folder(flag("safetyFolder"));
        });
    }

    /// After an unlock: the move the person asked for on the lock screen opens; else a new recovery key that was never saved is
    /// pointed out.
    pub(crate) fn move_after_unlock(self: &Rc<Self>, ui: &App) {
        let lock = ui.global::<Lock>();
        if lock.get_move_pending() {
            lock.set_move_pending(false);
            self.move_open_dialog();
            return;
        }
        self.run("transfer.moveStatus", json!({}), |c, _, res| {
            if res.is_ok_and(|st| st["keyPending"] == true) {
                KEY_TOAST.with(|k| *k.borrow_mut() = true);
                c.action_toast("info", c.cat.t("move.keyPending"), c.cat.t("settings.newRecoveryKey"), |c| {
                    if let Some(ui) = c.ui.upgrade() {
                        ui.global::<SettingsState>().set_tab(1);
                    }
                    c.go("settings");
                });
            }
        });
    }

    /// A new recovery key made in Security: the move's reminder is done with.
    pub(crate) fn move_key_replaced(&self) {
        if KEY_TOAST.with(|k| std::mem::take(&mut *k.borrow_mut())) {
            self.cache_pref("moveKeyPending", json!(false));
        }
    }

    /// Back to the first step with nothing typed and nothing picked.
    pub(crate) fn move_reset(&self, ui: &App, dialog: bool) {
        FLOW.with(|f| {
            let mut f = f.borrow_mut();
            let generation = f.generation + 1;
            *f = Flow { dialog, legacy: true, generation, ..Flow::default() };
        });
        let st = ui.global::<MoveState>();
        self.move_wipe_fields(ui);
        st.set_step(s("how"));
        st.set_format(s("legacy"));
        st.set_replacing(dialog);
        st.set_safety_open(false);
        st.set_picking(false);
        st.set_file_name(s(""));
        st.set_file_info(s(""));
        st.set_old_warning(s(""));
        st.set_device_file(false);
        st.set_has_password(true);
        st.set_two_factor(false);
        st.set_needs_new(false);
        st.set_new_note(s(""));
        st.set_use_recovery(false);
        st.set_can_submit(false);
        st.set_file_error(false);
        st.set_error(s(""));
        st.set_busy_text(s(""));
        st.set_busy_value(0.0);
        st.set_can_cancel(true);
        st.set_done_body(s(""));
        st.set_done_notes(ModelRc::new(VecModel::<slint::SharedString>::default()));
    }

    fn move_wipe_fields(&self, ui: &App) {
        let st = ui.global::<MoveState>();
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

    /// The first start: "Move from Kasboek" was chosen.
    fn move_enter_setup(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.move_reset(&ui, false);
        ui.global::<SetupState>().set_step(s("move"));
    }

    /// Settings, the Get started link and the lock screen's continue open the dialog.
    pub(crate) fn move_open_dialog(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.move_reset(&ui, true);
        ui.global::<MoveState>().set_dialog_open(true);
        self.refresh_move_status();
    }

    /// "Import from another computer" on the first screen: the file of this app is picked and opened with its own login details.
    fn setup_import(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<SetupState>().set_busy(true);
        let then = generation();
        call(self, "transfer.pick", json!({}), move |c, ui, res| {
            ui.global::<SetupState>().set_busy(false);
            match res {
                Ok(Value::Null) => {}
                Ok(picked) if current(then) => {
                    c.move_reset(ui, false);
                    ui.global::<SetupState>().set_step(s("move"));
                    c.move_show_picked(ui, &picked, false);
                }
                Ok(_) => {}
                Err(e) => c.toast("error", c.error_shown(&e)),
            }
        });
    }

    /// The file dialog (M1, or M2 after a file that cannot be used).
    fn move_choose(&self, safety: bool) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<MoveState>();
        if st.get_picking() {
            return;
        }
        st.set_picking(true);
        st.set_error(s(""));
        let (then, legacy) = (generation(), FLOW.with(|f| f.borrow().legacy));
        let (op, input) = if legacy || st.get_step() == "how" {
            ("transfer.movePick", if safety { json!({ "from": "safety" }) } else { json!({}) })
        } else {
            ("transfer.pick", json!({}))
        };
        call(self, op, input, move |c, ui, res| {
            let st = ui.global::<MoveState>();
            if !current(then) {
                return;
            }
            st.set_picking(false);
            match res {
                // Cancelled in the file dialog: the step stays.
                Ok(Value::Null) => {}
                Ok(picked) => c.move_show_picked(ui, &picked, true),
                Err(e) => {
                    st.set_error(s(c.move_error_text(&e, false)));
                    if is_file_error(&e.code) && st.get_step() == "open" {
                        st.set_file_error(true);
                    }
                }
            }
        });
    }

    /// A file was picked: the login details it was made with are asked for.
    fn move_show_picked(&self, ui: &App, picked: &Value, via_move: bool) {
        let Some(p) = Picked::parse(picked) else { return };
        let legacy = via_move && p.legacy;
        FLOW.with(|f| {
            let mut f = f.borrow_mut();
            f.token = p.token.clone();
            f.legacy = legacy;
            f.needs_new_pick = p.needs_new_password;
            f.weak = false;
        });
        let st = ui.global::<MoveState>();
        self.move_wipe_fields(ui);
        let kind = self.cat.t(if p.export { "transfer.kindExport" } else { "transfer.kindBackup" });
        let local = kb_service::to_local_iso(&p.created_at);
        let when = (!p.created_at.is_empty()).then(|| self.fmt.borrow().date_time(local.as_deref().unwrap_or(&p.created_at)));
        let info = match (&when, legacy) {
            (Some(when), true) => self.cat.tv("move.fileInfo", &[("kind", &kind), ("date", when)]),
            (None, true) => self.cat.tv("move.fileInfoNoDate", &[("kind", &kind)]),
            (Some(when), false) => format!("{kind} · {when}"),
            (None, false) => kind,
        };
        let old = legacy
            .then(|| parse_iso(&p.created_at).and_then(|created| age_days(created, now_ms())))
            .flatten()
            .map(|days| self.cat.tn("move.oldFile", Some(days), &[]));
        st.set_format(s(if legacy { "legacy" } else { "finora" }));
        st.set_file_name(s(p.file_name));
        st.set_file_info(s(info));
        st.set_old_warning(s(old.unwrap_or_default()));
        st.set_device_file(legacy && p.device);
        st.set_has_password(p.has_password);
        st.set_two_factor(p.two_factor);
        st.set_use_recovery(!p.has_password);
        st.set_file_error(false);
        st.set_error(s(""));
        st.set_step(s("open"));
        self.move_fields_edited();
    }

    /// Something was typed (or the way of opening changed): what is asked for, and whether the button works.
    fn move_fields_edited(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<MoveState>();
        let (legacy, needs_pick, weak) = FLOW.with(|f| {
            let f = f.borrow();
            (f.legacy, f.needs_new_pick, f.weak)
        });
        let by_recovery = legacy && st.get_has_password() && st.get_use_recovery();
        let needs_new = needs_pick || by_recovery || weak;
        st.set_needs_new(needs_new);
        st.set_new_note(s(if by_recovery {
            self.cat.t("move.recoveryNewPassword")
        } else if needs_pick {
            self.cat.t("transfer.needsNewPassword")
        } else {
            String::new()
        }));
        let credentials = if st.get_use_recovery() {
            recovery_key_complete(&st.get_recovery_key())
        } else {
            !st.get_password().is_empty() && (!st.get_two_factor() || st.get_code().chars().count() == 6)
        };
        let new_ok = !needs_new || (st.get_strength() >= 4 && st.get_new_a() == st.get_new_b());
        st.set_can_submit(credentials && new_ok);
        st.set_error(s(""));
    }

    fn move_new_password_edited(&self, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<MoveState>();
        let (strength, word, rules) = self.strength_view(text);
        st.set_strength(strength);
        st.set_strength_text(word);
        st.set_rules(ModelRc::new(VecModel::from(rules)));
        self.move_fields_edited();
    }

    fn move_toggle_recovery(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<MoveState>();
        st.set_use_recovery(!st.get_use_recovery());
        st.set_password(s(""));
        st.set_code(s(""));
        st.set_recovery_key(s(""));
        self.move_fields_edited();
    }

    /// The text of an error, in the words of the move, with its code line.
    fn move_error_text(&self, e: &AppError, recovery: bool) -> String {
        match error_key(&e.code, recovery) {
            Some(key) => ErrorView { text: self.cat.t(key), code: public(&e.code).to_owned() }.shown(&self.cat),
            None => self.error_shown(e),
        }
    }

    fn move_submit(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<MoveState>();
        if !st.get_can_submit() || st.get_step() != "open" {
            return;
        }
        let (token, legacy) = FLOW.with(|f| {
            let f = f.borrow();
            (f.token.clone(), f.legacy)
        });
        let recovery = st.get_use_recovery();
        let mut input = json!({ "token": token });
        if recovery {
            input["recoveryKey"] = json!(st.get_recovery_key().as_str());
        } else {
            input["password"] = json!(st.get_password().as_str());
            if st.get_two_factor() {
                input["code"] = json!(st.get_code().as_str());
            }
        }
        if st.get_needs_new() {
            input["newPassword"] = json!(st.get_new_a().as_str());
        }
        let two_factor = st.get_two_factor();
        st.set_error(s(""));
        st.set_busy_text(s(self.cat.t(if legacy { "move.opening" } else { "auth.working" })));
        st.set_busy_value(if legacy { 1.0 / 3.0 } else { 0.0 });
        st.set_can_cancel(true);
        st.set_step(s("busy"));
        let then = generation();
        call(self, if legacy { "transfer.move" } else { "transfer.import" }, input, move |c, ui, res| {
            if !current(then) {
                return;
            }
            // After every answer, whatever it was: the secrets are not kept on the screen.
            c.move_wipe_fields(ui);
            match res {
                Ok(r) if legacy => c.move_succeeded(ui, r),
                Ok(r) => c.move_imported(ui, &r),
                Err(e) => c.move_failed(ui, &e, recovery, two_factor, legacy),
            }
        });
    }

    /// The data was moved: the new recovery key is shown, and what the last step will say is worked out.
    fn move_succeeded(&self, ui: &App, mut r: Value) {
        // The key leaves the answer at once; it is wiped when it has been put on the panel.
        let key = Zeroizing::new(match r["recoveryKey"].take() {
            Value::String(key) => key,
            _ => String::new(),
        });
        self.show_recovery(ui, &key);
        drop(key);
        let st = ui.global::<MoveState>();
        let count = |what: &str, key: &str| self.cat.tn(key, r["counts"][what].as_i64(), &[]);
        let transactions = r["counts"]["transactions"].as_i64().unwrap_or(0);
        st.set_done_body(s(if transactions == 0 {
            self.cat.t("move.doneEmpty")
        } else {
            self.cat.tv(
                "move.doneBody",
                &[
                    ("transactions", &count("transactions", "move.countTransactions")),
                    ("accounts", &count("accounts", "move.countAccounts")),
                ],
            )
        }));
        let mut notes = Vec::new();
        if r["twoFactor"] == true {
            notes.push(self.cat.t("move.doneTwoFactor"));
        }
        notes.extend(reset_notice(&self.cat, &r["reset"]));
        if r["reset"].as_array().is_some_and(|l| l.iter().any(|i| i == "sync")) {
            notes.push(self.cat.t("move.doneSync"));
        }
        notes.push(self.cat.t("move.doneKasboek"));
        st.set_done_notes(ModelRc::new(VecModel::from(notes.into_iter().map(s).collect::<Vec<_>>())));
        st.set_step(s("key"));
    }

    /// A file of this app was imported: the app takes up the new data (what was left out is said in a toast).
    fn move_imported(self: &Rc<Self>, ui: &App, r: &Value) {
        self.toast("success", self.cat.t("transfer.imported"));
        if let Some(text) = reset_notice(&self.cat, &r["reset"]) {
            self.toast("info", text);
        }
        self.move_finish_in(ui);
    }

    fn move_failed(&self, ui: &App, e: &AppError, recovery: bool, two_factor: bool, legacy: bool) {
        let st = ui.global::<MoveState>();
        st.set_step(s("open"));
        // A refused password brings the new-password fields, which take the focus themselves.
        if e.code != "move.weak_password" {
            st.set_focus_first(st.get_focus_first() + 1);
        }
        // Stopped by the person: back to the fields, nothing to say.
        if e.code == "job.cancelled" {
            self.move_fields_edited();
            return;
        }
        FLOW.with(|f| {
            let mut f = f.borrow_mut();
            f.weak |= e.code == "move.weak_password";
            f.needs_new_pick |= e.code == "transfer.needs_new_password";
        });
        let text = if legacy { self.move_error_text(e, recovery) } else { self.error_shown_in(Ctx::Import { two_factor, recovery }, e) };
        let file_error = is_file_error(&e.code);
        self.move_fields_edited();
        st.set_file_error(file_error);
        st.set_error(s(text));
    }

    /// "Cancel": stops the move that runs (until the data is replaced); else closes the dialog, or goes back to the choice.
    fn move_cancel(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let st = ui.global::<MoveState>();
        match st.get_step().as_str() {
            "busy" => {
                if st.get_can_cancel() && FLOW.with(|f| f.borrow().legacy) {
                    call(self, "transfer.moveCancel", json!({}), |_, _, _| {});
                }
            }
            // The new key and the last step are the person's to finish: the data is moved.
            "key" | "done" => {}
            _ => {
                let dialog = FLOW.with(|f| f.borrow().dialog);
                self.move_reset(&ui, dialog);
                if dialog {
                    st.set_dialog_open(false);
                    st.set_closed_seq(st.get_closed_seq() + 1);
                } else {
                    ui.global::<SetupState>().set_step(s("choose"));
                }
            }
        }
    }

    /// The first start: back from the login details to the first step (or, for a file of this app, to the choice).
    fn move_back(&self) {
        let Some(ui) = self.ui.upgrade() else { return };
        let legacy = FLOW.with(|f| f.borrow().legacy);
        self.move_reset(&ui, false);
        if !legacy {
            ui.global::<SetupState>().set_step(s("choose"));
        }
    }

    fn move_finish(self: &Rc<Self>) {
        if let Some(ui) = self.ui.upgrade() {
            self.move_finish_in(&ui);
        }
    }

    /// The last step (or the import) is done: the app takes up the moved data and shows the Overview.
    fn move_finish_in(self: &Rc<Self>, ui: &App) {
        let dialog = FLOW.with(|f| f.borrow().dialog);
        self.move_reset(ui, false);
        if dialog {
            ui.global::<MoveState>().set_dialog_open(false);
            self.go("overview");
            self.start();
        } else {
            self.finish_setup();
        }
    }
}

#[cfg(test)]
mod tests;
