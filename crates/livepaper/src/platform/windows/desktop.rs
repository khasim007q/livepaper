//! Placing our windows behind the desktop icons.
//!
//! Sending Progman the undocumented `0x052C` message makes Explorer create a
//! `WorkerW` window that sits between the wallpaper and the icons. Windows 11 24H2
//! made that WorkerW a child of Progman; older builds make it a top-level window.

use livepaper_core::geometry::Rect;
use std::cell::Cell;
use std::sync::Once;
use std::sync::atomic::{AtomicIsize, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{ClientToScreen, RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, RedrawWindow};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopLayout {
    /// Windows 11 24H2+: WorkerW is a child of Progman.
    Modern,
    /// Older: WorkerW is a top-level window behind the icon host.
    Legacy,
}

#[derive(Clone, Copy, Debug)]
pub struct DesktopHost {
    pub worker: HWND,
    pub layout: DesktopLayout,
    /// The worker's client (0,0) in virtual-screen physical pixels.
    pub origin: (i32, i32),
}

// HWNDs are plain handles; they may be used from any thread for these calls.
unsafe impl Send for DesktopHost {}

/// Converts a virtual-screen rectangle into the host window's client coordinates.
pub fn to_host_coords(rect: Rect, origin: (i32, i32)) -> Rect {
    Rect {
        left: rect.left - origin.0,
        top: rect.top - origin.1,
        right: rect.right - origin.0,
        bottom: rect.bottom - origin.1,
    }
}

fn not_found() -> windows::core::Error {
    windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL)
}

/// Finds the legacy top-level `WorkerW` that sits immediately behind the top-level
/// window hosting `SHELLDLL_DefView`.
unsafe fn find_legacy_worker() -> Option<HWND> {
    unsafe extern "system" fn find(top: HWND, out: LPARAM) -> BOOL {
        unsafe {
            if FindWindowExW(Some(top), None, w!("SHELLDLL_DefView"), None).is_ok()
                && let Ok(ww) = FindWindowExW(None, Some(top), w!("WorkerW"), None)
            {
                *(out.0 as *mut HWND) = ww;
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut ww = HWND::default();
    let _ = unsafe { EnumWindows(Some(find), LPARAM(&mut ww as *mut HWND as isize)) };
    (!ww.is_invalid()).then_some(ww)
}

/// Finds (creating if needed) the window that sits behind the desktop icons.
pub fn attach() -> windows::core::Result<DesktopHost> {
    unsafe {
        let progman = FindWindowW(w!("Progman"), None)?;
        let mut result = 0usize;
        SendMessageTimeoutW(progman, 0x052C, WPARAM(0xD), LPARAM(0x1), SMTO_NORMAL, 1000, Some(&mut result));

        let (worker, layout) = if let Ok(defview) = FindWindowExW(Some(progman), None, w!("SHELLDLL_DefView"), None)
            && let Ok(child) = FindWindowExW(Some(progman), Some(defview), w!("WorkerW"), None)
        {
            (child, DesktopLayout::Modern)
        } else if let Some(ww) = find_legacy_worker() {
            (ww, DesktopLayout::Legacy)
        } else {
            return Err(not_found());
        };
        let mut p = POINT::default();
        let _ = ClientToScreen(worker, &mut p);
        Ok(DesktopHost { worker, layout, origin: (p.x, p.y) })
    }
}

unsafe extern "system" fn monitor_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Our swap chain paints everything; skip GDI erasing to avoid flicker.
        WM_ERASEBKGND => LRESULT(1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_DESTROY => {
            let notify = LOST_NOTIFY.load(Ordering::Relaxed);
            if notify != 0 && !DESTROYING.with(|d| d.get()) {
                unsafe {
                    let _ = PostMessageW(Some(HWND(notify as *mut _)), crate::platform::windows::events::WM_DESKTOP_LOST, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

const MONITOR_CLASS: PCWSTR = w!("Livepaper.Monitor");

fn register_class() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| unsafe {
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(monitor_wndproc),
            hInstance: GetModuleHandleW(None).unwrap_or_default().into(),
            lpszClassName: MONITOR_CLASS,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassExW(&wc);
    });
}

/// Creates a child window of the host covering `rect` (virtual-screen coordinates).
/// The calling thread must pump messages for as long as the window exists.
pub fn create_monitor_window(host: &DesktopHost, rect: Rect) -> windows::core::Result<HWND> {
    register_class();
    let r = to_host_coords(rect, host.origin);
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_NOACTIVATE,
            MONITOR_CLASS,
            w!("Livepaper"),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            r.left,
            r.top,
            r.width(),
            r.height(),
            Some(host.worker),
            None,
            Some(GetModuleHandleW(None)?.into()),
            None,
        )?;
        let _ = SetWindowPos(hwnd, Some(HWND_TOP), r.left, r.top, r.width(), r.height(), SWP_NOACTIVATE | SWP_SHOWWINDOW);
        Ok(hwnd)
    }
}

/// Window that hears about monitor windows destroyed by someone else.
static LOST_NOTIFY: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static DESTROYING: Cell<bool> = const { Cell::new(false) };
}

/// When a monitor window is destroyed other than by [destroy_monitor_window]
/// (its parent WorkerW went away), `WM_DESKTOP_LOST` is posted to `hwnd`.
pub fn set_lost_notify(hwnd: HWND) {
    LOST_NOTIFY.store(hwnd.0 as isize, Ordering::Relaxed);
}

pub fn destroy_monitor_window(hwnd: HWND) {
    DESTROYING.with(|d| d.set(true));
    unsafe {
        let _ = DestroyWindow(hwnd);
    }
    DESTROYING.with(|d| d.set(false));
}

/// Makes Explorer redraw the normal wallpaper (after our windows are gone, or at
/// startup after a crash left a stale frame). Safe to call from any thread.
pub fn repaint_wallpaper() {
    unsafe {
        let mut buf = [0u16; 1024];
        if SystemParametersInfoW(SPI_GETDESKWALLPAPER, buf.len() as u32, Some(buf.as_mut_ptr() as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok() {
            // Re-applying the current image (without saving to the profile) forces a repaint.
            let _ = SystemParametersInfoW(SPI_SETDESKWALLPAPER, 0, Some(buf.as_mut_ptr() as _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        }
        if let Ok(progman) = FindWindowW(w!("Progman"), None) {
            let _ = RedrawWindow(Some(progman), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW);
        }
        if let Some(worker) = find_legacy_worker() {
            let _ = RedrawWindow(Some(worker), None, None, RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use livepaper_core::geometry::Rect;

    #[test]
    fn foreign_destroy_of_our_window_is_reported() {
        use crate::platform::windows::events::{WM_DESKTOP_LOST, create_hidden_window};
        unsafe extern "system" fn def(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
            unsafe { DefWindowProcW(h, m, w, l) }
        }
        let notify = create_hidden_window(Some(def)).unwrap();
        set_lost_notify(notify);
        // Stand-in for Explorer's WorkerW.
        let parent = create_hidden_window(Some(def)).unwrap();
        let host = DesktopHost { worker: parent, layout: DesktopLayout::Modern, origin: (0, 0) };
        let rect = Rect { left: 0, top: 0, right: 64, bottom: 64 };
        let pending = |hwnd| unsafe {
            let mut m = MSG::default();
            PeekMessageW(&mut m, Some(hwnd), WM_DESKTOP_LOST, WM_DESKTOP_LOST, PM_REMOVE).as_bool()
        };
        // Our own destroy is not a loss.
        let ours = create_monitor_window(&host, rect).unwrap();
        destroy_monitor_window(ours);
        assert!(!pending(notify), "own destroy reported as lost");
        // The parent going away takes our window with it: report it.
        let _child = create_monitor_window(&host, rect).unwrap();
        unsafe { DestroyWindow(parent).unwrap() };
        assert!(pending(notify), "loss not reported");
        unsafe { let _ = DestroyWindow(notify); }
    }

    #[test]
    fn host_coords_offset_negative_origin() {
        let o = (-1920, 0);
        assert_eq!(
            to_host_coords(Rect { left: -1920, top: 0, right: 0, bottom: 1080 }, o),
            Rect { left: 0, top: 0, right: 1920, bottom: 1080 }
        );
        assert_eq!(
            to_host_coords(Rect { left: 0, top: 0, right: 2560, bottom: 1440 }, o),
            Rect { left: 1920, top: 0, right: 4480, bottom: 1440 }
        );
    }
}
