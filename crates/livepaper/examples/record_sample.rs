//! Plays a video on the primary monitor behind the desktop icons and records
//! telemetry for a while, without the tray app. Useful for trying the analyzer.
//!
//! `cargo run -p livepaper --release --example record_sample -- <video> [seconds] [out-dir]`
//!
//! With `make-clip` as the video it first writes a 10 s 1080p30 H.264 test clip
//! (moving detailed pattern at 8 Mbps, a hard cut every 3 s).

use livepaper::platform::windows::playback::{self, Assignment, PlaybackCmd, SendHwnd, StatsTable};
use livepaper::platform::windows::telemetry::Recorder;
use livepaper::platform::windows::{desktop, monitors};
use livepaper_core::config::FitMode;
use livepaper_core::telemetry::RecordMode;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)? };
    let mut args = std::env::args().skip(1);
    let video = args.next().ok_or("usage: record_sample <video|make-clip> [seconds] [out-dir]")?;
    let secs: u64 = args.next().and_then(|s| s.parse().ok()).unwrap_or(60);
    let out = args.next().map(PathBuf::from).unwrap_or_else(livepaper_core::paths::telemetry_dir);
    let _mf = livepaper_core::media::MfRuntime::start()?;
    let video = if video == "make-clip" {
        std::fs::create_dir_all(&out)?;
        let p = out.join("test-clip-1080p30.mp4");
        make_clip(&p)?;
        p
    } else {
        PathBuf::from(video)
    };

    let ms = monitors::enumerate()?;
    let primary = ms.iter().find(|m| m.primary).ok_or("no primary monitor")?.clone();
    let host = desktop::attach()?;
    let hwnd = desktop::create_monitor_window(&host, primary.rect)?;
    let stats = StatsTable::default();
    let handle = playback::spawn(primary.adapter, stats.clone(), Box::new(|_| {}));
    handle.send(PlaybackCmd::Assign(vec![Assignment { monitor_id: primary.id.clone(), hwnd: SendHwnd(hwnd), size: primary.size(), file: video.clone(), fit: FitMode::Fill }]));
    let rec = Recorder::start(RecordMode::All, &[primary], stats, &out)?;
    println!("Recording {} for {secs} s…", video.display());
    let end = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < end {
        unsafe {
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&m);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let path = rec.stop();
    handle.quit_and_join(Duration::from_secs(2));
    desktop::destroy_monitor_window(hwnd);
    desktop::repaint_wallpaper();
    println!("Saved {}", path.display());
    Ok(())
}

/// 10 s of 1920×1080 at 30 fps: a scrolling, detailed pattern that inverts every 3 s.
fn make_clip(path: &std::path::Path) -> windows::core::Result<()> {
    let (w, h) = (1920u32, 1080u32);
    let mut wr = livepaper_core::media::Mp4Writer::create(path, w, h, 8_000_000)?;
    let mut buf = vec![0u8; (w * h * 4) as usize];
    for i in 0..300u32 {
        let invert = (i / 90) % 2 == 1;
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                let (r, g, b) = (((x + i * 8) & 255) as u8, ((y + i * 4) & 255) as u8, (((x ^ y) + i * 2) & 255) as u8);
                let px = if invert { [255 - b, 255 - g, 255 - r, 255] } else { [b, g, r, 255] };
                buf[o..o + 4].copy_from_slice(&px);
            }
        }
        wr.write_frame(&buf, w * 4, i as i64 * 1_000_000 / 30, 33_333)?;
    }
    wr.finish()
}