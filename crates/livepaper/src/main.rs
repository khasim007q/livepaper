//! Livepaper: live video wallpaper in the tray.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    use livepaper::platform::windows::events::{HIDDEN_CLASS, WM_SHOW_MENU};
    use livepaper::platform::windows::{desktop, tray};
    use std::io::Write;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, PostMessageW};
    use windows::core::w;

    // Installer switches run without the tray and exit: 0 = done, 1 = failed, 2 = bad arguments.
    match livepaper::cli::parse(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(livepaper::cli::Cli::Run) => {}
        Ok(livepaper::cli::Cli::Autostart(on)) => {
            let path = livepaper_core::paths::config_path();
            let mut cfg = livepaper_core::config::Config::load(&path);
            cfg.autostart = on;
            let ok = livepaper::platform::windows::shell::set_autostart(on).is_ok() && cfg.save(&path).is_ok();
            std::process::exit(if ok { 0 } else { 1 });
        }
        Err(_) => std::process::exit(2),
    }

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // One instance. A second launch asks the first to show its menu, then exits.
    let _mutex = unsafe { CreateMutexW(None, true, w!("Local\\Livepaper.SingleInstance")) };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            if let Ok(h) = FindWindowW(HIDDEN_CLASS, None) {
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                let _ = PostMessageW(Some(h), WM_SHOW_MENU, WPARAM(0), LPARAM(0));
            }
        }
        std::process::exit(0);
    }

    // On a crash: note it, put the normal wallpaper back, and remove the tray icon.
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let path = livepaper_core::paths::crash_log_path();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
            let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
            let _ = writeln!(f, "[{secs}] {info}");
        }
        desktop::repaint_wallpaper();
        tray::remove_icon_after_crash();
        default_hook(info);
    }));

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    if let Err(e) = livepaper::app::run() {
        panic!("Livepaper failed to start: {e}");
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Livepaper currently supports Windows only.");
}
