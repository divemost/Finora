//! Warnings are notices inside the window. Nothing in the program may reach for the operating system's notifications, a sound,
//! a flashing window or a badge: not a crate that does it, not a call of the system API for it.
use std::path::{Path, PathBuf};

const FORBIDDEN: [&str; 12] = [
    "notify_rust",
    "notify-rust",
    "winrt-notification",
    "mac-notification-sys",
    "UNUserNotificationCenter",
    "NSUserNotification",
    "ToastNotification",
    "Shell_NotifyIcon",
    "FlashWindow",
    "request_user_attention",
    "org.freedesktop.Notifications",
    "portal.Notification",
];

fn files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n != "target") {
                files(&path, out);
            }
        } else if path.extension().is_some_and(|e| e == "rs") || path.file_name().is_some_and(|n| n == "Cargo.toml") {
            out.push(path);
        }
    }
}

#[test]
fn no_system_notification_sound_flash_or_badge_is_used() {
    let rust = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut all = Vec::new();
    for dir in ["apps/finora/src", "crates"] {
        files(&rust.join(dir), &mut all);
    }
    all.push(rust.join("apps/finora/Cargo.toml"));
    all.push(rust.join("Cargo.lock"));
    assert!(all.len() > 50, "the scan found only {} files", all.len());
    for path in all {
        let text = std::fs::read_to_string(&path).unwrap();
        for word in FORBIDDEN {
            assert!(!text.contains(word), "{} uses {word}: warnings are shown in the window only", path.display());
        }
    }
}
