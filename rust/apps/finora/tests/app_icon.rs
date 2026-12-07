//! The icons the window, the executable and the packages use are the Finora F files and load.
use std::path::PathBuf;

fn icons() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/icons")
}

#[test]
fn the_window_icon_loads_at_256_px() {
    // ui/app.slint names this file in `icon:`.
    let image = slint::Image::load_from_path(&icons().join("icon-256.png")).expect("icon-256.png loads");
    assert_eq!((image.size().width, image.size().height), (256, 256));
}

#[test]
fn the_executable_and_package_icons_exist_in_the_standard_sizes() {
    let ico = std::fs::read(icons().join("finora.ico")).unwrap();
    assert_eq!(ico[0..4], [0, 0, 1, 0], "an .ico file");
    assert_eq!(u16::from_le_bytes([ico[4], ico[5]]), 7, "16, 24, 32, 48, 64, 128, 256");
    let icns = std::fs::read(icons().join("finora.icns")).unwrap();
    assert_eq!(&icns[0..4], b"icns");
    for size in [16, 24, 32, 48, 64, 128, 256, 512, 1024] {
        assert!(icons().join(format!("icon-{size}.png")).is_file(), "icon-{size}.png");
    }
}
