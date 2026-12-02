//! The notification-area icon, its menu, notifications and the file picker.
//!
//! Standard Win32 menus and balloon notifications are used on purpose: they work
//! with the keyboard, Narrator and high-contrast themes without extra code.

use super::events::WM_TRAY;
use crate::ui_model::{MenuCmd, MenuItem};
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, DeleteObject, HGDIOBJ};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

const ICON_ID: u32 = 1;

/// The window owning the tray icon, so a panic hook can remove it.
static TRAY_OWNER: AtomicIsize = AtomicIsize::new(0);

/// Removes the tray icon owned by the app, if any. Safe to call from a panic hook.
pub fn remove_icon_after_crash() {
    let h = TRAY_OWNER.swap(0, Ordering::SeqCst);
    if h != 0 {
        let nid = NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: HWND(h as _), uID: ICON_ID, ..Default::default() };
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
    }
}

/// True when the taskbar uses the light theme (so the icon should be dark).
pub fn taskbar_is_light() -> bool {
    let mut v: u32 = 0;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as _),
            Some(&mut size),
        )
    };
    r.is_ok() && v != 0
}

/// Coverage (0..=1) of the glyph at pixel (x, y) of a 32×32 icon: a screen
/// outline with a play triangle inside.
fn glyph(x: i32, y: i32) -> f32 {
    let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
    // Screen outline: 3 px border, (2,5)..(30,25).
    let inside_outer = (2.0..30.0).contains(&fx) && (5.0..25.0).contains(&fy);
    let inside_inner = (5.0..27.0).contains(&fx) && (8.0..22.0).contains(&fy);
    if inside_outer && !inside_inner {
        return 1.0;
    }
    // Stand.
    if (13.0..19.0).contains(&fx) && (25.0..28.0).contains(&fy) {
        return 1.0;
    }
    if (9.0..23.0).contains(&fx) && (28.0..30.0).contains(&fy) {
        return 1.0;
    }
    // Play triangle: (13,10) (13,20) (21,15), with a soft 1 px edge.
    let d = [
        fx - 13.0,                                   // left edge
        ((15.0 - fy) * 8.0 - (fx - 21.0) * 5.0) / 9.43, // top edge
        ((fy - 15.0) * 8.0 - (fx - 21.0) * 5.0) / 9.43, // bottom edge
    ];
    let m = d.iter().cloned().fold(f32::MAX, f32::min);
    (m + 0.5).clamp(0.0, 1.0)
}

fn make_icon(rgb: (u8, u8, u8)) -> windows::core::Result<HICON> {
    const N: i32 = 32;
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: N,
                biHeight: -N,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let px = std::slice::from_raw_parts_mut(bits as *mut u32, (N * N) as usize);
        for y in 0..N {
            for x in 0..N {
                let a = (glyph(x, y) * 255.0) as u32;
                px[(y * N + x) as usize] = (a << 24) | ((rgb.0 as u32) << 16) | ((rgb.1 as u32) << 8) | rgb.2 as u32;
            }
        }
        let mask_bits = vec![0u8; (N * N / 8) as usize];
        let mask = CreateBitmap(N, N, 1, 1, Some(mask_bits.as_ptr() as _));
        let info = ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: color, ..Default::default() };
        let icon = CreateIconIndirect(&info);
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

fn copy_into(dst: &mut [u16], s: &str) {
    let n = dst.len() - 1;
    let mut i = 0;
    for u in s.encode_utf16().take(n) {
        dst[i] = u;
        i += 1;
    }
    dst[i] = 0;
}

pub struct Tray {
    hwnd: HWND,
    light_glyph: HICON,
    dark_glyph: HICON,
    tooltip: String,
    dark_icon: bool,
}

impl Tray {
    pub fn new(hwnd: HWND) -> windows::core::Result<Tray> {
        let light_glyph = make_icon((255, 255, 255))?;
        let dark_glyph = make_icon((32, 32, 32))?;
        let mut t = Tray { hwnd, light_glyph, dark_glyph, tooltip: "Livepaper".into(), dark_icon: taskbar_is_light() };
        t.add();
        TRAY_OWNER.store(hwnd.0 as isize, Ordering::SeqCst);
        Ok(t)
    }

    fn base(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.hwnd, uID: ICON_ID, ..Default::default() }
    }

    fn icon(&self) -> HICON {
        if self.dark_icon { self.dark_glyph } else { self.light_glyph }
    }

    /// Adds the icon (again, after Explorer restarts).
    pub fn add(&mut self) {
        let mut nid = self.base();
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = self.icon();
        copy_into(&mut nid.szTip, &self.tooltip);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_ADD, &nid);
            nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
        }
    }

    pub fn set_tooltip(&mut self, text: &str) {
        if self.tooltip == text {
            return;
        }
        self.tooltip = text.to_string();
        let mut nid = self.base();
        nid.uFlags = NIF_TIP | NIF_SHOWTIP;
        copy_into(&mut nid.szTip, text);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// `dark` = draw the dark glyph (for a light taskbar).
    pub fn set_theme_icon(&mut self, dark: bool) {
        self.dark_icon = dark;
        let mut nid = self.base();
        nid.uFlags = NIF_ICON;
        nid.hIcon = self.icon();
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// A standard Windows notification (announced by screen readers).
    pub fn notify(&self, title: &str, text: &str) {
        let mut nid = self.base();
        nid.uFlags = NIF_INFO;
        copy_into(&mut nid.szInfoTitle, title);
        copy_into(&mut nid.szInfo, text);
        nid.dwInfoFlags = NIIF_INFO | NIIF_RESPECT_QUIET_TIME;
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    pub fn remove(&mut self) {
        TRAY_OWNER.store(0, Ordering::SeqCst);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.base());
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyIcon(self.light_glyph);
            let _ = DestroyIcon(self.dark_glyph);
        }
    }
}

/// Shows `items` as a popup menu at the cursor and returns the chosen command.
/// Runs a modal loop: don't hold app state borrowed across this call.
pub fn show_menu(hwnd: HWND, items: &[MenuItem]) -> Option<MenuCmd> {
    fn build(items: &[MenuItem], cmds: &mut Vec<MenuCmd>) -> windows::core::Result<HMENU> {
        unsafe {
            let menu = CreatePopupMenu()?;
            for it in items {
                if it.separator {
                    AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null())?;
                    continue;
                }
                let label: Vec<u16> = it.label.encode_utf16().chain([0]).collect();
                let mut flags = MF_STRING;
                if it.checked {
                    flags |= MF_CHECKED;
                }
                if !it.enabled {
                    flags |= MF_GRAYED;
                }
                if !it.children.is_empty() {
                    let sub = build(&it.children, cmds)?;
                    AppendMenuW(menu, flags | MF_POPUP, sub.0 as usize, PCWSTR(label.as_ptr()))?;
                } else if let Some(c) = it.cmd {
                    cmds.push(c);
                    AppendMenuW(menu, flags, cmds.len(), PCWSTR(label.as_ptr()))?;
                }
            }
            Ok(menu)
        }
    }
    let mut cmds = Vec::new();
    let menu = build(items, &mut cmds).ok()?;
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Required so the menu closes when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let id = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0, pt.x, pt.y, hwnd, None);
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        let id = id.0 as usize;
        if id == 0 { None } else { cmds.get(id - 1).copied() }
    }
}

/// The file picker, filtered to supported videos and GIFs. COM (STA) must be
/// initialised on the calling thread. Runs a modal loop.
pub fn choose_file(owner: HWND, title: &str) -> Option<PathBuf> {
    unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let filters = [
            COMDLG_FILTERSPEC { pszName: w!("Videos and GIFs"), pszSpec: w!("*.mp4;*.mov;*.mkv;*.webm;*.wmv;*.avi;*.m4v;*.gif") },
            COMDLG_FILTERSPEC { pszName: w!("All files"), pszSpec: w!("*.*") },
        ];
        dlg.SetFileTypes(&filters).ok()?;
        let t: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let _ = dlg.SetTitle(PCWSTR(t.as_ptr()));
        let _ = dlg.SetOptions(dlg.GetOptions().ok()? | FOS_FILEMUSTEXIST | FOS_FORCEFILESYSTEM);
        dlg.Show(Some(owner)).ok()?;
        let item = dlg.GetResult().ok()?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as _));
        s.map(PathBuf::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glyph_has_outline_and_triangle() {
        assert_eq!(glyph(3, 15), 1.0, "left border");
        assert_eq!(glyph(16, 15), 1.0, "inside triangle");
        assert_eq!(glyph(8, 15), 0.0, "screen interior");
        assert_eq!(glyph(0, 0), 0.0, "corner");
    }

    #[test]
    fn icons_can_be_created() {
        let a = make_icon((255, 255, 255)).unwrap();
        let b = make_icon((32, 32, 32)).unwrap();
        unsafe {
            let _ = DestroyIcon(a);
            let _ = DestroyIcon(b);
        }
    }
}
