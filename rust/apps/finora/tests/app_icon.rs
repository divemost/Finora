//! The icons the window, the executable and the packages use are the Finora F files, load, and keep their transparent corners.
use std::path::PathBuf;

const SIZES: [u32; 9] = [16, 24, 32, 48, 64, 128, 256, 512, 1024];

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
fn every_png_has_its_size_a_transparent_corner_and_the_plate_colour() {
    for (name, plate) in [("icon", [0x06, 0x3B, 0x32]), ("icon-light", [0xF8, 0xF4, 0xE8])] {
        for size in SIZES {
            let image = slint::Image::load_from_path(&icons().join(format!("{name}-{size}.png"))).unwrap();
            assert_eq!((image.size().width, image.size().height), (size, size), "{name}-{size}");
            let pixels = image.to_rgba8().expect("pixels");
            let at = |x: u32, y: u32| pixels.as_slice()[(y * size + x) as usize];
            assert_eq!(at(0, 0).a, 0, "{name}-{size}: the outer corner is transparent");
            let on_plate = at(size / 10, size / 2);
            assert_eq!([on_plate.r, on_plate.g, on_plate.b, on_plate.a], [plate[0], plate[1], plate[2], 255], "{name}-{size}: plate");
        }
    }
}

#[test]
fn the_executable_and_package_icons_have_the_expected_entries() {
    let ico = std::fs::read(icons().join("finora.ico")).unwrap();
    assert_eq!(ico[0..4], [0, 0, 1, 0], "an .ico file");
    let sizes: Vec<u32> = (0..usize::from(u16::from_le_bytes([ico[4], ico[5]])))
        .map(|i| u32::from(ico[6 + 16 * i]))
        .map(|s| if s == 0 { 256 } else { s })
        .collect();
    assert_eq!(sizes, [16, 24, 32, 48, 64, 128, 256]);
    let icns = std::fs::read(icons().join("finora.icns")).unwrap();
    assert_eq!(&icns[0..4], b"icns");
    for kind in ["ic07", "ic08", "ic09", "ic10"] {
        assert!(icns.windows(4).any(|w| w == kind.as_bytes()), "{kind}");
    }
}
