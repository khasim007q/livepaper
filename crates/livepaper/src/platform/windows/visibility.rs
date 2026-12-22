//! Is the wallpaper visible? Event-driven checks for windows covering a monitor.
//!
//! Nothing here polls. WinEvent hooks fire on foreground changes, minimize and
//! restore, and on moves of the *foreground* window only (the location hook is
//! scoped to that window's process and thread, so mouse movement elsewhere never
//! wakes us), and on windows being cloaked (another virtual desktop). Hides and
//! closes are hooked only while a window covers a monitor. Each event posts one
//! coalesced message; the app then takes a
//! snapshot of the top-level windows and decides which monitors are covered.

use super::events::WM_VISIBILITY;
use livepaper_core::geometry::Rect;
use std::cell::Cell;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONULL, MONITORINFO, MONITORINFOEXW, MonitorFromWindow};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{QUNS_BUSY, QUNS_PRESENTATION_MODE, QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, w};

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

/// Edge tolerance (px) for the covering check: an auto-hidden taskbar reserves
/// a 1–2 px edge strip on the monitor, which a maximized window does not cover.
const COVER_TOLERANCE_PX: i32 = 2;

fn expanded(rect: Rect, tol: i32) -> Rect {
    Rect {
        left: rect.left.saturating_sub(tol),
        top: rect.top.saturating_sub(tol),
        right: rect.right.saturating_add(tol),
        bottom: rect.bottom.saturating_add(tol),
    }
}

/// True when `fg` is a real foreground covering candidate whose bounds cover
/// `monitor_bounds` within `COVER_TOLERANCE_PX`. Guards `SHQueryUserNotificationState`
/// (`QUNS_BUSY` / `QUNS_RUNNING_D3D_FULL_SCREEN`) against false pauses when the
/// desktop, taskbar, overlays, Livepaper itself, or a small window is foreground.
pub fn is_fullscreen_candidate(fg: &WindowSnapshot, monitor_bounds: Rect) -> bool {
    is_covering_candidate(fg)
        && fg.rect.width() > 0
        && fg.rect.height() > 0
        && expanded(fg.rect, COVER_TOLERANCE_PX).contains_rect(&monitor_bounds)
}

/// Monitors (by id) whose work area is covered (within 2 px on each edge) by one candidate window.
pub fn covered_monitors(windows: &[WindowSnapshot], monitors: &[(String, Rect)]) -> HashSet<String> {
    let mut out = HashSet::new();
    for w in windows.iter().filter(|w| is_covering_candidate(w)) {
        if w.rect.width() <= 0 || w.rect.height() <= 0 {
            continue;
        }
        let rect = expanded(w.rect, COVER_TOLERANCE_PX);
        for (id, work) in monitors {
            if rect.contains_rect(work) {
                out.insert(id.clone());
            }
        }
    }
    out
}

fn snapshot_window(h: HWND) -> Option<WindowSnapshot> {
    if h.is_invalid() {
        return None;
    }
    unsafe {
        let visible = IsWindowVisible(h).as_bool();
        if !visible {
            return None; // skip cheaply: most top-level windows are hidden
        }
        let ex_style = GetWindowLongW(h, GWL_EXSTYLE) as u32;
        if ex_style & WS_EX_LAYERED_ != 0 {
            let mut alpha = 0u8;
            let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
            if GetLayeredWindowAttributes(h, None, Some(&mut alpha), Some(&mut flags)).is_ok()
                && (flags.0 & LWA_ALPHA.0) != 0
                && alpha == 0
            {
                return None;
            }
        }
        let mut rc = RECT::default();
        if DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as _,
            size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(h, &mut rc);
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut u32 as _, size_of::<u32>() as u32);
        let mut buf = [0u16; 64];
        let n = GetClassNameW(h, &mut buf);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        Some(WindowSnapshot {
            rect: Rect { left: rc.left, top: rc.top, right: rc.right, bottom: rc.bottom },
            visible,
            minimized: IsIconic(h).as_bool(),
            cloaked: cloaked != 0,
            ex_style,
            class: String::from_utf16_lossy(&buf[..n.max(0) as usize]),
            ours: pid == std::process::id(),
        })
    }
}

/// Snapshots every top-level window above the desktop icon host, topmost first.
pub fn snapshot_windows() -> Vec<WindowSnapshot> {
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let out = unsafe { &mut *(lp.0 as *mut Vec<WindowSnapshot>) };
        if let Some(snap) = snapshot_window(h) {
            // Stop at the desktop icon host (Progman/WorkerW owning SHELLDLL_DefView):
            // during Win+D (Show Desktop), Explorer raises it above all other windows,
            // so nothing below it in Z-order can cover the wallpaper.
            if matches!(snap.class.as_str(), "Progman" | "WorkerW")
                && unsafe { FindWindowExW(Some(h), None, w!("SHELLDLL_DefView"), None) }.is_ok()
            {
                return BOOL(0);
            }
            out.push(snap);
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
        if state != QUNS_PRESENTATION_MODE {
            let fg_snap = snapshot_window(fg)?;
            let rc = mi.monitorInfo.rcMonitor;
            let monitor_bounds = Rect { left: rc.left, top: rc.top, right: rc.right, bottom: rc.bottom };
            if !is_fullscreen_candidate(&fg_snap, monitor_bounds) {
                return None;
            }
        }
        let end = mi.szDevice.iter().position(|&c| c == 0).unwrap_or(mi.szDevice.len());
        Some(String::from_utf16_lossy(&mi.szDevice[..end]))
    }
}

thread_local! {
    static NOTIFY: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static LOCATION_HOOK: Cell<HWINEVENTHOOK> = const { Cell::new(HWINEVENTHOOK(std::ptr::null_mut())) };
    static HIDE_HOOKS: Cell<Vec<HWINEVENTHOOK>> = const { Cell::new(Vec::new()) };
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

/// Set while some monitor is paused because a window covers it.
static WATCH_HIDES: AtomicBool = AtomicBool::new(false);

/// Called by the app (UI thread) after each check. While a window covers a monitor,
/// hides and closes are hooked too, so a covering window that disappears without a
/// focus change still resumes playback. Otherwise those hooks are off: they would
/// wake us for every menu and tooltip.
pub fn set_covered(any: bool) {
    WATCH_HIDES.store(any, Ordering::Relaxed);
    HIDE_HOOKS.with(|cell| {
        let mut hooks = cell.take();
        if any && hooks.is_empty() {
            let flags = WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS;
            for e in [EVENT_OBJECT_HIDE, EVENT_OBJECT_DESTROY] {
                let h = unsafe { SetWinEventHook(e, e, None, Some(on_event), 0, 0, flags) };
                if !h.is_invalid() {
                    hooks.push(h);
                }
            }
        } else if !any {
            for h in hooks.drain(..) {
                unsafe {
                    let _ = UnhookWinEvent(h);
                }
            }
        }
        cell.set(hooks);
    });
}

/// Does this event call for a re-check? `itself` = the event is about a top-level
/// window, not a caret, menu item or child control. Hides and closes happen all the
/// time (menus, tooltips), so they count only while a covering window pauses us.
pub fn event_needs_check(event: u32, itself: bool, watching_hides: bool) -> bool {
    match event {
        EVENT_SYSTEM_FOREGROUND | EVENT_SYSTEM_MINIMIZESTART | EVENT_SYSTEM_MINIMIZEEND => true,
        EVENT_OBJECT_LOCATIONCHANGE | EVENT_OBJECT_CLOAKED | EVENT_OBJECT_UNCLOAKED => itself,
        EVENT_OBJECT_HIDE | EVENT_OBJECT_DESTROY => itself && watching_hides,
        _ => false,
    }
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, hwnd: HWND, id_object: i32, id_child: i32, _: u32, _: u32) {
    if event == EVENT_SYSTEM_FOREGROUND {
        rehook_location(hwnd);
    }
    // A window that is already gone can't be asked whether it was top-level; count it.
    let top_level = !hwnd.is_invalid() && unsafe { !IsWindow(Some(hwnd)).as_bool() || GetAncestor(hwnd, GA_ROOT) == hwnd };
    let itself = id_object == OBJID_WINDOW.0 && id_child == CHILDID_SELF as i32 && top_level;
    if event_needs_check(event, itself, WATCH_HIDES.load(Ordering::Relaxed)) {
        post_check();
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
                // Rare: a window moving to another virtual desktop, or a UWP app suspending.
                SetWinEventHook(EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED, None, Some(on_event), 0, 0, flags),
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
        set_covered(false);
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
    fn which_window_events_trigger_a_check() {
        let me = |event, itself, watching| event_needs_check(event, itself, watching);
        assert!(me(EVENT_SYSTEM_FOREGROUND, true, false));
        assert!(me(EVENT_SYSTEM_MINIMIZESTART, true, false));
        assert!(me(EVENT_OBJECT_LOCATIONCHANGE, true, false));
        assert!(!me(EVENT_OBJECT_LOCATIONCHANGE, false, true), "caret or child moves");
        // A covering window moved to another virtual desktop or suspended.
        assert!(me(EVENT_OBJECT_CLOAKED, true, false));
        assert!(me(EVENT_OBJECT_UNCLOAKED, true, false));
        // A covering window hidden or closed without a focus change: only matters while paused.
        assert!(me(EVENT_OBJECT_HIDE, true, true));
        assert!(me(EVENT_OBJECT_DESTROY, true, true));
        assert!(!me(EVENT_OBJECT_HIDE, true, false), "menus and tooltips hide all the time");
        assert!(!me(EVENT_OBJECT_DESTROY, false, true));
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

    #[test]
    fn auto_hide_taskbar_two_px_gap_still_covers_but_ten_px_does_not() {
        let mon = vec![("m1".into(), r(0, 0, 2560, 1440))];
        // 2 px gap along bottom (auto-hide taskbar) still counts as covered.
        assert!(covered_monitors(&[win(r(0, 0, 2560, 1438))], &mon).contains("m1"));
        // 2 px gap along right edge still counts as covered.
        assert!(covered_monitors(&[win(r(0, 0, 2558, 1440))], &mon).contains("m1"));
        // 2 px gap on all edges still counts as covered.
        assert!(covered_monitors(&[win(r(2, 2, 2558, 1438))], &mon).contains("m1"));
        // 3 px gap is beyond tolerance.
        assert!(covered_monitors(&[win(r(0, 0, 2560, 1437))], &mon).is_empty());
        // 10 px gap does not count as covered.
        assert!(covered_monitors(&[win(r(0, 0, 2560, 1430))], &mon).is_empty());
    }

    #[test]
    fn fullscreen_candidate_rejects_desktop_shell_overlays_ours_and_small_windows() {
        let bounds = r(0, 0, 2560, 1440);

        for shell_class in ["Progman", "WorkerW", "Shell_TrayWnd", "Shell_SecondaryTrayWnd"] {
            let mut w = win(bounds);
            w.class = shell_class.into();
            assert!(!is_fullscreen_candidate(&w, bounds), "{shell_class} must not trigger fullscreen pause");
        }

        let mut nvidia_overlay = win(bounds);
        nvidia_overlay.class = "CEF-OSC-WIDGET".into();
        nvidia_overlay.ex_style = WS_EX_NOACTIVATE_ | WS_EX_TOOLWINDOW_;
        assert!(!is_fullscreen_candidate(&nvidia_overlay, bounds), "overlay must not trigger fullscreen pause");

        let mut ours = win(bounds);
        ours.ours = true;
        assert!(!is_fullscreen_candidate(&ours, bounds), "Livepaper window must not trigger fullscreen pause");

        let small = win(r(100, 100, 1380, 820));
        assert!(!is_fullscreen_candidate(&small, bounds), "small window must not trigger fullscreen pause");

        let empty = win(r(0, 0, 0, 0));
        assert!(!is_fullscreen_candidate(&empty, bounds), "zero-size window must not trigger fullscreen pause");
    }

    #[test]
    fn fullscreen_candidate_accepts_real_fullscreen_within_tolerance() {
        let bounds = r(0, 0, 2560, 1440);
        // Exact exclusive/borderless fullscreen match.
        assert!(is_fullscreen_candidate(&win(bounds), bounds));
        // Within 2 px tolerance on all edges.
        assert!(is_fullscreen_candidate(&win(r(2, 2, 2558, 1438)), bounds));
        // 3 px short is not fullscreen.
        assert!(!is_fullscreen_candidate(&win(r(0, 0, 2560, 1437)), bounds));
    }
}
