//! The app's hidden window: receives tray callbacks, shell broadcasts and
//! messages posted from worker threads.
//!
//! It is a hidden *top-level* window rather than a message-only window, because
//! message-only windows don't receive broadcasts such as `TaskbarCreated` and
//! `WM_DISPLAYCHANGE`.

use windows::Win32::Foundation::HWND;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, w};

pub const HIDDEN_CLASS: PCWSTR = w!("Livepaper.Hidden");

/// Tray icon callback.
pub const WM_TRAY: u32 = WM_APP + 1;
/// Show the tray menu at the cursor (sent by a second launch).
pub const WM_SHOW_MENU: u32 = WM_APP + 2;
/// A playback thread queued an event.
pub const WM_PLAYBACK: u32 = WM_APP + 3;
/// A GIF conversion finished.
pub const WM_GIF_DONE: u32 = WM_APP + 4;
/// Monitors changed and the debounce delay passed (timer id).
pub const TIMER_TOPOLOGY: usize = 1;

pub fn create_hidden_window(wndproc: WNDPROC) -> windows::core::Result<HWND> {
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: wndproc,
            hInstance: instance,
            lpszClassName: HIDDEN_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        CreateWindowExW(WS_EX_TOOLWINDOW, HIDDEN_CLASS, w!("Livepaper"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None)
    }
}

/// The message Explorer broadcasts when the taskbar is (re)created.
pub fn taskbar_created_msg() -> u32 {
    unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) }
}
