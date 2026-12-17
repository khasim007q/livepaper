//! Gives livepaper.exe its icon (shown by Explorer, the desktop shortcut and the
//! Start menu). The icon is drawn by the same code as the tray icon, rendered at
//! each size Windows asks for, and linked in as a compiled resource (.res), so no
//! resource compiler or extra crate is needed.

#[allow(dead_code)]
#[path = "../livepaper-core/src/icon.rs"]
mod icon;

const SIZES: [u32; 8] = [16, 20, 24, 32, 40, 48, 64, 256];
const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const RT_VERSION: u16 = 16;
const LANG_EN_US: u16 = 0x0409;
const CP_UNICODE: u16 = 0x04B0;

/// One entry of a .res file, with numeric type and name.
fn res_entry(out: &mut Vec<u8>, kind: u16, id: u16, flags: u16, data: &[u8]) {
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(32u32.to_le_bytes()); // header size
    out.extend([0xFF, 0xFF]);
    out.extend(kind.to_le_bytes());
    out.extend([0xFF, 0xFF]);
    out.extend(id.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // data version
    out.extend(flags.to_le_bytes());
    out.extend(if kind == 0 { 0u16 } else { LANG_EN_US }.to_le_bytes());
    out.extend(0u32.to_le_bytes()); // version
    out.extend(0u32.to_le_bytes()); // characteristics
    out.extend(data);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

/// An icon image as Windows stores it: a 32-bit DIB (bottom-up, doubled height)
/// followed by an all-clear AND mask.
fn icon_image(size: u32) -> Vec<u8> {
    let style = icon::Style { ink: [32, 32, 32], paper: Some([255, 255, 255]) };
    let px = icon::render(size, 0.0, &style);
    let mask_row = size.div_ceil(32) * 4;
    let mut d = Vec::new();
    d.extend(40u32.to_le_bytes());
    d.extend((size as i32).to_le_bytes());
    d.extend((size as i32 * 2).to_le_bytes());
    d.extend(1u16.to_le_bytes());
    d.extend(32u16.to_le_bytes());
    d.extend(0u32.to_le_bytes()); // BI_RGB
    d.extend((size * size * 4 + mask_row * size).to_le_bytes());
    d.extend([0u8; 16]);
    for y in (0..size).rev() {
        for x in 0..size {
            d.extend(px[(y * size + x) as usize].to_le_bytes()); // B, G, R, A
        }
    }
    d.extend(vec![0u8; (mask_row * size) as usize]);
    d
}

fn utf16z(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity((s.len() + 1) * 2);
    for u in s.encode_utf16() {
        out.extend(u.to_le_bytes());
    }
    out.extend(0u16.to_le_bytes());
    out
}

fn align4(buf: &mut Vec<u8>) {
    while !buf.len().is_multiple_of(4) {
        buf.push(0);
    }
}

/// Builds a Win32 `VS_VERSIONINFO`-style tree node with 4-byte DWORD alignment.
fn version_block(key: &str, wtype: u16, value_len: u16, value: &[u8], children: &[Vec<u8>]) -> Vec<u8> {
    let mut b = Vec::new();
    b.extend(0u16.to_le_bytes()); // wLength placeholder
    b.extend(value_len.to_le_bytes());
    b.extend(wtype.to_le_bytes());
    b.extend(utf16z(key));
    if !value.is_empty() || !children.is_empty() {
        align4(&mut b);
    }
    b.extend(value);
    for (i, child) in children.iter().enumerate() {
        align4(&mut b);
        b.extend(child);
        if i + 1 < children.len() {
            align4(&mut b);
        }
    }
    let len = u16::try_from(b.len()).expect("VS_VERSION_INFO block exceeds u16");
    b[0..2].copy_from_slice(&len.to_le_bytes());
    b
}

fn version_string(key: &str, value: &str) -> Vec<u8> {
    let val_bytes = utf16z(value);
    let val_wchars = u16::try_from(val_bytes.len() / 2).expect("version string too long");
    version_block(key, 1, val_wchars, &val_bytes, &[])
}

fn version_info_resource(pkg_version: &str) -> Vec<u8> {
    let mut parts = pkg_version.split('.');
    let major: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let minor: u16 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let patch: u16 = parts.next().and_then(|s| s.split('-').next()).and_then(|s| s.parse().ok()).unwrap_or(0);
    let build: u16 = 0;

    let ver_ms = ((major as u32) << 16) | (minor as u32);
    let ver_ls = ((patch as u32) << 16) | (build as u32);
    let ver4 = format!("{major}.{minor}.{patch}.{build}");

    let mut fixed = Vec::with_capacity(52);
    for dword in [
        0xFEEF_04BDu32, // dwSignature
        0x0001_0000,    // dwStrucVersion
        ver_ms,         // dwFileVersionMS
        ver_ls,         // dwFileVersionLS
        ver_ms,         // dwProductVersionMS
        ver_ls,         // dwProductVersionLS
        0x0000_003F,    // dwFileFlagsMask (VS_FFI_FILEFLAGSMASK)
        0,              // dwFileFlags
        0x0004_0004,    // dwFileOS (VOS_NT_WINDOWS32)
        0x0000_0001,    // dwFileType (VFT_APP)
        0,              // dwFileSubtype
        0,              // dwFileDateMS
        0,              // dwFileDateLS
    ] {
        fixed.extend(dword.to_le_bytes());
    }

    let strings = vec![
        version_string("CompanyName", "Livepaper"),
        version_string("FileDescription", "Livepaper — Lightweight Live Wallpaper"),
        version_string("FileVersion", &ver4),
        version_string("InternalName", "livepaper"),
        version_string("OriginalFilename", "livepaper.exe"),
        version_string("ProductName", "Livepaper"),
        version_string("ProductVersion", &ver4),
    ];
    let string_table = version_block(&format!("{LANG_EN_US:04X}{CP_UNICODE:04X}"), 1, 0, &[], &strings);
    let string_file_info = version_block("StringFileInfo", 1, 0, &[], &[string_table]);

    let mut translation = Vec::with_capacity(4);
    translation.extend(LANG_EN_US.to_le_bytes());
    translation.extend(CP_UNICODE.to_le_bytes());
    let var_entry = version_block("Translation", 0, translation.len() as u16, &translation, &[]);
    let var_file_info = version_block("VarFileInfo", 1, 0, &[], &[var_entry]);

    version_block("VS_VERSION_INFO", 0, fixed.len() as u16, &fixed, &[string_file_info, var_file_info])
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../livepaper-core/src/icon.rs");
    println!("cargo:rerun-if-env-changed=CARGO_PKG_VERSION");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") || std::env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc") {
        return;
    }
    // Windows' modern common controls (version 6): the list control's view switching and
    // the current visual style. For every target, so test binaries get them too.
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
    );
    let mut res = Vec::new();
    res_entry(&mut res, 0, 0, 0, &[]); // a .res file starts with an empty entry
    let mut group = Vec::new();
    group.extend(0u16.to_le_bytes());
    group.extend(1u16.to_le_bytes()); // icons
    group.extend((SIZES.len() as u16).to_le_bytes());
    for (i, &s) in SIZES.iter().enumerate() {
        let img = icon_image(s);
        let id = i as u16 + 1;
        res_entry(&mut res, RT_ICON, id, 0x1010, &img);
        let dim = if s >= 256 { 0 } else { s as u8 };
        group.extend([dim, dim, 0, 0]);
        group.extend(1u16.to_le_bytes());
        group.extend(32u16.to_le_bytes());
        group.extend((img.len() as u32).to_le_bytes());
        group.extend(id.to_le_bytes());
    }
    // Explorer shows the first icon group as the exe's icon.
    res_entry(&mut res, RT_GROUP_ICON, 1, 0x1030, &group);
    let pkg_version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let ver_res = version_info_resource(&pkg_version);
    res_entry(&mut res, RT_VERSION, 1, 0x0030, &ver_res);
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("livepaper-icon.res");
    std::fs::write(&path, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", path.display());
}
