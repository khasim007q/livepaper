pub mod decoder;
pub mod desktop;
pub mod events;
pub mod gif;
pub mod gpu;
pub mod history_window;
pub mod monitors;
pub mod playback;
pub mod presenter;
pub mod preview;
pub mod shell;
pub mod telemetry;
pub mod tray;
pub mod updater;
pub mod visibility;

/// True if `LIVEPAPER_FORCE` asks for this fallback (`software`, `warp` or `shader`),
/// so fallback paths can be verified on any machine.
pub fn forced(kind: &str) -> bool {
    std::env::var("LIVEPAPER_FORCE").is_ok_and(|v| v.split(',').any(|k| k.trim().eq_ignore_ascii_case(kind)))
}