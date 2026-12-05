//! The backup password of a Windows Hello / Touch ID account: the lock screen (the link, the password view, what a failed or
//! missing device shows) and Settings -> Security (set, change, remove), against the real service on a device account with a
//! fake device. There is no event loop: the answers of the background calls come back through the queue of `hook`.
//! Also here, ignored by default: the screenshots.
use crate::app::{Config, Ctl};
use crate::prefs::Prefs;
use crate::testkit::hook;
use crate::{App, DateCheck, Lock, Rules, Sec, ShellState};
use kb_crypto::slot::Argon2Cost;
use kb_service::{block_on, AppService, CoreOptions, CoreService};
use kb_session::device::{DeviceKind, FakeDevice};
use kb_session::seal::FileSeal;
use kb_ui::shot;
use serde_json::{json, Value};
use slint::platform::software_renderer::MinimalSoftwareWindow;
use slint::ComponentHandle;
use std::rc::Rc;
use std::sync::Arc;

const BACKUP: &str = "meadow-Copper-52-ribbon";
const OTHER: &str = "violet-Harbor-83-lantern";

struct Fx {
    ui: App,
    window: Rc<MinimalSoftwareWindow>,
    ctl: Rc<Ctl>,
    service: Arc<CoreService>,
    device: Arc<FakeDevice>,
    base: usize,
    _dir: tempfile::TempDir,
}

impl Fx {
    /// A locked device account (Windows Hello) with or without a backup password. `in_service`: the service asks the device
    /// itself, as in the real app.
    fn new(backup: bool, in_service: bool) -> Self {
        Self::in_language(backup, in_service, "en")
    }

    fn in_language(backup: bool, in_service: bool, language: &str) -> Self {
        let dir = tempfile::tempdir().expect("folder");
        let device = Arc::new(FakeDevice::new(Some(DeviceKind::WindowsHello), true));
        let mut options = CoreOptions::new(dir.path().join("data"));
        options.seal = Box::new(FileSeal::new([7; 32]));
        options.cost = Some(Argon2Cost { m: 64, t: 1, p: 1 });
        options.device = Box::new(device.clone());
        let service = Arc::new(CoreService::open(options).expect("service"));
        let call = |op: &str, input: Value| block_on(service.invoke(op, input));
        call("auth.setup", json!({ "mode": "device" })).expect("setup");
        if backup {
            call("auth.setBackupPassword", json!({ "next": BACKUP })).expect("backup password");
        }
        call("auth.lock", json!({})).expect("lock");
        // What the set-up asked of the device does not count.
        let base = device.asked().len();
        let window = crate::testkit::window();
        let ui = App::new().expect("ui");
        kb_ui::wire_rules!(&ui);
        let prefs = Prefs { theme: "light".into(), language: language.into(), ..Prefs::default() };
        let cfg = Config {
            data_dir: dir.path().join("prefs"),
            today: (2026, 11, 15),
            #[cfg(feature = "dev-start")]
            fake_device: false,
            caption_inset: 148.0,
            device_in_service: in_service,
        };
        let svc: Arc<dyn AppService> = service.clone();
        let ctl = Ctl::attach(&ui, svc, cfg, &prefs);
        ctl.set_theme(&ui, false);
        hook::install();
        hook::route_controller_calls();
        let fx = Self { ui, window, ctl, service, device, base, _dir: dir };
        fx.show_lock();
        fx
    }

    /// How often the device was asked since the account was made.
    fn asked(&self) -> usize {
        self.device.asked().len() - self.base
    }

    fn call(&self, op: &str, input: Value) -> Value {
        block_on(self.service.invoke(op, input)).unwrap_or_else(|e| panic!("{op}: {}", e.code))
    }

    fn show_lock(&self) {
        let status = self.call("auth.status", json!({}));
        self.ctl.show_lock(&self.ui, &status);
    }

    fn lock(&self) -> Lock<'_> {
        self.ui.global::<Lock>()
    }

    fn sec(&self) -> Sec<'_> {
        self.ui.global::<Sec>()
    }

    fn state(&self) -> String {
        self.call("auth.status", json!({}))["state"].as_str().unwrap_or("").to_owned()
    }

    /// Unlocks with the device and opens Settings -> Security.
    fn open_security(&self) {
        self.lock().invoke_unlock("".into(), "".into(), false);
        hook::pump();
        assert_eq!(self.state(), "unlocked");
        self.ui.global::<crate::SettingsState>().set_tab(1);
        crate::pages::show(&self.ctl, &self.ui, "settings");
        self.ui.global::<ShellState>().set_page("settings".into());
        self.ui.set_screen("shell".into());
        self.sec().invoke_opened();
        hook::pump();
    }
}

/// Shows the screen in a window of this size and writes what it looks like.
fn snap(fx: &Fx, width: u32, height: u32, out: &std::path::Path) {
    shot::open(&fx.window, &fx.ui, width, height, 1.0);
    hook::pump();
    slint::platform::update_timers_and_animations();
    shot::write_png(&fx.window, out);
}

#[test]
fn the_link_to_the_password_shows_only_with_a_backup_password() {
    crate::testkit::run(|| {
        let without = Fx::new(false, true);
        assert!(!without.lock().get_backup_password() && !without.lock().get_use_password());
        let with = Fx::new(true, true);
        let lock = with.lock();
        assert!(lock.get_backup_password() && !lock.get_use_password());
        assert_eq!((lock.get_mode().as_str(), lock.get_device_name().as_str()), ("device", "Windows Hello"));
        // The link and the way back, and the words of each view.
        lock.set_error("old".into());
        lock.invoke_choose_password(true);
        assert!(lock.get_use_password());
        assert_eq!(lock.get_error(), "");
        lock.invoke_choose_password(false);
        assert!(!lock.get_use_password());
        assert_eq!(lock.get_focus_device(), 1);
        // A password account never shows it, whatever the cached status says.
        let status = json!({ "state": "locked", "mode": "password", "backupPassword": true, "twoFactor": false, "throttleSeconds": 0 });
        with.ctl.show_lock(&with.ui, &status);
        assert!(!with.lock().get_backup_password());
    });
}

#[test]
fn the_cached_last_auth_gives_the_first_frame_the_link() {
    crate::testkit::run(|| {
        let auth = crate::prefs::LastAuth::from_json(&json!({ "mode": "device", "device": "touch-id", "backupPassword": true })).unwrap();
        assert!(auth.backup_password);
        assert_eq!(auth.to_json()["backupPassword"], true);
        let status = json!({ "state": "locked", "mode": "device", "device": "touch-id", "backupPassword": true, "twoFactor": false, "rememberedUntil": null, "throttleSeconds": 0 });
        let fx = Fx::new(false, true);
        fx.ctl.show_lock(&fx.ui, &status);
        assert!(fx.lock().get_backup_password());
        assert_eq!(fx.lock().get_device_name(), "Touch ID");
    });
}

#[test]
fn the_password_unlocks_and_the_device_is_never_asked() {
    crate::testkit::run(|| {
        for in_service in [true, false] {
            let fx = Fx::new(true, in_service);
            let lock = fx.lock();
            lock.invoke_choose_password(true);
            // A wrong password: the words of a password, nothing asked of the device.
            lock.invoke_unlock(OTHER.into(), "".into(), false);
            hook::pump();
            assert!(lock.get_error().starts_with("The password is not right."), "{}", lock.get_error());
            assert!(lock.get_error().starts_with("The password is not right."), "{}", lock.get_error());
            assert_eq!((lock.get_use_password(), lock.get_focus_first(), lock.get_password().as_str()), (true, 1, ""));
            lock.invoke_unlock(BACKUP.into(), "".into(), false);
            hook::pump();
            assert_eq!(fx.state(), "unlocked", "in_service {in_service}");
            assert_eq!(fx.asked(), 0, "the device was asked");
        }
    });
}

#[test]
fn the_device_unlock_still_asks_the_device_and_a_failure_offers_the_password() {
    crate::testkit::run(|| {
        let fx = Fx::new(true, true);
        let lock = fx.lock();
        fx.device.set(Some(DeviceKind::WindowsHello), false);
        lock.invoke_unlock("".into(), "".into(), false);
        hook::pump();
        assert_eq!(fx.asked(), 1, "error {:?} busy {}", lock.get_error(), lock.get_busy());
        assert_eq!(lock.get_error(), "Couldn’t unlock with Windows Hello. Try again, or use your password.\nError code: AUTH-005");
        assert!(!lock.get_use_password() && lock.get_backup_password());
        assert_eq!(lock.get_focus_device(), 1);
        // The same failure without a backup password still points to the recovery key.
        let plain = Fx::new(false, true);
        plain.device.set(Some(DeviceKind::WindowsHello), false);
        plain.lock().invoke_unlock("".into(), "".into(), false);
        hook::pump();
        assert!(plain.lock().get_error().contains("recovery key"), "{}", plain.lock().get_error());
    });
}

#[test]
fn a_missing_device_opens_the_password_view_with_a_polite_line() {
    crate::testkit::run(|| {
        let fx = Fx::new(true, true);
        let lock = fx.lock();
        // Found out when the person presses the button.
        fx.ctl.show_lock(&fx.ui, &json!({ "state": "locked", "mode": "device", "device": "windows-hello", "backupPassword": true, "twoFactor": false, "throttleSeconds": 0 }));
        fx.device.set(None, false);
        lock.invoke_unlock("".into(), "".into(), false);
        hook::pump();
        assert!(lock.get_use_password());
        assert_eq!(lock.get_error(), "");
        assert_eq!(lock.get_notice(), "Windows Hello isn’t available right now. Use your backup password instead.");
        // Known when the screen opens: the status has no device.
        let again = Fx::new(true, true);
        again.device.set(None, false);
        again.show_lock();
        assert!(again.lock().get_use_password(), "the status said there is no device");
        assert!(again.lock().get_notice().contains("isn’t available right now"));
        again.lock().invoke_unlock(BACKUP.into(), "".into(), false);
        hook::pump();
        assert_eq!(again.state(), "unlocked");
        // Without a backup password the plain error shows and the view stays.
        let plain = Fx::new(false, true);
        plain.device.set(None, false);
        plain.show_lock();
        plain.lock().invoke_unlock("".into(), "".into(), false);
        hook::pump();
        assert!(!plain.lock().get_use_password());
        // The status names no device, so the name is the one of this system.
        let name = if cfg!(target_os = "macos") { "Touch ID" } else { "Windows Hello" };
        assert!(plain.lock().get_error().starts_with(&format!("{name} isn’t available")), "{}", plain.lock().get_error());
    });
}

#[test]
fn the_backup_password_is_set_changed_and_removed_in_security() {
    crate::testkit::run(|| {
        let fx = Fx::new(false, true);
        fx.open_security();
        let sec = fx.sec();
        assert_eq!(sec.get_mode(), "device");
        assert!(!sec.get_has_backup());
        assert!(sec.get_backup_hint().starts_with("For when Windows Hello doesn’t work."), "{}", sec.get_backup_hint());
        // Too short: the meter says so, and the service refuses it too.
        sec.set_backup_a("short".into());
        sec.invoke_backup_edited("short".into());
        assert!(sec.get_backup_strength() < 4);
        sec.invoke_set_backup_password("".into(), "short".into());
        hook::pump();
        assert!(sec.get_error().contains("Error code: "), "{}", sec.get_error());
        assert_eq!(sec.get_error_at(), "backup");
        assert!(!sec.get_has_backup());
        // Set.
        sec.set_backup_a(BACKUP.into());
        sec.invoke_backup_edited(BACKUP.into());
        assert!(sec.get_backup_strength() >= 4);
        sec.invoke_set_backup_password("".into(), BACKUP.into());
        hook::pump();
        assert!(sec.get_has_backup());
        assert_eq!((sec.get_backup_a().as_str(), sec.get_backup_b().as_str(), sec.get_error().as_str()), ("", "", ""));
        assert_eq!(fx.call("auth.status", json!({}))["backupPassword"], true);
        // Change: the new one opens, the old one does not.
        sec.invoke_set_backup_password("".into(), OTHER.into());
        hook::pump();
        fx.call("auth.lock", json!({}));
        assert_eq!(block_on(fx.service.invoke("auth.unlock", json!({ "password": BACKUP }))).unwrap_err().code, "auth.failed");
        assert_eq!(fx.call("auth.unlock", json!({ "password": OTHER }))["state"], "unlocked");
        // Remove: the question comes first (the dialog is on `backup-remove-open`), then the call.
        assert!(sec.get_backup_remove_text().contains("only Windows Hello and your recovery key"), "{}", sec.get_backup_remove_text());
        sec.set_backup_remove_open(true);
        sec.invoke_remove_backup_password("".into());
        hook::pump();
        assert!(!sec.get_has_backup());
        assert_eq!(fx.call("auth.status", json!({}))["backupPassword"], false);
    });
}

#[test]
fn after_a_device_error_the_backup_password_can_stand_in_for_it() {
    crate::testkit::run(|| {
        let fx = Fx::new(true, true);
        fx.open_security();
        let sec = fx.sec();
        assert!(sec.get_has_backup() && !sec.get_device_failed());
        fx.device.set(Some(DeviceKind::WindowsHello), false);
        sec.invoke_new_recovery_key("".into());
        hook::pump();
        assert!(sec.get_device_failed(), "the optional field shows");
        assert!(sec.get_error().contains("AUTH-005"), "{}", sec.get_error());
        // A wrong one is an ordinary wrong password.
        sec.invoke_new_recovery_key(OTHER.into());
        hook::pump();
        assert!(sec.get_error().starts_with("The password is not right."), "{}", sec.get_error());
        assert!(sec.get_device_failed());
        sec.invoke_new_recovery_key(BACKUP.into());
        hook::pump();
        assert_eq!(sec.get_view(), "recovery");
        assert!(!sec.get_device_failed());
        assert_eq!(sec.get_error(), "");
    });
}

#[test]
#[ignore = "writes screenshots: needs SIGNIN_SHOTS"]
fn screenshots() {
    crate::testkit::run(|| {
        let Ok(dir) = std::env::var("SIGNIN_SHOTS") else { return };
        let out = |name: &str| std::path::PathBuf::from(&dir).join(format!("{name}-light.png"));
        let fx = Fx::new(true, true);
        snap(&fx, 900, 700, &out("lock-device"));
        fx.lock().invoke_choose_password(true);
        snap(&fx, 900, 700, &out("lock-password"));
        fx.device.set(None, false);
        fx.show_lock();
        snap(&fx, 900, 700, &out("lock-password-missing"));
        let fx = Fx::new(true, true);
        fx.open_security();
        snap(&fx, 1100, 1900, &out("security"));
        // After the accessibility fixes: the lock screen in both views, in German (the longest link text), in a small window
        // (it scrolls), and Security.
        let fixed = |name: &str| std::path::PathBuf::from(&dir).join(format!("fix-{name}.png"));
        let fx = Fx::new(true, true);
        snap(&fx, 900, 700, &fixed("lock-device"));
        fx.lock().invoke_choose_password(true);
        snap(&fx, 900, 700, &fixed("lock-password"));
        fx.lock().invoke_choose_password(false);
        snap(&fx, 640, 480, &fixed("lock-device-640x480"));
        let fx = Fx::in_language(true, true, "de");
        snap(&fx, 900, 700, &fixed("lock-device-de"));
        snap(&fx, 360, 700, &fixed("lock-device-de-narrow"));
        let fx = Fx::new(true, true);
        fx.open_security();
        snap(&fx, 1100, 1900, &fixed("security"));
    });
}
