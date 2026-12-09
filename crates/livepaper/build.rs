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
const LANG_EN_US: u16 = 0x0409;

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

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=../livepaper-core/src/icon.rs");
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
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("livepaper-icon.res");
    std::fs::write(&path, res).unwrap();
    println!("cargo:rustc-link-arg-bins={}", path.display());
}
