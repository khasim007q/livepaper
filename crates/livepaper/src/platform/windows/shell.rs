//! Small shell integrations: autostart, Start menu shortcut, opening folders.

use std::path::{Path, PathBuf};
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
use windows::Win32::UI::Shell::{IShellLinkW, ShellExecuteW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, Interface, w};

const RUN_KEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

fn exe() -> PathBuf {
    std::env::current_exe().unwrap_or_default()
}

fn autostart_command(exe_path: &Path) -> String {
    format!("\"{}\" --background", exe_path.display())
}

/// Adds or removes `HKCU\...\Run\Livepaper`.
pub fn set_autostart(on: bool) -> windows::core::Result<()> {
    unsafe {
        if on {
            let value: Vec<u16> = autostart_command(&exe()).encode_utf16().chain([0]).collect();
            RegSetKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Livepaper"), REG_SZ.0, Some(value.as_ptr() as _), (value.len() * 2) as u32).ok()
        } else {
            let r = RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, w!("Livepaper"));
            if r == ERROR_FILE_NOT_FOUND { Ok(()) } else { r.ok() }
        }
    }
}

pub fn start_menu_shortcut_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(PathBuf::from(appdata).join("Microsoft\\Windows\\Start Menu\\Programs\\Livepaper.lnk"))
}

/// Creates (or refreshes) the Start menu shortcut so Livepaper can be found and relaunched.
/// COM must be initialised on the calling thread.
pub fn ensure_start_menu_shortcut() -> windows::core::Result<()> {
    let Some(path) = start_menu_shortcut_path() else { return Ok(()) };
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(exe().as_os_str()))?;
        link.SetDescription(w!("Live video wallpaper"))?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(path.as_os_str()), true)
    }
}

pub fn open_folder(path: &Path) {
    let _ = std::fs::create_dir_all(path);
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(path.as_os_str()), None, None, SW_SHOWNORMAL);
    }
}

/// Opens Explorer on the file's folder with the file selected.
pub fn show_in_folder(file: &Path) {
    let args = HSTRING::from(format!("/select,\"{}\"", file.display()));
    unsafe {
        ShellExecuteW(None, w!("open"), w!("explorer.exe"), &args, None, SW_SHOWNORMAL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_command_launches_in_background() {
        let cmd = autostart_command(Path::new(r"C:\Users\alice\AppData\Local\Programs\Livepaper\livepaper.exe"));
        assert_eq!(cmd, "\"C:\\Users\\alice\\AppData\\Local\\Programs\\Livepaper\\livepaper.exe\" --background");
    }
}
