//! The notification-area icon, its menu, notifications and the file picker.
//!
//! Standard Win32 menus and balloon notifications are used on purpose: they work
//! with the keyboard, Narrator and high-contrast themes without extra code.

use super::events::WM_TRAY;
use crate::ui_model::{MenuCmd, MenuItem};
use livepaper_core::icon::Morph;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::Instant;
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

/// Line colour: dark on a light taskbar, white on a dark one.
fn ink(dark: bool) -> [u8; 3] {
    if dark { [32, 32, 32] } else { [255, 255, 255] }
}

/// The tray's icon size in pixels: 16 at 100 % scaling, 24 at 150 %, 32 at 200 %.
fn tray_icon_size() -> u32 {
    use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetSystemMetricsForDpi};
    let s = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, GetDpiForSystem()) };
    (s.max(16) as u32).min(64)
}

/// The Livepaper icon at `size` px in `ink`; `paused` runs from 0 (play mark) to 1 (pause mark).
fn make_icon(size: u32, ink: [u8; 3], paused: f32) -> windows::core::Result<HICON> {
    let n = size as i32;
    let pixels = livepaper_core::icon::render_tray_icon(size, paused, &livepaper_core::icon::Style { ink, paper: None });
    unsafe {
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: n,
                biHeight: -n,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let color = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)?;
        std::slice::from_raw_parts_mut(bits as *mut u32, pixels.len()).copy_from_slice(&pixels);
        // The mask is unused with a 32-bit image, but rows must be WORD-aligned.
        let mask_bits = vec![0u8; ((n + 15) / 16 * 2 * n) as usize];
        let mask = CreateBitmap(n, n, 1, 1, Some(mask_bits.as_ptr() as _));
        let info = ICONINFO { fIcon: true.into(), hbmMask: mask, hbmColor: color, ..Default::default() };
        let icon = CreateIconIndirect(&info);
        let _ = DeleteObject(HGDIOBJ(color.0));
        let _ = DeleteObject(HGDIOBJ(mask.0));
        icon
    }
}

fn copy_into(dst: &mut [u16], s: &str) {
    if dst.is_empty() {
        return;
    }
    let limit = dst.len() - 1;
    let mut i = 0;
    let mut buf = [0u16; 2];
    for ch in s.chars() {
        let encoded = ch.encode_utf16(&mut buf);
        if i + encoded.len() > limit {
            break;
        }
        dst[i..i + encoded.len()].copy_from_slice(encoded);
        i += encoded.len();
    }
    dst[i] = 0;
}

fn begin_morph(morph: &mut Morph, animating: &mut bool, last_frame: &mut Instant, paused: bool) -> bool {
    let needs = morph.set_paused(paused);
    if needs && !*animating {
        *animating = true;
        *last_frame = Instant::now();
        true
    } else {
        false
    }
}

fn step_morph(morph: &mut Morph, animating: &mut bool, last_frame: &mut Instant) -> bool {
    let ms = last_frame.elapsed().as_millis().min(u32::MAX as u128) as u32;
    *last_frame = Instant::now();
    let more = morph.step(ms.max(1));
    *animating = more;
    more
}

/// Time between frames of the play ↔ pause morph (about 8 frames).
pub const ANIM_FRAME_MS: u32 = 30;

pub struct Tray {
    hwnd: HWND,
    icon: HICON,
    tooltip: String,
    dark_icon: bool,
    size: u32,
    morph: Morph,
    last_frame: Instant,
    animating: bool,
    added: bool,
}

impl Tray {
    pub fn new(hwnd: HWND) -> windows::core::Result<Tray> {
        let dark_icon = taskbar_is_light();
        let size = tray_icon_size();
        let morph = Morph::new(false);
        let icon = make_icon(size, ink(dark_icon), morph.pos())?;
        let mut t = Tray {
            hwnd,
            icon,
            tooltip: "Livepaper".into(),
            dark_icon,
            size,
            morph,
            last_frame: Instant::now(),
            animating: false,
            added: false,
        };
        t.add();
        TRAY_OWNER.store(hwnd.0 as isize, Ordering::SeqCst);
        Ok(t)
    }

    fn base(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: self.hwnd, uID: ICON_ID, ..Default::default() }
    }

    fn icon(&self) -> HICON {
        self.icon
    }

    pub fn is_added(&self) -> bool {
        self.added
    }

    pub fn ensure_added(&mut self) -> bool {
        if self.added { true } else { self.add() }
    }

    /// Draws the current frame and shows it.
    fn redraw(&mut self) {
        let Ok(new) = make_icon(self.size, ink(self.dark_icon), self.morph.pos()) else { return };
        let old = std::mem::replace(&mut self.icon, new);
        if !self.added {
            self.add();
        } else {
            let mut nid = self.base();
            nid.uFlags = NIF_ICON;
            nid.hIcon = self.icon;
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
        }
        unsafe {
            let _ = DestroyIcon(old);
        }
    }

    /// Switches the icon between the play and pause marks. Returns true if a morph
    /// started: call [`Tray::anim_step`] every [`ANIM_FRAME_MS`] until it returns false.
    pub fn set_paused(&mut self, paused: bool) -> bool {
        begin_morph(&mut self.morph, &mut self.animating, &mut self.last_frame, paused)
    }

    /// Shows the next frame of the morph. Returns false once it has finished.
    pub fn anim_step(&mut self) -> bool {
        let more = step_morph(&mut self.morph, &mut self.animating, &mut self.last_frame);
        self.redraw();
        more
    }

    /// Adds the icon (again, after Explorer restarts). Returns true if registration succeeded.
    pub fn add(&mut self) -> bool {
        let mut nid = self.base();
        nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        nid.uCallbackMessage = WM_TRAY;
        nid.hIcon = self.icon();
        copy_into(&mut nid.szTip, &self.tooltip);
        let ok = unsafe {
            let ok = Shell_NotifyIconW(NIM_ADD, &nid).as_bool();
            if ok {
                nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                let _ = Shell_NotifyIconW(NIM_SETVERSION, &nid);
            }
            ok
        };
        self.added = ok;
        ok
    }

    pub fn set_tooltip(&mut self, text: &str) {
        if self.tooltip == text && self.added {
            return;
        }
        self.tooltip = text.to_string();
        if !self.added {
            self.add();
            return;
        }
        let mut nid = self.base();
        nid.uFlags = NIF_TIP | NIF_SHOWTIP;
        copy_into(&mut nid.szTip, text);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }

    /// `dark` = draw the dark glyph (for a light taskbar). Also picks up a change of
    /// display scaling, which arrives with the same settings broadcast.
    pub fn set_theme_icon(&mut self, dark: bool) {
        self.dark_icon = dark;
        self.size = tray_icon_size();
        self.redraw();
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
        self.added = false;
        TRAY_OWNER.store(0, Ordering::SeqCst);
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &self.base());
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyIcon(self.icon);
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
    fn icons_can_be_created_at_every_tray_size_and_frame() {
        for size in [16, 20, 24, 30, 32, 40, 48, 64] {
            for t in [0.0, 0.5, 1.0] {
                let i = make_icon(size, ink(true), t).unwrap();
                unsafe {
                    let _ = DestroyIcon(i);
                }
            }
        }
        assert!((16..=64).contains(&tray_icon_size()));
    }

    #[test]
    fn copy_into_truncates_astral_chars_without_unpaired_surrogates() {
        // Buffer of 5 u16s -> 4 payload slots + NUL terminator.
        // "abc🔥": 'a','b','c' take 3 units, '🔥' needs 2 units (surrogate pair) -> must stop before '🔥'.
        let mut buf = [0xFFFFu16; 5];
        copy_into(&mut buf, "abc🔥def");
        let nul = buf.iter().position(|&u| u == 0).expect("NUL terminator missing");
        let decoded = String::from_utf16(&buf[..nul]).expect("must not contain unpaired surrogate");
        assert_eq!(decoded, "abc");

        // Buffer of 6 u16s -> 5 payload slots -> "abc🔥" fits cleanly.
        let mut buf2 = [0xFFFFu16; 6];
        copy_into(&mut buf2, "abc🔥def");
        let nul2 = buf2.iter().position(|&u| u == 0).expect("NUL terminator missing");
        let decoded2 = String::from_utf16(&buf2[..nul2]).expect("must be valid UTF-16");
        assert_eq!(decoded2, "abc🔥");
    }

    #[test]
    fn repeated_set_paused_while_animating_does_not_stall_morph() {
        let mut morph = Morph::new(false);
        let mut animating = false;
        let mut last_frame = Instant::now();

        // Transitioning from !animating -> animating starts the morph and returns true.
        assert!(begin_morph(&mut morph, &mut animating, &mut last_frame, true));
        assert!(animating);

        // Simulate 40 ms elapsed and repeated WM_MOUSEMOVE hover calls to set_paused(true).
        let earlier = Instant::now() - std::time::Duration::from_millis(40);
        last_frame = earlier;
        assert!(!begin_morph(&mut morph, &mut animating, &mut last_frame, true));
        assert!(animating);
        assert_eq!(last_frame, earlier, "hover must not reset last_frame while morphing");

        // Advancing morph eventually completes and clears animating.
        for _ in 0..300 {
            if !step_morph(&mut morph, &mut animating, &mut last_frame) {
                break;
            }
        }
        assert!(!animating);
        assert_eq!(morph.pos(), 1.0);

        // Once finished, reversing starts a new morph cleanly.
        assert!(begin_morph(&mut morph, &mut animating, &mut last_frame, false));
        assert!(animating);
    }
}
