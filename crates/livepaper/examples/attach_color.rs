//! Manual check: fills each monitor with a solid colour behind the desktop icons
//! for a few seconds, then restores the normal wallpaper.
//!
//! `cargo run -p livepaper --example attach_color [seconds]`

use livepaper::platform::windows::{desktop, gpu, monitors, presenter::Presenter};
use std::time::{Duration, Instant};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW, TranslateMessage};

/// Prints Progman's child windows top-to-bottom, and their children, so the
/// z-order (icons above us, us above the wallpaper) can be checked.
fn print_desktop_tree() {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::*;
    fn class(h: HWND) -> String {
        let mut b = [0u16; 128];
        let n = unsafe { GetClassNameW(h, &mut b) };
        String::from_utf16_lossy(&b[..n as usize])
    }
    fn walk(parent: HWND, depth: usize) {
        let mut c = unsafe { GetWindow(parent, GW_CHILD) }.ok();
        while let Some(h) = c {
            let vis = unsafe { IsWindowVisible(h) }.as_bool();
            println!("{}{} visible={vis}", "  ".repeat(depth), class(h));
            if depth < 2 {
                walk(h, depth + 1);
            }
            c = unsafe { GetWindow(h, GW_HWNDNEXT) }.ok();
        }
    }
    if let Ok(p) = unsafe { FindWindowW(windows::core::w!("Progman"), None) } {
        println!("Progman children (top of z-order first):");
        walk(p, 1);
    }
}

fn main() -> windows::core::Result<()> {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(5);
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    desktop::repaint_wallpaper();
    let ms = monitors::enumerate()?;
    let host = desktop::attach()?;
    println!("layout {:?}, origin {:?}", host.layout, host.origin);
    let colors = [[0.0, 0.5, 0.5, 1.0], [1.0, 0.5, 0.0, 1.0], [0.5, 0.0, 0.5, 1.0]];
    let mut shown = Vec::new();
    for (i, m) in ms.iter().enumerate() {
        let g = gpu::create_gpu(m.adapter)?;
        let hwnd = desktop::create_monitor_window(&host, m.rect)?;
        let mut p = Presenter::for_hwnd(&g, hwnd, m.size(), false)?;
        p.fill(colors[i % colors.len()])?;
        println!("monitor {} {:?} on {} ({:?}): {:?}", m.number, m.rect, g.name, g.kind, p.present()?);
        shown.push((hwnd, p, g));
    }
    print_desktop_tree();
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    for (hwnd, p, g) in shown {
        drop(p);
        drop(g);
        desktop::destroy_monitor_window(hwnd);
    }
    desktop::repaint_wallpaper();
    println!("restored");
    Ok(())
}
