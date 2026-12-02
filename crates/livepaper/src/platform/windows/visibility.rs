//! Is the wallpaper visible? Event-driven checks for windows covering a monitor.
//!
//! Nothing here polls. WinEvent hooks fire on foreground changes, minimize and
//! restore, and on moves of the *foreground* window only (the location hook is
//! scoped to that window's process and thread, so mouse movement elsewhere never
//! wakes us). Each event posts one coalesced message; the app then takes a
//! snapshot of the top-level windows and decides which monitors are covered.

use super::events::WM_VISIBILITY;
use livepaper_core::geometry::Rect;
use std::cell::Cell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MonitorFromWindow};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::BOOL;

const WS_EX_LAYERED_: u32 = 0x0008_0000;
const WS_EX_TRANSPARENT_: u32 = 0x0000_0020;
const WS_EX_TOOLWINDOW_: u32 = 0x0000_0080;
const WS_EX_NOACTIVATE_: u32 = 0x0800_0000;

/// What matters about one top-level window for the covering check.
#[derive(Clone, Debug, PartialEq)]
pub struct WindowSnapshot {
    pub rect: Rect,
    pub visible: bool,
    pub minimized: bool,
    pub cloaked: bool,
    pub ex_style: u32,
    pub class: String,
    pub ours: bool,
}

/// Could this window hide the wallpaper? Overlays (click-through layered
/// windows, tool windows, no-activate windows such as the NVIDIA overlay),
/// cloaked windows (other virtual desktops, suspended UWP apps), the shell's
/// own windows and ours never count.
pub fn is_covering_candidate(w: &WindowSnapshot) -> bool {
    if !w.visible || w.minimized || w.cloaked || w.ours {
        return false;
    }
    if matches!(w.class.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
        return false;
    }
    let x = w.ex_style;
    if x & WS_EX_LAYERED_ != 0 && x & WS_EX_TRANSPARENT_ != 0 {
        return false;
    }
    x & (WS_EX_TOOLWINDOW_ | WS_EX_NOACTIVATE_) == 0
}

/// Monitors (by id) whose work area is entirely covered by one candidate window.
pub fn covered_monitors(windows: &[WindowSnapshot], monitors: &[(String, Rect)]) -> HashSet<String> {
    let mut out = HashSet::new();
    for w in windows.iter().filter(|w| is_covering_candidate(w)) {
        for (id, work) in monitors {
            if w.rect.contains_rect(work) {
                out.insert(id.clone());
            }
        }
    }
    out
}

/// Snapshots every top-level window, topmost first.
pub fn snapshot_windows() -> Vec<WindowSnapshot> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lp.0 as *mut Vec<WindowSnapshot>) };
        unsafe {
            let visible = IsWindowVisible(h).as_bool();
            if !visible {
                return BOOL(1); // skip cheaply: most top-level windows are hidden
            }
            let mut rc = RECT::default();
            let _ = GetWindowRect(h, &mut rc);
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as _, 4);
            let mut buf = [0u16; 64];
            let n = GetClassNameW(h, &mut buf);
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            out.push(WindowSnapshot {
                rect: Rect { left: rc.left, top: rc.top, right: rc.right, bottom: rc.bottom },
                visible,
                minimized: IsIconic(h).as_bool(),
                cloaked: cloaked != 0,
                ex_style: GetWindowLongW(h, GWL_EXSTYLE) as u32,
                class: String::from_utf16_lossy(&buf[..n.max(0) as usize]),
                ours: pid == std::process::id(),
            });
        }
        BOOL(1)
    }
    let mut v = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

/// If a fullscreen D3D app, presentation mode or a "busy" fullscreen app is
/// running, the GDI device name of the monitor it's on.
pub fn fullscreen_app_monitor() -> Option<String> {
    let state = unsafe { SHQueryUserNotificationState() }.ok()?;
    if state != QUNS_BUSY && state != QUNS_RUNNING_D3D_FULL_SCREEN && state != QUNS_PRESENTATION_MODE {
        return None;
    }
    unsafe {
        let fg = GetForegroundWindow();
        let mon: HMONITOR = MonitorFromWindow(fg, MONITOR_DEFAULTTONULL);
        if mon.is_invalid() {
            return None;
        }
        let mut mi = MONITORINFOEXW { monitorInfo: MONITORINFO { cbSize: size_of::<MONITORINFOEXW>() as u32, ..Default::default() }, ..Default::default() };
        if !GetMonitorInfoW(mon, &mut mi as *mut _ as *mut MONITORINFO).as_bool() {
            return None;
        }
        let end = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
        Some(String::from_utf16_lossy(&mi.szDevice[..end]))
    }
}

thread_local! {
    static NOTIFY: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static LOCATION_HOOK: Cell<HWINEVENTHOOK> = const { Cell::new(HWINEVENTHOOK(std::ptr::null_mut())) };
}

/// Set while a `WM_VISIBILITY` is queued, so bursts of events post only one.
static PENDING: AtomicBool = AtomicBool::new(false);

/// Called by the app when it handles `WM_VISIBILITY`.
pub fn clear_pending() {
    PENDING.store(false, Ordering::SeqCst);
}

fn post_check() {
    if !PENDING.swap(true, Ordering::SeqCst) {
        let h = NOTIFY.with(|n| n.get());
        unsafe {
            let _ = PostMessageW(Some(h), WM_VISIBILITY, WPARAM(0), LPARAM(0));
        }
    }
}

/// Follows the foreground window: only its own moves and resizes are watched.
fn rehook_location(fg: HWND) {
    LOCATION_HOOK.with(|cell| unsafe {
        let old = cell.replace(HWINEVENTHOOK(std::ptr::null_mut()));
        if !old.is_invalid() {
            let _ = UnhookWinEvent(old);
        }
        if fg.is_invalid() {
            return;
        }
        let mut pid = 0u32;
        let tid = GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return;
        }
        let h = SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_event), pid, tid, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
        cell.set(h);
    });
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    match event {
        EVENT_SYSTEM_FOREGROUND => {
            rehook_location(hwnd);
            post_check();
        }
        EVENT_OBJECT_LOCATIONCHANGE => {
            // Only the window itself moving, not its caret or child objects.
            if id_object == OBJID_WINDOW.0 && id_child == CHILDID_SELF as i32 {
                post_check();
            }
        }
        _ => post_check(), // minimize start / end
    }
}

/// The installed hooks. Dropping it removes them.
pub struct Visibility {
    hooks: Vec<HWINEVENTHOOK>,
}

impl Visibility {
    /// Installs the hooks on the calling (UI) thread; results arrive as
    /// `WM_VISIBILITY` posted to `notify`.
    pub fn install(notify: HWND) -> Visibility {
        NOTIFY.with(|n| n.set(notify));
        let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
        let hooks = unsafe {
            vec![
                SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_event), 0, 0, flags),
                SetWinEventHook(EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND, None, Some(on_event), 0, 0, flags),
            ]
        };
        rehook_location(unsafe { GetForegroundWindow() });
        post_check();
        Visibility { hooks }
    }
}

impl Drop for Visibility {
    fn drop(&mut self) {
        rehook_location(HWND(std::ptr::null_mut()));
        for h in self.hooks.drain(..) {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use livepaper_core::geometry::Rect;

    const WS_EX_LAYERED: u32 = 0x0008_0000;
    const WS_EX_TRANSPARENT: u32 = 0x0000_0020;

    fn r(l: i32, t: i32, rr: i32, b: i32) -> Rect {
        Rect { left: l, top: t, right: rr, bottom: b }
    }

    fn win(rect: Rect) -> WindowSnapshot {
        WindowSnapshot { rect, visible: true, minimized: false, cloaked: false, ex_style: 0, class: "Chrome_WidgetWin_1".into(), ours: false }
    }

    fn mons() -> Vec<(String, Rect)> {
        vec![("m1".into(), r(0, 0, 2560, 1392)), ("m2".into(), r(2560, 0, 4480, 1032))]
    }

    #[test]
    fn maximized_window_covers() {
        let c = covered_monitors(&[win(r(-8, -8, 2568, 1408))], &mons());
        assert!(c.contains("m1"));
        assert!(!c.contains("m2"));
    }

    #[test]
    fn snapped_half_does_not_cover() {
        assert!(covered_monitors(&[win(r(0, 0, 1280, 1392))], &mons()).is_empty());
    }

    #[test]
    fn overlay_and_cloaked_windows_do_not_cover() {
        let mut overlay = win(r(0, 0, 2560, 1440));
        overlay.ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT;
        assert!(!is_covering_candidate(&overlay));
        let mut cloaked = win(r(0, 0, 2560, 1440));
        cloaked.cloaked = true;
        assert!(covered_monitors(&[overlay, cloaked], &mons()).is_empty());
        // Layered alone (a normal translucent-capable app) still counts.
        let mut layered = win(r(0, 0, 2560, 1440));
        layered.ex_style = WS_EX_LAYERED;
        assert!(is_covering_candidate(&layered));
    }

    #[test]
    fn taskbar_does_not_cover() {
        let mut tb = win(r(0, 0, 2560, 1440));
        tb.class = "Shell_TrayWnd".into();
        let mut desk = win(r(0, 0, 4480, 1440));
        desk.class = "Progman".into();
        let mut minimized = win(r(-8, -8, 2568, 1408));
        minimized.minimized = true;
        let mut hidden = win(r(-8, -8, 2568, 1408));
        hidden.visible = false;
        let mut ours = win(r(0, 0, 2560, 1440));
        ours.ours = true;
        assert!(covered_monitors(&[tb, desk, minimized, hidden, ours], &mons()).is_empty());
    }

    #[test]
    fn window_on_one_monitor_covers_only_that_one() {
        let c = covered_monitors(&[win(r(2560, 0, 4480, 1080))], &mons());
        assert_eq!(c.len(), 1);
        assert!(c.contains("m2"));
    }
}
