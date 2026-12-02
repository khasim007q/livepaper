//! Prints which windows Livepaper thinks cover each monitor (why it's paused).
//!
//! `cargo run -p livepaper --example visibility_probe`

use livepaper::platform::windows::{monitors, visibility};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

fn main() -> windows::core::Result<()> {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    let ms = monitors::enumerate()?;
    let snaps = visibility::snapshot_windows();
    for m in &ms {
        let covering: Vec<&str> = snaps
            .iter()
            .filter(|w| visibility::is_covering_candidate(w) && w.rect.contains_rect(&m.work))
            .map(|w| { println!("  {} {:?} ex_style={:#x} cloaked={}", w.class, w.rect, w.ex_style, w.cloaked); w.class.as_str() })
            .collect();
        println!("Monitor {} work {:?}: {}", m.number, m.work, if covering.is_empty() { "visible".to_string() } else { format!("covered by {covering:?}") });
    }
    println!("fullscreen app on: {:?}", visibility::fullscreen_app_monitor());
    Ok(())
}
