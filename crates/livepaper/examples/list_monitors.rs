//! Prints the active monitors as Livepaper sees them (the `id` is what
//! `config.toml` uses).
//!
//! `cargo run -p livepaper --example list_monitors`

use livepaper::platform::windows::monitors;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};

fn main() -> windows::core::Result<()> {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    for m in monitors::enumerate()? {
        println!(
            "Monitor {}{}: {}x{} @ {} Hz on {}\n  id = {}",
            m.number,
            if m.primary { " (primary)" } else { "" },
            m.size().0,
            m.size().1,
            m.refresh_hz,
            m.adapter_name,
            m.id
        );
    }
    Ok(())
}
