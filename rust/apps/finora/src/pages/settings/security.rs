//! Settings -> Security (minimal): change password, passwordless, a new recovery key, two-factor on and off, all through the
//! `auth.*` operations. Success comes as a toast, a failure under the section it belongs to; what the person typed is wiped from the screen after each call.
use crate::app::{s, with, Ctl};
use crate::errors::Ctx;
use crate::{App, Sec, Totp};
use serde_json::{json, Value};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::rc::Rc;

/// The choices of Auto-lock in minutes (0 = never), in the order of the renderer.
const AUTO_LOCK: [u32; 7] = [1, 5, 10, 15, 30, 60, 0];

pub fn wire(_ctl: &Rc<Ctl>, ui: &App) {
    let sec = ui.global::<Sec>();
    sec.on_opened(|| with(|c| c.refresh_security_now()));
    sec.on_password_edited(|t| with(|c| c.sec_password_edited(&t)));
    sec.on_backup_edited(|t| with(|c| c.sec_backup_edited(&t)));
    sec.on_set_backup_password(|current, next| with(|c| c.set_backup_password(&current, &next)));
    sec.on_remove_backup_password(|current| with(|c| c.remove_backup_password(&current)));
    sec.on_change_password(|current, next| with(|c| c.change_password(&current, &next)));
    sec.on_use_passwordless(|current| with(|c| c.use_passwordless(&current)));
    sec.on_new_recovery_key(|current| with(|c| c.new_recovery_key(&current)));
    sec.on_totp_begin(|| {
        with(|c| {
            if let Some(ui) = c.ui.upgrade() {
                ui.global::<Sec>().set_view(s("totp"));
            }
            c.totp_begin();
        })
    });
    sec.on_totp_disable(|code| with(|c| c.totp_disable(&code)));
    sec.on_forget_computer(|| with(|c| c.forget_computer()));
    sec.on_auto_lock_chosen(|i| with(|c| c.set_pref(json!({ "autoLockMinutes": AUTO_LOCK.get(i as usize).copied().unwrap_or(10) }))));
    sec.on_back(|| {
        with(|c| {
            if let Some(ui) = c.ui.upgrade() {
                ui.global::<Sec>().set_view(s("main"));
                ui.global::<Totp>().set_secret(s(""));
            }
        })
    });
}

/// The preferences give Auto-lock its choice (and the texts of the choices).
pub(super) fn show_prefs(ctl: &Ctl, ui: &App, prefs: &Value) {
    let cat = ctl.cat.clone();
    let sec = ui.global::<Sec>();
    let labels: Vec<_> = AUTO_LOCK
        .iter()
        .map(|m| s(if *m == 0 { cat.t("settings.never") } else { cat.tn("settings.minutes", Some(i64::from(*m)), &[]) }))
        .collect();
    sec.set_auto_lock_options(ModelRc::new(VecModel::from(labels)));
    let minutes = prefs["autoLockMinutes"].as_u64();
    sec.set_auto_lock_index(AUTO_LOCK.iter().position(|m| Some(u64::from(*m)) == minutes).map_or(-1, |i| i as i32));
}

/// Nothing to set when Settings opens: the section reads the status itself when its tab shows (`Sec.opened`).
pub fn show(_ctl: &Ctl, _ui: &App) {}

/// The status of the account does not depend on the book.
pub fn on_data_changed(_ctl: &Rc<Ctl>, _ui: &App) {}

/// A lock drops what was typed on the page.
pub fn on_lock(ctl: &Ctl, ui: &App) {
    ctl.clear_security(ui);
}

impl Ctl {
    fn refresh_security_now(self: &Rc<Self>) {
        if let Some(ui) = self.ui.upgrade() {
            self.refresh_security(&ui);
        }
    }

    /// Reads the status and shows what the page needs of it: how the account is opened, 2FA, the key protection.
    pub(crate) fn refresh_security(&self, _ui: &App) {
        self.run("auth.status", json!({}), |c, ui, res| {
            if let Ok(st) = res {
                c.show_security(ui, &st);
            }
        });
    }

    /// What the page needs of the status: how the account is opened, 2FA, the key protection, the device.
    pub fn show_security(&self, ui: &App, st: &Value) {
        let sec = ui.global::<Sec>();
        let device = st["mode"] == "device";
        let kind = st["device"].as_str().unwrap_or("");
        let os_ok = st["keyProtection"].as_str().unwrap_or("os") == "os";
        sec.set_mode(s(if device { "device" } else { "password" }));
        sec.set_two_factor(st["twoFactor"].as_bool().unwrap_or(false));
        // A password is asked for the changes unless the account has none, or was just opened with the recovery key.
        sec.set_need_current(!device && !st["recovered"].as_bool().unwrap_or(false));
        let cat = self.cat.clone();
        sec.set_key_storage(s(cat.t(if os_ok { "settings.keyStorageOs" } else { "settings.keyStorageWeak" })));
        sec.set_key_storage_weak(!os_ok);
        sec.set_key_storage_hint(s(cat.t(if os_ok { "settings.keyStorageOsHint" } else { "settings.keyStorageWeakHint" })));
        let name_of = if kind.is_empty() { String::new() } else { self.device_name(kind) };
        sec.set_sign_in(s(if device { name_of.clone() } else { cat.t("auth.password") }));
        sec.set_sign_in_hint(s(if device {
            cat.tv("settings.signInDevice", &[("name", &name_of)])
        } else {
            cat.t("settings.signInPassword")
        }));
        let until = st["rememberedUntil"].as_str();
        sec.set_remembered(until.is_some());
        sec.set_remembered_hint(s(until
            .map(|u| cat.tv("settings.rememberedHint", &[("date", &self.fmt.borrow().date(u.get(..10).unwrap_or(u)))]))
            .unwrap_or_default()));
        let name = if kind.is_empty() { String::new() } else { self.device_name(kind) };
        sec.set_has_backup(st["backupPassword"].as_bool().unwrap_or(false));
        sec.set_backup_hint(s(cat.tv("settings.backupPasswordHint", &[("name", &name_of)])));
        sec.set_backup_current_label(s(cat.tv("settings.backupPasswordCurrent", &[("name", &name_of)])));
        sec.set_backup_remove_text(s(cat.tv("settings.backupPasswordRemoveBody", &[("name", &name_of)])));
        sec.set_device_title(s(if kind.is_empty() {
            self.cat.t("auth.choosePasswordless")
        } else {
            self.cat.tv("auth.chooseDevice", &[("name", &name)])
        }));
        sec.set_device_enabled(!kind.is_empty() && os_ok);
        sec.set_device_note(s(if kind.is_empty() {
            self.cat.t("auth.deviceUnavailableHint")
        } else if !os_ok {
            self.cat.t("auth.deviceUnprotectedHint")
        } else {
            String::new()
        }));
        if sec.get_next_a().is_empty() {
            let (strength, word, rules) = self.strength_view("");
            sec.set_strength(strength);
            sec.set_strength_text(word);
            sec.set_rules(ModelRc::new(VecModel::from(rules)));
        }
        if sec.get_backup_a().is_empty() {
            self.show_backup_strength(&sec, "");
        }
    }

    fn show_backup_strength(&self, sec: &Sec<'_>, text: &str) {
        let (strength, word, rules) = self.strength_view(text);
        sec.set_backup_strength(strength);
        sec.set_backup_strength_text(word);
        sec.set_backup_rules(ModelRc::new(VecModel::from(rules)));
    }

    fn sec_backup_edited(&self, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        self.show_backup_strength(&ui.global::<Sec>(), text);
    }

    fn sec_password_edited(&self, text: &str) {
        let Some(ui) = self.ui.upgrade() else { return };
        let (strength, word, rules) = self.strength_view(text);
        let sec = ui.global::<Sec>();
        sec.set_strength(strength);
        sec.set_strength_text(word);
        sec.set_rules(ModelRc::new(VecModel::from(rules)));
    }

    /// "Forget this computer": the two-factor code is asked for again.
    fn forget_computer(self: &Rc<Self>) {
        self.run("auth.forgetComputer", json!({}), |c, ui, res| match res {
            Ok(_) => {
                c.toast("info", c.cat.t("settings.forgotten"));
                c.refresh_security(ui);
            }
            Err(e) => c.sec_failed(ui, "two-factor", &c.error_shown(&e)),
        });
    }

    fn sec_failed(&self, ui: &App, at: &str, text: &str) {
        let sec = ui.global::<Sec>();
        sec.set_error_at(s(at));
        sec.set_error(s(text));
    }

    /// What was typed on the page is dropped: after a call, and when the app locks.
    pub(crate) fn clear_security(&self, ui: &App) {
        let sec = ui.global::<Sec>();
        wipe_fields(&sec);
        sec.set_error(s(""));
        sec.set_view(s("main"));
        sec.set_busy(false);
        sec.set_device_failed(false);
        sec.set_backup_remove_open(false);
        let (strength, word, rules) = self.strength_view("");
        sec.set_strength(strength);
        sec.set_strength_text(word);
        sec.set_rules(ModelRc::new(VecModel::from(rules)));
        self.show_backup_strength(&sec, "");
        let totp = ui.global::<Totp>();
        totp.set_secret(s(""));
        totp.set_code(s(""));
    }

    /// Runs one of the changes: the current password goes along only when the page asked for it.
    fn change(
        self: &Rc<Self>,
        op: &'static str,
        input: Value,
        done: &'static str,
        (ctx, at): (Ctx, &'static str),
        then: impl FnOnce(&Rc<Ctl>, &App, Value) + Send + 'static,
    ) {
        let Some(ui) = self.ui.upgrade() else { return };
        ui.global::<Sec>().set_busy(true);
        ui.global::<Sec>().set_error(s(""));
        self.run(op, input, move |c, ui, res| {
            let sec = ui.global::<Sec>();
            sec.set_busy(false);
            match res {
                Ok(r) => {
                    wipe_fields(&sec);
                    sec.set_device_failed(false);
                    if !done.is_empty() {
                        c.toast("info", c.cat.t(done));
                    }
                    then(c, ui, r);
                    c.refresh_security(ui);
                }
                Err(e) => {
                    // The device did not confirm: with a backup password the page now offers its field.
                    if e.code.starts_with("auth.device_") {
                        sec.set_device_failed(true);
                    }
                    c.sec_failed(ui, at, &c.error_shown_in(ctx, &e));
                }
            }
        });
    }

    /// The context of a change that asks for the current password: a backup password, if there is one, can stand in for the device.
    fn reauth(&self) -> Ctx {
        let backup = self.ui.upgrade().is_some_and(|ui| ui.global::<Sec>().get_has_backup());
        Ctx::Reauth { backup }
    }

    /// The current password goes along when the page asked for it, or (device mode) when a backup password was typed.
    fn current_input(&self, current: &str) -> Value {
        let need = self.ui.upgrade().is_some_and(|ui| ui.global::<Sec>().get_need_current());
        if need || !current.is_empty() {
            json!({ "current": current })
        } else {
            json!({})
        }
    }

    fn change_password(self: &Rc<Self>, current: &str, next: &str) {
        let mut input = self.current_input(current);
        input["next"] = json!(next);
        self.change("auth.changePassword", input, "auth.passwordChanged", (self.reauth(), "password"), |_, _, _| {});
    }

    fn set_backup_password(self: &Rc<Self>, current: &str, next: &str) {
        let mut input = self.current_input(current);
        input["next"] = json!(next);
        self.change("auth.setBackupPassword", input, "settings.backupPasswordSaved", (self.reauth(), "backup"), |_, _, _| {});
    }

    fn remove_backup_password(self: &Rc<Self>, current: &str) {
        let input = self.current_input(current);
        self.change("auth.removeBackupPassword", input, "settings.backupPasswordRemoved", (self.reauth(), "backup"), |_, _, _| {});
    }

    fn use_passwordless(self: &Rc<Self>, current: &str) {
        let input = self.current_input(current);
        self.change("auth.usePasswordless", input, "settings.passwordlessOn", (self.reauth(), "device"), |_, _, _| {});
    }

    fn new_recovery_key(self: &Rc<Self>, current: &str) {
        let input = self.current_input(current);
        self.change("auth.newRecoveryKey", input, "", (self.reauth(), "recovery"), |c, ui, r| {
            c.show_recovery(ui, r["recoveryKey"].as_str().unwrap_or(""));
            ui.global::<Sec>().set_view(s("recovery"));
        });
    }

    fn totp_disable(self: &Rc<Self>, code: &str) {
        self.change("auth.totpDisable", json!({ "code": code }), "settings.twoFactorDisabled", (Ctx::TotpOff, "two-factor"), |_, _, _| {});
    }
}

fn wipe_fields(sec: &Sec<'_>) {
    sec.set_current(s(""));
    sec.set_next_a(s(""));
    sec.set_next_b(s(""));
    sec.set_backup_a(s(""));
    sec.set_backup_b(s(""));
    sec.set_off_code(s(""));
}
