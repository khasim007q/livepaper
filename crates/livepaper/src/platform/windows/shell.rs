//! Small shell integrations: autostart, Start menu shortcut, opening folders.

use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{E_FAIL, ERROR_FILE_NOT_FOUND};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegDeleteKeyValueW, RegSetKeyValueW};
use windows::Win32::UI::Shell::{IShellItem, IShellLinkW, SHCreateItemFromIDList, SIGDN_FILESYSPATH, ShellExecuteW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, Interface, w};

const RUN_KEY: windows::core::PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");

fn exe() -> windows::core::Result<PathBuf> {
    let path = std::env::current_exe().map_err(windows::core::Error::from)?;
    if path.as_os_str().is_empty() {
        return Err(windows::core::Error::from_hresult(E_FAIL));
    }
    Ok(path)
}

fn autostart_command(exe_path: &Path) -> String {
    format!("\"{}\" --background", exe_path.display())
}

/// Adds or removes `HKCU\...\Run\Livepaper`.
pub fn set_autostart(on: bool) -> windows::core::Result<()> {
    unsafe {
        if on {
            let exe_path = exe()?;
            let value: Vec<u16> = autostart_command(&exe_path).encode_utf16().chain([0]).collect();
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

/// True when `link_path` already exists and resolves to an existing `.exe` file.
unsafe fn shortcut_target_exists(link_path: &Path) -> bool {
    if !link_path.is_file() {
        return false;
    }
    let Ok(link): windows::core::Result<IShellLinkW> = (unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) }) else {
        return false;
    };
    let Ok(persist) = link.cast::<IPersistFile>() else {
        return false;
    };
    if unsafe { persist.Load(&HSTRING::from(link_path.as_os_str()), STGM_READ) }.is_err() {
        return false;
    }
    let Ok(pidl) = (unsafe { link.GetIDList() }) else {
        return false;
    };
    if pidl.is_null() {
        return false;
    }
    let item: windows::core::Result<IShellItem> = unsafe { SHCreateItemFromIDList(pidl) };
    unsafe { CoTaskMemFree(Some(pidl as _)) };
    let Ok(item) = item else {
        return false;
    };
    let Ok(p) = (unsafe { item.GetDisplayName(SIGDN_FILESYSPATH) }) else {
        return false;
    };
    let target = unsafe { p.to_string() }.ok().map(PathBuf::from);
    unsafe { CoTaskMemFree(Some(p.0 as _)) };
    target.is_some_and(|t| t.is_file() && t.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")))
}

fn write_shortcut(link_path: &Path, exe_path: &Path) -> windows::core::Result<()> {
    let exe_h = HSTRING::from(exe_path.as_os_str());
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&exe_h)?;
        if let Some(dir) = exe_path.parent() {
            link.SetWorkingDirectory(&HSTRING::from(dir.as_os_str()))?;
        }
        link.SetDescription(w!("Live video wallpaper"))?;
        link.SetIconLocation(&exe_h, 0)?;
        link.cast::<IPersistFile>()?.Save(&HSTRING::from(link_path.as_os_str()), true)
    }
}

/// Creates (or repairs if broken) the Start menu shortcut so Livepaper can be found and relaunched.
/// COM must be initialised on the calling thread.
pub fn ensure_start_menu_shortcut() -> windows::core::Result<()> {
    let Some(path) = start_menu_shortcut_path() else { return Ok(()) };
    if unsafe { shortcut_target_exists(&path) } {
        return Ok(());
    }
    let exe_path = exe()?;
    write_shortcut(&path, &exe_path)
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

    #[test]
    fn exe_returns_non_empty_existing_path() {
        let path = exe().expect("current_exe should succeed");
        assert!(!path.as_os_str().is_empty());
        assert!(path.is_file());
    }

    #[test]
    fn shortcut_target_exists_distinguishes_valid_and_broken_links() {
        use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

        let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
        let dir = std::env::temp_dir().join(format!("livepaper-shell-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let lnk = dir.join("test.lnk");

        // Non-existent shortcut returns false.
        assert!(!unsafe { shortcut_target_exists(&lnk) });

        // Shortcut pointing to an existing .exe returns true.
        let current = exe().expect("current_exe");
        write_shortcut(&lnk, &current).expect("write_shortcut");
        assert!(unsafe { shortcut_target_exists(&lnk) });

        // Shortcut pointing to a deleted .exe returns false.
        let dummy_exe = dir.join("removed.exe");
        std::fs::write(&dummy_exe, b"stub").expect("write dummy exe");
        write_shortcut(&lnk, &dummy_exe).expect("write_shortcut dummy");
        assert!(unsafe { shortcut_target_exists(&lnk) });
        std::fs::remove_file(&dummy_exe).expect("remove dummy exe");
        assert!(!unsafe { shortcut_target_exists(&lnk) });

        let _ = std::fs::remove_dir_all(&dir);
        if com_ok {
            unsafe { CoUninitialize() };
        }
    }
}
