//! The Windows resources of finora.exe, written as a `.res` file for the linker: the application icon (finora.ico, shown by
//! Explorer, the taskbar and the Start menu) and the version information (product name "Finora"). Dependency free: a resource
//! compiler (`rc.exe`, `windres`) is not needed on the build machine.

use std::path::Path;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
/// English (United States), with code page 1200 (Unicode) for the strings, as the Windows tools write them.
const LANG_EN_US: u16 = 0x0409;

fn pad4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

fn u16le(v: u16) -> [u8; 2] {
    v.to_le_bytes()
}

fn u32le(v: u32) -> [u8; 4] {
    v.to_le_bytes()
}

/// One resource entry of a `.res` file: type and name are numeric ids.
fn entry(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
    out.extend(u32le(data.len() as u32));
    out.extend(u32le(32)); // header size: 8 + type (4) + name (4) + 16
    out.extend([0xFF, 0xFF]);
    out.extend(u16le(kind));
    out.extend([0xFF, 0xFF]);
    out.extend(u16le(id));
    out.extend(u32le(0)); // data version
    out.extend(u16le(0x0030)); // MOVEABLE | PURE
    out.extend(u16le(LANG_EN_US));
    out.extend(u32le(0)); // version
    out.extend(u32le(0)); // characteristics
    out.extend(data);
    pad4(out);
}

/// A block of a VS_VERSIONINFO structure: length, value length, type (0 binary, 1 text), key, padding, value, children.
fn block(key: &str, text: bool, value: &[u8], value_len: u16, children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = vec![0, 0, 0, 0];
    b[2..4].copy_from_slice(&u16le(value_len));
    b.extend(u16le(u16::from(text)));
    for unit in key.encode_utf16().chain([0]) {
        b.extend(u16le(unit));
    }
    pad4(&mut b);
    b.extend(value);
    for child in children {
        pad4(&mut b);
        b.extend(child);
    }
    let len = b.len() as u16;
    b[0..2].copy_from_slice(&u16le(len));
    b
}

fn string_value(key: &str, value: &str) -> Vec<u8> {
    let mut v = Vec::new();
    for unit in value.encode_utf16().chain([0]) {
        v.extend(u16le(unit));
    }
    block(key, true, &v, (v.len() / 2) as u16, &[])
}

fn version_info(version: [u16; 4], strings: &[(&str, String)]) -> Vec<u8> {
    let mut fixed = Vec::new();
    for v in [
        0xFEEF04BD_u32,
        0x0001_0000,
        (u32::from(version[0]) << 16) | u32::from(version[1]),
        (u32::from(version[2]) << 16) | u32::from(version[3]),
    ] {
        fixed.extend(u32le(v));
    }
    fixed.extend(fixed[8..16].to_vec()); // product version = file version
    for v in [0x3F_u32, 0, 0x0004_0004, 1 /* VFT_APP */, 0, 0, 0] {
        fixed.extend(u32le(v));
    }
    let table: Vec<Vec<u8>> = strings.iter().map(|(k, v)| string_value(k, v)).collect();
    let string_table = block("040904B0", true, &[], 0, &table);
    let string_info = block("StringFileInfo", true, &[], 0, &[string_table]);
    let mut translation = Vec::new();
    translation.extend(u16le(LANG_EN_US));
    translation.extend(u16le(1200));
    let var = block("Translation", false, &translation, 4, &[]);
    let var_info = block("VarFileInfo", true, &[], 0, &[var]);
    block("VS_VERSION_INFO", false, &fixed, fixed.len() as u16, &[string_info, var_info])
}

/// The `.res` bytes for the icon file at `ico` and the given version and product strings.
pub fn resource_file(ico: &[u8], version: [u16; 4], strings: &[(&str, String)]) -> Result<Vec<u8>, String> {
    if ico.len() < 6 || ico[0..4] != [0, 0, 1, 0] {
        return Err("not an .ico file".into());
    }
    let count = usize::from(u16::from_le_bytes([ico[4], ico[5]]));
    let mut out = Vec::new();
    // The empty first entry every .res file starts with.
    out.extend(u32le(0));
    out.extend(u32le(32));
    out.extend([0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0]);
    out.extend([0; 16]);
    let mut group = vec![0, 0, 1, 0];
    group.extend(u16le(count as u16));
    for i in 0..count {
        let e = ico.get(6 + 16 * i..6 + 16 * (i + 1)).ok_or("truncated .ico directory")?;
        let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let at = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        let image = ico.get(at..at + size).ok_or("truncated .ico image")?;
        let id = (i + 1) as u16;
        entry(&mut out, RT_ICON, id, image);
        group.extend(&e[0..8]); // width, height, colours, reserved, planes, bit count
        group.extend(u32le(size as u32));
        group.extend(u16le(id));
    }
    entry(&mut out, RT_GROUP_ICON, 1, &group);
    entry(&mut out, RT_VERSION, 1, &version_info(version, strings));
    Ok(out)
}

/// Writes `finora.res` into `dir` and returns its path.
pub fn write(ico: &Path, dir: &Path, version: &str) -> Result<std::path::PathBuf, String> {
    let bytes = std::fs::read(ico).map_err(|e| format!("{}: {e}", ico.display()))?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit()).map(|p| p.parse::<u16>().unwrap_or(0));
    let v = [(); 4].map(|()| parts.next().unwrap_or(0));
    let strings = [
        ("CompanyName", "Finora".to_string()),
        ("FileDescription", "Finora".to_string()),
        ("FileVersion", version.to_string()),
        ("InternalName", "finora".to_string()),
        ("OriginalFilename", "finora.exe".to_string()),
        ("ProductName", "Finora".to_string()),
        ("ProductVersion", version.to_string()),
    ];
    let res = dir.join("finora.res");
    std::fs::write(&res, resource_file(&bytes, v, &strings)?).map_err(|e| format!("{}: {e}", res.display()))?;
    Ok(res)
}
