//! Livepaper: live video wallpaper in the tray.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(windows)]
fn find_with_retry<T>(attempts: usize, delay: std::time::Duration, mut f: impl FnMut() -> Option<T>) -> Option<T> {
    for attempt in 0..attempts {
        if let Some(found) = f() {
            return Some(found);
        }
        if attempt + 1 < attempts {
            std::thread::sleep(delay);
        }
    }
    None
}

#[cfg(windows)]
fn apply_autostart_cli(
    path: &std::path::Path,
    on: bool,
    set_autostart: impl FnOnce(bool) -> windows::core::Result<()>,
) -> bool {
    let (mut cfg, writable) = livepaper_core::config::Config::load_checked(path);
    if !writable {
        return false;
    }
    cfg.autostart = on;
    set_autostart(on).is_ok() && cfg.save(path).is_ok()
}

#[cfg(windows)]
fn main() {
    use livepaper::platform::windows::events::{HIDDEN_CLASS, WM_SHOW_WINDOW};
    use livepaper::platform::windows::{desktop, tray, updater};
    use std::io::Write;
    use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM};
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
    use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, PostMessageW};
    use windows::core::w;

    // Installer switches run without the tray and exit: 0 = done, 1 = failed, 2 = bad arguments.
    let background = match livepaper::cli::parse(&std::env::args().skip(1).collect::<Vec<_>>()) {
        Ok(livepaper::cli::Cli::Run { background }) => background,
        Ok(livepaper::cli::Cli::Autostart(on)) => {
            let path = livepaper_core::paths::config_path();
            let ok = apply_autostart_cli(&path, on, livepaper::platform::windows::shell::set_autostart);
            std::process::exit(if ok { 0 } else { 1 });
        }
        Err(_) => std::process::exit(2),
    };

    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    // One instance. A second foreground launch opens & raises the Manager window; a second
    // background launch exits quietly.
    let _single_instance_guard = unsafe { CreateMutexW(None, true, w!("Local\\Livepaper.SingleInstance")) }.ok();
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if !background
            && let Some(h) = find_with_retry(20, std::time::Duration::from_millis(50), || unsafe {
                FindWindowW(HIDDEN_CLASS, None).ok()
            })
        {
            unsafe {
                let mut pid = 0u32;
                GetWindowThreadProcessId(h, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                let _ = PostMessageW(Some(h), WM_SHOW_WINDOW, WPARAM(0), LPARAM(0));
            }
        }
        std::process::exit(0);
    }

    // Primary instance: apply any verified staged update before starting up.
    // Keep `_single_instance_guard` held so another instance cannot race in; Windows
    // closes the non-inheritable handle atomically on exit for Inno Setup's AppMutex.
    let updates_dir = livepaper_core::paths::updates_dir();
    if updater::staged_version_fast(&updates_dir).is_some() {
        match updater::launch_staged_installer(&updates_dir, background) {
            Ok(true) => std::process::exit(0),
            Ok(false) | Err(_) => updater::cleanup_obsolete(&updates_dir),
        }
    } else {
        updater::cleanup_obsolete(&updates_dir);
    }

    // On a crash: note it, remove the tray icon first, then put the normal wallpaper back.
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
        tray::remove_icon_after_crash();
        desktop::repaint_wallpaper();
        default_hook(info);
    }));

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
    }
    if let Err(e) = livepaper::app::run(background) {
        panic!("Livepaper failed to start: {e}");
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Livepaper currently supports Windows only.");
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn find_with_retry_succeeds_after_initial_misses_and_bounds_attempts() {
        let mut calls = 0usize;
        let found = find_with_retry(20, Duration::ZERO, || {
            calls += 1;
            (calls == 4).then_some(42u32)
        });
        assert_eq!(found, Some(42));
        assert_eq!(calls, 4);

        let mut misses = 0usize;
        let none: Option<u32> = find_with_retry(20, Duration::ZERO, || {
            misses += 1;
            None
        });
        assert_eq!(none, None);
        assert_eq!(misses, 20);
    }

    #[test]
    fn apply_autostart_cli_refuses_unwritable_config_without_saving() {
        // Pointing config path at an existing directory triggers an I/O read error,
        // so Config::load_checked returns writable == false.
        let dir = std::env::temp_dir().join(format!("livepaper-cli-autostart-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let mut called_shell = false;
        let ok = apply_autostart_cli(&dir, true, |_| {
            called_shell = true;
            Ok(())
        });
        assert!(!ok, "must fail when config is not writable");
        assert!(!called_shell, "must not mutate autostart when config is not writable");

        // Valid config path succeeds and persists autostart flag.
        let cfg_path = dir.join("config.toml");
        let ok = apply_autostart_cli(&cfg_path, true, |_| {
            called_shell = true;
            Ok(())
        });
        assert!(ok);
        assert!(called_shell);
        assert!(livepaper_core::config::Config::load(&cfg_path).autostart);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
