//! The app's hidden window: receives tray callbacks, shell broadcasts and
//! messages posted from worker threads.
//!
//! It is a hidden *top-level* window rather than a message-only window, because
//! message-only windows don't receive broadcasts such as `TaskbarCreated` and
//! `WM_DISPLAYCHANGE`.

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{HPOWERNOTIFY, RegisterPowerSettingNotification, UnregisterPowerSettingNotification};
use windows::Win32::System::RemoteDesktop::{NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification};
pub use windows::Win32::System::SystemServices::{GUID_CONSOLE_DISPLAY_STATE, GUID_POWER_SAVING_STATUS};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{GUID, PCWSTR, w};

pub const HIDDEN_CLASS: PCWSTR = w!("Livepaper.Hidden");

/// Tray icon callback.
pub const WM_TRAY: u32 = WM_APP + 1;
/// Show the tray menu at the cursor (sent by a second launch).
pub const WM_SHOW_MENU: u32 = WM_APP + 2;
/// A playback thread queued an event.
pub const WM_PLAYBACK: u32 = WM_APP + 3;
/// A GIF conversion finished.
pub const WM_GIF_DONE: u32 = WM_APP + 4;
/// A visibility-relevant window event happened (coalesced).
pub const WM_VISIBILITY: u32 = WM_APP + 5;
/// One of our monitor windows was destroyed by someone else (Explorer rebuilt its desktop).
pub const WM_DESKTOP_LOST: u32 = WM_APP + 6;
/// A preview for the Previous wallpapers window finished.
pub const WM_PREVIEW_DONE: u32 = WM_APP + 7;
/// Open and focus the main Livepaper window (sent by a second launch).
pub const WM_SHOW_WINDOW: u32 = WM_APP + 8;
/// A background auto-update event arrived.
pub const WM_UPDATE_EVENT: u32 = WM_APP + 9;
/// Monitors changed and the debounce delay passed (timer id).
pub const TIMER_TOPOLOGY: usize = 1;
/// Everything has been paused for a while: give memory back (timer id).
pub const TIMER_TRIM: usize = 2;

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

/// Battery/energy saver (Windows 11). Not in the SDK metadata the `windows` crate uses.
pub const GUID_ENERGY_SAVER_STATUS: GUID = GUID::from_u128(0x550e8400_e29b_41d4_a716_446655440000);

/// OS state changes that pause playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OsEvent {
    Locked(bool),
    ConsoleDisconnected(bool),
    DisplayOff(bool),
    EnergySaver(bool),
    PowerSaving(bool),
    Suspended(bool),
}

/// `WM_WTSSESSION_CHANGE` wParam → lock or console-disconnect state.
/// Kept separate so reconnecting to the console while still locked doesn't clear the lock state.
pub fn parse_session_change(wparam: usize) -> Option<OsEvent> {
    match wparam as u32 {
        WTS_SESSION_LOCK => Some(OsEvent::Locked(true)),
        WTS_SESSION_UNLOCK => Some(OsEvent::Locked(false)),
        WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => Some(OsEvent::ConsoleDisconnected(true)),
        WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => Some(OsEvent::ConsoleDisconnected(false)),
        _ => None,
    }
}

/// `WM_POWERBROADCAST` wParam (other than `PBT_POWERSETTINGCHANGE`).
pub fn parse_power_broadcast(wparam: u32) -> Option<OsEvent> {
    match wparam {
        PBT_APMSUSPEND => Some(OsEvent::Suspended(true)),
        PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND => Some(OsEvent::Suspended(false)),
        _ => None,
    }
}

/// The bytes of a `POWERBROADCAST_SETTING` (GUID, length, data).
pub fn parse_power_setting(bytes: &[u8]) -> Option<OsEvent> {
    if bytes.len() < 24 {
        return None;
    }
    let guid = GUID::from_values(
        u32::from_le_bytes(bytes[0..4].try_into().ok()?),
        u16::from_le_bytes(bytes[4..6].try_into().ok()?),
        u16::from_le_bytes(bytes[6..8].try_into().ok()?),
        bytes[8..16].try_into().ok()?,
    );
    let len = u32::from_le_bytes(bytes[16..20].try_into().ok()?) as usize;
    if len < 4 || bytes.len() < 20 + 4 {
        return None;
    }
    let value = u32::from_le_bytes(bytes[20..24].try_into().ok()?);
    match guid {
        // 0 = off, 1 = on, 2 = dimmed (still visible).
        GUID_CONSOLE_DISPLAY_STATE => Some(OsEvent::DisplayOff(value == 0)),
        GUID_ENERGY_SAVER_STATUS => Some(OsEvent::EnergySaver(value != 0)),
        GUID_POWER_SAVING_STATUS => Some(OsEvent::PowerSaving(value != 0)),
        _ => None,
    }
}

/// Reads the `POWERBROADCAST_SETTING` that `lParam` points to.
///
/// # Safety
/// `lparam` must come from a `WM_POWERBROADCAST` / `PBT_POWERSETTINGCHANGE` message.
pub unsafe fn power_setting_from_lparam(lparam: isize) -> Option<OsEvent> {
    if lparam == 0 {
        return None;
    }
    let p = lparam as *const u8;
    let len = unsafe { std::ptr::read_unaligned(p.add(16) as *const u32) } as usize;
    let bytes = unsafe { std::slice::from_raw_parts(p, 20 + len.min(64)) };
    parse_power_setting(bytes)
}

/// Session (lock / user switch) and power notifications for the hidden window.
/// Each registration sends the current state right away.
pub struct OsNotifications {
    hwnd: HWND,
    power: Vec<HPOWERNOTIFY>,
    session: bool,
}

const POWER_SETTING_GUIDS: [GUID; 3] = [
    GUID_CONSOLE_DISPLAY_STATE,
    GUID_ENERGY_SAVER_STATUS,
    GUID_POWER_SAVING_STATUS,
];

impl OsNotifications {
    pub fn register(hwnd: HWND) -> OsNotifications {
        let session = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) }.is_ok();
        let recipient = HANDLE(hwnd.0);
        let power = POWER_SETTING_GUIDS
            .iter()
            .filter_map(|g| unsafe { RegisterPowerSettingNotification(recipient, g, DEVICE_NOTIFY_WINDOW_HANDLE) }.ok())
            .collect();
        OsNotifications { hwnd, power, session }
    }
}

impl Drop for OsNotifications {
    fn drop(&mut self) {
        unsafe {
            for h in self.power.drain(..) {
                let _ = UnregisterPowerSettingNotification(h);
            }
            if self.session {
                let _ = WTSUnRegisterSessionNotification(self.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(guid: GUID, value: u32) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&guid.data1.to_le_bytes());
        b.extend_from_slice(&guid.data2.to_le_bytes());
        b.extend_from_slice(&guid.data3.to_le_bytes());
        b.extend_from_slice(&guid.data4);
        b.extend_from_slice(&4u32.to_le_bytes());
        b.extend_from_slice(&value.to_le_bytes());
        b
    }

    #[test]
    fn session_events() {
        assert_eq!(parse_session_change(7), Some(OsEvent::Locked(true)));
        assert_eq!(parse_session_change(8), Some(OsEvent::Locked(false)));
        assert_eq!(parse_session_change(2), Some(OsEvent::ConsoleDisconnected(true)), "console disconnect (user switch)");
        assert_eq!(parse_session_change(1), Some(OsEvent::ConsoleDisconnected(false)));
        assert_eq!(parse_session_change(5), None);
    }

    #[test]
    fn power_settings() {
        let off = setting(GUID_CONSOLE_DISPLAY_STATE, 0);
        assert_eq!(parse_power_setting(&off), Some(OsEvent::DisplayOff(true)));
        assert_eq!(parse_power_setting(&setting(GUID_CONSOLE_DISPLAY_STATE, 1)), Some(OsEvent::DisplayOff(false)));
        assert_eq!(parse_power_setting(&setting(GUID_CONSOLE_DISPLAY_STATE, 2)), Some(OsEvent::DisplayOff(false)), "dimmed is still visible");
        assert_eq!(parse_power_setting(&setting(GUID_ENERGY_SAVER_STATUS, 1)), Some(OsEvent::EnergySaver(true)));
        assert_eq!(parse_power_setting(&setting(GUID_ENERGY_SAVER_STATUS, 0)), Some(OsEvent::EnergySaver(false)));
        assert_eq!(parse_power_setting(&setting(GUID_POWER_SAVING_STATUS, 1)), Some(OsEvent::PowerSaving(true)));
        assert_eq!(parse_power_setting(&setting(GUID_POWER_SAVING_STATUS, 0)), Some(OsEvent::PowerSaving(false)));
        assert_ne!(
            parse_power_setting(&setting(GUID_ENERGY_SAVER_STATUS, 1)),
            parse_power_setting(&setting(GUID_POWER_SAVING_STATUS, 1))
        );
        assert_eq!(parse_power_setting(&setting(GUID::from_u128(1), 1)), None);
        assert_eq!(parse_power_setting(&off[..10]), None, "truncated");
    }

    #[test]
    fn suspend_resume() {
        assert_eq!(parse_power_broadcast(PBT_APMSUSPEND), Some(OsEvent::Suspended(true)));
        assert_eq!(parse_power_broadcast(PBT_APMRESUMEAUTOMATIC), Some(OsEvent::Suspended(false)));
        assert_eq!(parse_power_broadcast(10), None);
    }

    #[test]
    fn registers_both_battery_saver_guids_and_unique_app_messages() {
        assert!(POWER_SETTING_GUIDS.contains(&GUID_CONSOLE_DISPLAY_STATE));
        assert!(POWER_SETTING_GUIDS.contains(&GUID_ENERGY_SAVER_STATUS));
        assert!(POWER_SETTING_GUIDS.contains(&GUID_POWER_SAVING_STATUS));

        let msgs = [
            WM_TRAY,
            WM_SHOW_MENU,
            WM_PLAYBACK,
            WM_GIF_DONE,
            WM_VISIBILITY,
            WM_DESKTOP_LOST,
            WM_PREVIEW_DONE,
            WM_SHOW_WINDOW,
            WM_UPDATE_EVENT,
        ];
        let unique: std::collections::HashSet<u32> = msgs.into_iter().collect();
        assert_eq!(unique.len(), msgs.len());
    }

    #[test]
    fn remote_session_connect_and_disconnect() {
        assert_eq!(parse_session_change(WTS_REMOTE_DISCONNECT as usize), Some(OsEvent::ConsoleDisconnected(true)));
        assert_eq!(parse_session_change(WTS_REMOTE_CONNECT as usize), Some(OsEvent::ConsoleDisconnected(false)));
    }

    #[test]
    fn resume_suspend_clears_suspended() {
        assert_eq!(parse_power_broadcast(PBT_APMRESUMESUSPEND), Some(OsEvent::Suspended(false)));
    }
}