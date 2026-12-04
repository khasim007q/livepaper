//! Shared, platform-neutral logic for Livepaper.
pub mod config;
pub mod paths;
pub mod frame_clock;
pub mod geometry;
pub mod history;
pub mod icon;
pub mod telemetry;
#[cfg(windows)]
pub mod media;
