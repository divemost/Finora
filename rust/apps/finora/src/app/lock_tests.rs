//! The lock screen: the code field, and what a failed unlock shows and keeps. No event loop: `lock_failed` is called as the
//! answer of the service would call it.
use crate::pages::year::testkit::Harness;
use crate::Lock;
use kb_service::{AppError, AppService, CoreService};
use serde_json::json;
use slint::ComponentHandle;
use std::sync::Arc;

fn harness() -> Harness {
    let service: Arc<dyn AppService> = Arc::new(CoreService::temporary(true).expect("service"));
    Harness::new(service, "light", "en")
}

fn status(mode: &str, device: &str) -> serde_json::Value {
    json!({ "state": "locked", "mode": mode, "device": device, "twoFactor": true, "rememberedUntil": null, "throttleSeconds": 0 })
}

fn draw(h: &Harness) {
    kb_ui::shot::open(&h.window, &h.ui, 900, 800, 1.0);
    for _ in 0..3 {
        drop(kb_ui::shot::pixels(&h.window));
    }
}

#[test]
fn a_pasted_code_with_a_space_or_dash_is_accepted_and_the_device_screen_starts_in_the_code_field() {
    crate::testkit::run(|| {
        let h = harness();
        h.ctl.show_lock(&h.ui, &status("device", "touch-id"));
        draw(&h);
        let lock = h.ui.global::<Lock>();
        assert_eq!(lock.get_device_name(), "Touch ID");
        // No click: with a device the code field has the focus from the start.
        kb_ui::shot::type_text(&h.window, "123 45-6");
        assert_eq!(lock.get_code(), "123456");
        // Letters, and more than six digits, are refused.
        kb_ui::shot::type_text(&h.window, "7a");
        assert_eq!(lock.get_code(), "123456");
    });
}

#[test]
fn a_failed_device_check_keeps_the_code_a_cancelled_one_shows_nothing_and_a_wrong_code_clears_it() {
    crate::testkit::run(|| {
        let h = harness();
        h.ctl.show_lock(&h.ui, &status("device", "touch-id"));
        let lock = h.ui.global::<Lock>();
        lock.set_code("123456".into());
        lock.set_busy(true);

        h.ctl.lock_failed(&h.ui, &AppError::new("auth.device_failed", "x"));
        assert!(lock.get_error().starts_with("Couldn’t unlock with Touch ID."), "{}", lock.get_error());
        assert!(lock.get_error().contains("AUTH-005"));
        assert_eq!((lock.get_code().as_str(), lock.get_busy(), lock.get_focus_device()), ("123456", false, 1));

        h.ctl.lock_failed(&h.ui, &AppError::new("auth.device_cancelled", "x"));
        assert_eq!((lock.get_error().as_str(), lock.get_code().as_str(), lock.get_focus_device()), ("", "123456", 2));

        h.ctl.lock_failed(&h.ui, &AppError::new("auth.device_unavailable", "x"));
        assert!(lock.get_error().starts_with("Touch ID isn’t available"), "{}", lock.get_error());

        h.ctl.lock_failed(&h.ui, &AppError::new("auth.failed", "x"));
        assert!(lock.get_error().starts_with(&h.ctl.cat.t("auth.wrongCode")), "{}", lock.get_error());
        assert_eq!((lock.get_code().as_str(), lock.get_focus_first()), ("", 1));
    });
}
