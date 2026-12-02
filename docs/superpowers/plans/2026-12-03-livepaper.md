# Livepaper Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A tray-only Windows 11 live wallpaper (`livepaper.exe`) that plays videos/GIFs behind the desktop icons at near-zero cost, plus an offline analyzer (`livepaper-analyze.exe`) that pinpoints which moments of a video drive GPU use.

**Architecture:** Cargo workspace with three crates. `livepaper-core` holds pure logic (config, frame clock, fit math, telemetry file format) and shared Media Foundation helpers (MF startup, MP4 writer). `livepaper` is the resident app: a UI thread owns the tray and all OS events, and one playback thread per GPU that drives a monitor owns that GPU's D3D11 device, decoders (hardware → software → WARP fallback) and flip-model swap chains, and presents only when a frame is due. `livepaper-analyze` reads recordings, profiles the video file, folds samples across loops, finds spikes, attributes causes and writes self-contained HTML.

**Tech Stack:** Rust stable (1.97+), `windows` crate (Win32, Media Foundation, D3D11, DXGI, WIC, PDH, Shell), `serde` + `toml` + `serde_json`. Nothing else in the resident app.

**Spec:** `docs/superpowers/specs/2026-12-01-livepaper-design.md` (read it alongside this plan; § numbers below refer to it).

## Global Constraints

- Windows 11 only for now; Windows code lives under `platform::windows` (app) or `#[cfg(windows)]` modules (core/analyzer) so a Linux backend can slot in later.
- No vendor/model/GPU-count assumptions anywhere. Every decision comes from DXGI/D3D11/MF/QueryDisplayConfig at runtime (§5.4). The RTX 5060 is only the test machine.
- Resident app dependencies: `windows`, `serde`, `toml`, `serde_json` only. No FFmpeg/mpv/WebView/.NET, no bundled DLLs. The analyzer may add crates if needed.
- Never present faster than the video's frame rate. Never poll or run timers while paused (§2 anti-goals). Telemetry off = no sampler thread, no PDH query open.
- Quit (tray, sign-out, shutdown) always leaves the normal wallpaper visible. No watchdog process (§5.3).
- Paths: config `%APPDATA%\Livepaper\config.toml`; cache `%LOCALAPPDATA%\Livepaper\cache\<sha256-hex>.mp4`; telemetry `%LOCALAPPDATA%\Livepaper\telemetry\<YYYYMMDD-HHMMSS>.lptl`; crash log `%LOCALAPPDATA%\Livepaper\crash.log`.
- Telemetry: 100 ms interval (250 ms allowed if 100 ms proves noisy; record the actual value in the header), 30-minute cap, flushed every 1 s.
- Analyzer defaults: 250 ms bins; spike = bin mean > p90 **and** ≥ 1.5× median **and** ≥ 1.0 percentage point (the floor is a planning call); single self-contained HTML, no network references.
- Release profile: `opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`. `livepaper` uses `#![windows_subsystem = "windows"]`.
- Debug/verification override: env var `LIVEPAPER_FORCE` = `software` | `warp` | `shader` forces that fallback, so fallback paths can be verified on any machine (planning call).
- Commit messages end with `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.

## Review Focus

1. **Invisible full-screen windows.** GPU overlays (e.g. the NVIDIA overlay), Parsec, screen recorders, and cloaked/suspended UWP windows are full-screen but not visibly covering anything. They must not count as "covering", or the wallpaper pauses forever. *Test: Task 13 `overlay_and_cloaked_windows_do_not_cover`.*
2. **Bursts of display changes.** Win+P switches, a monitor turning off, sleep/resume and Explorer restarts send several events at once. The result must be one debounced re-enumerate and re-attach: no stale HWNDs, no orphaned playback thread, and a returning monitor resumes its saved file. *Test: Task 12 `reconcile_*` tests plus the manual checklist in Task 18.*
3. **Bad or missing files.** Unsupported codecs, corrupt files, files deleted or moved after being saved in config, and non-ASCII paths must show a notification and leave that monitor blank, never crash. *Test: Task 7 `open_missing_and_garbage_files_fail_cleanly`; Task 11 startup check of missing files.*
4. **Odd GIFs.** Frame delays of 0 or 1 cs (treat as 100 ms, like browsers do), odd dimensions (pad to even), and single-frame GIFs (present once, then sleep). *Test: Task 6 `odd_gifs_convert`; Task 10 `single_frame_video_presents_once`.*
5. **Damaged recordings.** A recording truncated by a kill mid-write, or one whose video file has since been deleted, must still produce a report. *Test: Task 3 `truncated_tail_is_tolerated`; Task 17 `report_without_video_file`.*

---

## File Structure

```
Cargo.toml                                  workspace + release profile
crates/livepaper-core/src/
  lib.rs
  config.rs          Config, MonitorConfig, FitMode; load/save TOML (atomic)
  paths.rs           config_path(), cache_dir(), telemetry_dir(), crash_log_path()
  geometry.rs        Rect, fit_rects()
  frame_clock.rs     FrameClock, FrameDecision
  telemetry.rs       Engine, Header, FileEntry, Sample, Writer, read()
  media/mod.rs       (cfg windows) MfRuntime guard, sha256_file()
  media/mp4_writer.rs  Mp4Writer: BGRA frames → H.264 MP4 (VFR)
crates/livepaper/src/
  main.rs            entry: DPI, single instance, panic hook, run App
  app.rs             App: owns state, reacts to OS + tray + playback events
  reconcile.rs       plan_assignments() (pure)
  ui_model.rs        PauseReasons, MonitorView, build_menu(), tooltip() (pure)
  platform/mod.rs
  platform/windows/
    monitors.rs      MonitorInfo, enumerate(), group_and_number() (pure part)
    gpu.rs           Gpu, create_gpu(), create_warp()
    decoder.rs       Decoder, DecodedFrame, DecodePath
    presenter.rs     Presenter (video processor + shader fallback), convert.hlsl
    desktop.rs       DesktopHost, attach(), create_monitor_window(), to_host_coords(), repaint_wallpaper()
    playback.rs      spawn(), PlaybackHandle, PlaybackCmd, MonitorStats
    gif.rs           convert_gif() via WIC + Mp4Writer; cached
    visibility.rs    WindowSnapshot, is_covering_candidate(), covered_monitors(), hooks
    events.rs        hidden window, power/session/display/TaskbarCreated/endsession
    tray.rs          Tray (icon light/dark, menu, tooltip, notifications), file dialog
    shell.rs         autostart (Run key), Start menu shortcut, open folder
    telemetry.rs     parse_engine_instance(), aggregate(), Recorder (PDH sampler)
  examples/attach_color.rs   manual desktop-attach check
crates/livepaper-analyze/src/
  main.rs            CLI: report | compare
  fold.rs            group_samples(), dwm_baseline(), fold(), percentile()
  spikes.rs          find_spikes(), Segment
  profile.rs         profile(), scene_score(), hardware_decoders()
  causes.rs          Cause, attribute(), suggestion(), file_suggestions()
  compare.rs         summarize(), pair_monitors(), needs_normalized()
  html.rs            render_report(), render_compare(), escape()
```

---

### Task 1: Workspace, config and paths

**Files:**
- Create: `Cargo.toml`, `.gitignore` (`target/`), `crates/livepaper-core/{Cargo.toml,src/lib.rs,src/config.rs,src/paths.rs}`, stub `crates/livepaper/src/main.rs` and `crates/livepaper-analyze/src/main.rs` (empty `fn main() {}`)
- Test: `crates/livepaper-core/src/config.rs` (`#[cfg(test)] mod tests`)

**Interfaces:**
- Produces:
  - `enum FitMode { Fill, Fit }` (serde `rename_all = "lowercase"`, `Default = Fill`)
  - `struct MonitorConfig { id: String, file: Option<PathBuf>, fit: FitMode }`
  - `struct Config { paused: bool, autostart: bool, first_run_done: bool, #[serde(rename = "monitor")] monitors: Vec<MonitorConfig> }`
  - `Config::load(path: &Path) -> Config`: missing → default; unparsable → default, and the bad file is renamed to `config.toml.bad`
  - `Config::save(&self, path: &Path) -> io::Result<()>`: writes `config.toml.tmp`, then renames over the target; creates the parent dir
  - `Config::monitor(&self, id: &str) -> Option<&MonitorConfig>`
  - `Config::monitor_entry(&mut self, id: &str) -> &mut MonitorConfig`: inserts a default entry if absent
  - `paths::{config_path, cache_dir, telemetry_dir, crash_log_path}() -> PathBuf`, from env `APPDATA` / `LOCALAPPDATA` + `Livepaper`

- [ ] **Step 1:** `git init`. Create the workspace (`members = ["crates/*"]`, `resolver = "3"`) with the release profile from Global Constraints and the three crates.
- [ ] **Step 2: Write failing tests**

```rust
#[test] fn roundtrip_preserves_monitors() {
    let dir = tempdir_in_target(); let p = dir.join("config.toml");
    let mut c = Config::default();
    c.monitor_entry("\\\\?\\DISPLAY#ACR1281#x").file = Some("C:\\vids\\café.mp4".into());
    c.monitor_entry("\\\\?\\DISPLAY#ACR1281#x").fit = FitMode::Fit;
    c.save(&p).unwrap();
    let back = Config::load(&p);
    assert_eq!(back.monitors.len(), 1);
    assert_eq!(back.monitor("\\\\?\\DISPLAY#ACR1281#x").unwrap().fit, FitMode::Fit);
    assert_eq!(back.monitors[0].file.as_deref(), Some(Path::new("C:\\vids\\café.mp4")));
}
#[test] fn missing_file_gives_default() { assert_eq!(Config::load(Path::new("Z:\\nope\\config.toml")), Config::default()); }
#[test] fn corrupt_file_is_moved_aside() {
    let dir = tempdir_in_target(); let p = dir.join("config.toml");
    std::fs::write(&p, "this is = = not toml").unwrap();
    assert_eq!(Config::load(&p), Config::default());
    assert!(dir.join("config.toml.bad").exists());
}
#[test] fn absent_monitor_entry_is_kept() {
    let mut c = Config::default(); c.monitor_entry("A"); c.monitor_entry("B");
    assert_eq!(c.monitors.len(), 2); c.monitor_entry("A"); assert_eq!(c.monitors.len(), 2);
}
```
(`tempdir_in_target()` is a test helper that makes a unique dir under `target/test-tmp/`. No tempfile crate needed.)

- [ ] **Step 3:** Run `cargo test -p livepaper-core config`. Expected: FAIL (types are undefined).
- [ ] **Step 4:** Implement `config.rs` and `paths.rs`.
- [ ] **Step 5:** Run `cargo test -p livepaper-core config`. Expected: 4 passed. Then `cargo build --workspace`. Expected: success.
- [ ] **Step 6:** Commit: `feat(core): workspace, config and paths`.

---

### Task 2: Fit math and frame clock

**Files:**
- Create: `crates/livepaper-core/src/geometry.rs`, `crates/livepaper-core/src/frame_clock.rs`

**Interfaces:**
- Produces:
  - `#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)] struct Rect { left: i32, top: i32, right: i32, bottom: i32 }` with `width()`, `height()`, `contains_rect(&Rect) -> bool` (inclusive)
  - `fit_rects(src: (u32,u32), dst: (u32,u32), mode: FitMode) -> Option<(Rect /*src*/, Rect /*dst*/)>`. Returns `None` if any dimension is 0. Fractional sizes are rounded to nearest, and offsets centered with integer division.
  - `enum FrameDecision { WaitUntil(i64), Present, Drop }`
  - `FrameClock::new(now_us: i64)`, `due_us(&self, pts_us) -> i64`, `decide(&self, now_us, pts_us, next_pts_us: Option<i64>) -> FrameDecision`, `wrap(&mut self, duration_us)`, `pause(&mut self, now_us)`, `resume(&mut self, now_us)`
  - Decision rule: if `now < due(pts) - 1_000` → `WaitUntil(due(pts))`; else if `next` exists and `now >= due(next)` → `Drop`; else → `Present`.

- [ ] **Step 1: Write failing tests**

```rust
#[test] fn fill_same_aspect_is_identity() {
    let (s, d) = fit_rects((1920,1080), (2560,1440), FitMode::Fill).unwrap();
    assert_eq!(s, Rect{left:0,top:0,right:1920,bottom:1080}); assert_eq!(d, Rect{left:0,top:0,right:2560,bottom:1440});
}
#[test] fn fill_portrait_crops_height() {
    let (s, d) = fit_rects((1080,1920), (1920,1080), FitMode::Fill).unwrap();
    assert_eq!(s, Rect{left:0,top:656,right:1080,bottom:1264}); assert_eq!(d, Rect{left:0,top:0,right:1920,bottom:1080});
}
#[test] fn fill_ultrawide_crops_width() {
    let (s, _) = fit_rects((2560,1080), (1920,1080), FitMode::Fill).unwrap();
    assert_eq!(s, Rect{left:320,top:0,right:2240,bottom:1080});
}
#[test] fn fit_portrait_letterboxes() {
    let (s, d) = fit_rects((1080,1920), (1920,1080), FitMode::Fit).unwrap();
    assert_eq!(s, Rect{left:0,top:0,right:1080,bottom:1920}); assert_eq!(d, Rect{left:656,top:0,right:1264,bottom:1080});
}
#[test] fn zero_size_is_none() { assert!(fit_rects((0,1080),(1920,1080),FitMode::Fill).is_none()); }

#[test] fn clock_waits_presents_drops() {
    let c = FrameClock::new(1_000_000);
    assert_eq!(c.due_us(33_333), 1_033_333);
    assert_eq!(c.decide(995_000, 0, Some(33_333)), FrameDecision::WaitUntil(1_000_000));
    assert_eq!(c.decide(1_000_500, 0, Some(33_333)), FrameDecision::Present);
    assert_eq!(c.decide(1_040_000, 0, Some(33_333)), FrameDecision::Drop);
    assert_eq!(c.decide(1_040_000, 0, None), FrameDecision::Present);
}
#[test] fn clock_wrap_and_pause() {
    let mut c = FrameClock::new(1_000_000);
    c.wrap(2_000_000); assert_eq!(c.due_us(0), 3_000_000);
    let mut c = FrameClock::new(1_000_000);
    c.pause(1_100_000); c.resume(1_600_000); assert_eq!(c.due_us(0), 1_500_000);
}
```

- [ ] **Step 2:** Run `cargo test -p livepaper-core`. Expected: FAIL to compile.
- [ ] **Step 3:** Implement `geometry.rs` and `frame_clock.rs` (FrameClock = `base_us` + `paused_at: Option<i64>`).
- [ ] **Step 4:** Run `cargo test -p livepaper-core`. Expected: all pass.
- [ ] **Step 5:** Commit: `feat(core): fit rects and frame clock`.

---

### Task 3: Telemetry file format

**Files:**
- Create: `crates/livepaper-core/src/telemetry.rs`

**Interfaces:**
- Produces:
  - `#[repr(u8)] enum Engine { ThreeD = 0, VideoDecode = 1, VideoProcessing = 2, Copy = 3, Other = 4 }`, `const ENGINE_COUNT: usize = 5`
  - `enum RecordMode { All, Only { monitor_index: u16 } }`
  - `struct AdapterMeta { id: i64, name: String, warp: bool }`, `struct MonitorMeta { index: u16, id: String, number: u32, width: u32, height: u32, refresh_hz: u32, adapter: i64 }`
  - `struct Header { version: u16, interval_ms: u32, started_unix_ms: u64, mode: RecordMode, our_pid: u32, adapters: Vec<AdapterMeta>, monitors: Vec<MonitorMeta> }` (serde)
  - `struct FileEntry { index: u32, path: String, sha256_hex: String }` (serde)
  - `struct Sample { t_ms: u64, monitor: u16, adapter: u16, file: u32, video_pos_us: i64, loop_no: u32, presented: u16, dropped: u16, flags: u8, ours: [f32; 5], dwm: [f32; 5], system_total: f32, gpu_dedicated_mb: f32, gpu_shared_mb: f32, cpu_pct: f32, working_set_mb: f32 }`. `const SAMPLE_SIZE: usize = 93`. `const NO_FILE: u32 = u32::MAX`. Flags: `FLAG_PAUSED = 1`, `FLAG_CPU_DECODE = 2`, `FLAG_WARP = 4`.
  - Layout: `b"LPTL"`, `u16 LE` version (= 1), then chunks `[tag: u8][len: u32 LE][payload]`. Tag 1 = Header (JSON, must come first), tag 2 = FileEntry (JSON), tag 3 = Sample (93 bytes, fields in declaration order, LE).
  - `Writer<W: Write>::new(w: W, header: &Header) -> io::Result<Self>`, `add_file(&mut self, &FileEntry)`, `add_sample(&mut self, &Sample)`, `flush(&mut self)`. Wraps `BufWriter`.
  - `struct Recording { header: Header, files: Vec<FileEntry>, samples: Vec<Sample>, truncated: bool }`
  - `read(r: impl Read) -> Result<Recording, FormatError>`. A bad magic or a missing header is an error. A partial final chunk sets `truncated = true` and returns what was read.

- [ ] **Step 1: Write failing tests** `roundtrip` (header with 2 monitors + 1 file + 3 samples written to `Vec<u8>`, read back equal); `sample_is_93_bytes` (the chunk payload length written for a sample == 93); `truncated_tail_is_tolerated` (drop the last 10 bytes → `Ok`, `truncated == true`, `samples.len() == 2`); `bad_magic_errors` (`b"NOPE..."` → `Err`).
- [ ] **Step 2:** Run `cargo test -p livepaper-core telemetry`. Expected: FAIL.
- [ ] **Step 3:** Implement `telemetry.rs`.
- [ ] **Step 4:** Run `cargo test -p livepaper-core telemetry`. Expected: 4 passed.
- [ ] **Step 5:** Commit: `feat(core): telemetry recording format`.

---

### Task 4: Monitor enumeration

**Files:**
- Create: `crates/livepaper/src/platform/{mod.rs,windows/mod.rs,windows/monitors.rs}`

**Interfaces:**
- Consumes: `Rect` (Task 2)
- Produces:
  - `#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)] struct AdapterId(pub i64)`, packed as `(HighPart as i64) << 32 | LowPart as u32 as i64`
  - `struct MonitorInfo { id: String, gdi_name: String, rect: Rect, work: Rect, primary: bool, adapter: AdapterId, adapter_name: String, number: u32, refresh_hz: u32 }`
  - `struct RawPath { source_gdi: String, target_path: String, adapter: AdapterId, rect: Rect, work: Rect, primary: bool, refresh_hz: u32 }`
  - `group_and_number(paths: Vec<RawPath>) -> Vec<MonitorInfo>` (pure). Paths sharing a `source_gdi` (duplicate mode) become one monitor with `id` = the lexicographically smallest `target_path`. The primary monitor gets `number` 1; the rest are numbered by `(rect.left, rect.top)`. The output is sorted by `number`.
  - `enumerate() -> windows::core::Result<Vec<MonitorInfo>>`. Uses `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)`. The source GDI name comes from `DISPLAYCONFIG_SOURCE_DEVICE_NAME`, `target_path` from `DISPLAYCONFIG_TARGET_DEVICE_NAME.monitorDevicePath`, and the adapter from `sourceInfo.adapterId`. Rect/work/primary come from `EnumDisplayMonitors` + `GetMonitorInfoW`, matched by GDI name. The adapter name comes from `IDXGIFactory4::EnumAdapterByLuid` → `DXGI_ADAPTER_DESC1.Description`.

- [ ] **Step 1: Write failing tests** for `group_and_number`:
  - `extended_two_monitors`: primary at x=0 and secondary at x=−1920 → primary is number 1, the other number 2.
  - `duplicate_mode_is_one_monitor`: two paths with the same `source_gdi` and target paths `"B"`, `"A"` → one monitor with id `"A"`.
  - `single_monitor`: one path → one monitor, number 1.
- [ ] **Step 2:** Run `cargo test -p livepaper monitors`. Expected: FAIL.
- [ ] **Step 3:** Implement `group_and_number` and `enumerate`.
- [ ] **Step 4:** Add the integration test `enumerate_finds_active_monitors` (`#[cfg(windows)]`): ≥ 1 monitor, every `id` non-empty, exactly one `primary`, every adapter name non-empty. Run `cargo test -p livepaper monitors -- --nocapture`. Expected: pass, and on the test machine it prints 2 monitors on the same adapter.
- [ ] **Step 5:** Commit: `feat: monitor enumeration via QueryDisplayConfig`.

---

### Task 5: MF runtime, SHA-256 and MP4 writer

**Files:**
- Create: `crates/livepaper-core/src/media/{mod.rs,mp4_writer.rs}`

**Interfaces:**
- Produces:
  - `MfRuntime::start() -> windows::core::Result<MfRuntime>`: `CoInitializeEx(MTA)` + `MFStartup`; `Drop` → `MFShutdown`. Safe to hold one per thread.
  - `sha256_file(path: &Path) -> io::Result<String>`: lowercase hex via BCrypt, streamed in 1 MiB chunks
  - `Mp4Writer::create(path: &Path, width: u32, height: u32, bitrate: u32) -> windows::core::Result<Mp4Writer>`: H.264 via `IMFSinkWriter`. Tries hardware transforms first and retries without them if creating or configuring the writer fails. Odd `width`/`height` are padded up to even (black).
  - `Mp4Writer::write_frame(&mut self, bgra: &[u8], stride: u32, pts_us: i64, duration_us: i64)`, `finish(self)`
  - Test helper, exported behind `pub mod testutil` with `#[doc(hidden)]`: `make_test_video(path, w, h, frames, fps)` writes frames whose solid color cycles red, green, blue every 10 frames.

- [ ] **Step 1: Write failing test** `writes_playable_mp4`: write 60 frames of 320×180 @ 30 fps to `target/test-tmp/a.mp4`. Then open it with `MFCreateSourceReaderFromURL` and read `MF_PD_DURATION`. Assert the duration is within 1 frame (33 333 µs) of 2 000 000 µs. Also `sha256_known_value`: SHA-256 of a file containing `abc` == `ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad`.
- [ ] **Step 2:** Run `cargo test -p livepaper-core media`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p livepaper-core media`. Expected: pass. Also write a 321×181 video and assert it succeeds (padding).
- [ ] **Step 5:** Commit: `feat(core): MF runtime, sha256 and H.264 MP4 writer`.

---

### Task 6: GIF import

**Files:**
- Create: `crates/livepaper/src/platform/windows/gif.rs`

**Interfaces:**
- Consumes: `Mp4Writer`, `sha256_file`, `paths::cache_dir` (Tasks 1, 5)
- Produces:
  - `convert_gif(gif: &Path, cache_dir: &Path) -> Result<PathBuf, GifError>`. Returns `cache_dir/<sha256>.mp4`; if that file already exists, returns it without converting.
  - Frames are read with WIC (`IWICBitmapDecoder`, GIF container) and composited onto a logical-screen-sized BGRA canvas, honoring the disposal methods (none/keep, restore-to-background, restore-to-previous). Transparent pixels → black. Delay comes from `/grctlext/Delay` in cs, and a delay of ≤ 1 cs counts as 10 cs. Timestamps are cumulative. Bitrate is `max(1_000_000, w*h*4)`.
  - Conversion writes to `<hash>.mp4.part` and renames when done, so a crash never leaves a half file in the cache.
  - Test helper `write_test_gif(path, w, h, delays_cs: &[u16])` uses the WIC GIF encoder.

- [ ] **Step 1: Write failing tests**
  - `converts_and_caches`: a 3-frame 64×64 GIF with delays [10, 10, 10] → the MP4 exists and its duration is 300 ms ± 1 frame. A second call returns the same path, and the file's mtime is unchanged.
  - `odd_gifs_convert`: 65×33 with delays [0, 1, 5] → duration 100 + 100 + 50 = 250 ms ± 34 ms.
  - Single-frame GIF → a valid MP4 with duration 100 ms.
- [ ] **Step 2:** Run `cargo test -p livepaper gif`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p livepaper gif`. Expected: 3 passed.
- [ ] **Step 5:** Commit: `feat: GIF to H.264 conversion with cache`.

---

### Task 7: GPU devices and decoder

**Files:**
- Create: `crates/livepaper/src/platform/windows/{gpu.rs,decoder.rs}`

**Interfaces:**
- Consumes: `AdapterId` (Task 4), `MfRuntime`, `testutil::make_test_video` (Task 5)
- Produces:
  - `enum GpuKind { Hardware, Warp }`
  - `struct Gpu { adapter: AdapterId, name: String, kind: GpuKind, device: ID3D11Device, context: ID3D11DeviceContext, dxgi_manager: IMFDXGIDeviceManager }`
  - `create_gpu(adapter: AdapterId) -> Result<Gpu>`. Creates a hardware device on `EnumAdapterByLuid(adapter)` with `BGRA_SUPPORT | VIDEO_SUPPORT` and multithread protection on. Falls back to `create_warp()` if the adapter has `DXGI_ADAPTER_FLAG_SOFTWARE`, VendorId is `0x1414`, device creation fails, or `LIVEPAPER_FORCE=warp`.
  - `create_warp() -> Result<Gpu>`
  - `enum DecodePath { Hardware, Software, Warp }` (`#[repr(u8)]`)
  - `enum FrameTexture { Nv12 { tex: ID3D11Texture2D, index: u32 }, Bgra(ID3D11Texture2D) }`
  - `struct DecodedFrame { pts_us: i64, duration_us: i64, tex: FrameTexture }`
  - `Decoder::open(path: &Path, gpu: &Gpu, max_out: (u32,u32), force_software: bool) -> Result<Decoder, DecodeError>`
  - `Decoder::{path() -> DecodePath, size() -> (u32,u32), duration_us() -> i64, next() -> Result<Option<DecodedFrame>>, rewind() -> Result<()>}`
  - `enum DecodeError { NotFound, Unsupported(String), Other(windows::core::Error) }`
- Path selection, in order:
  1. **Hardware.** Use this when the GPU is Hardware and nothing forces software. Set `MF_SOURCE_READER_D3D_MANAGER` and `MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS`, deselect all streams except the first video stream, and request NV12 output. Read the first sample. If that fails, or the buffer doesn't cast to `IMFDXGIBuffer`, reopen as Software.
  2. **Software.** Open with no D3D manager and `MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING`. Request RGB32, with `MF_MT_FRAME_SIZE` capped to `max_out` while keeping the aspect ratio. Upload each frame into a reused `D3D11_USAGE_DEFAULT` BGRA texture with `UpdateSubresource`. The path is `Warp` when `gpu.kind == Warp`.
- `LIVEPAPER_FORCE=software` sets `force_software`. Known limit (recorded, not fixed): if a vendor decoder silently decodes in software into D3D textures, it is reported as Hardware. The analyzer will show VideoDecode near 0 with high CPU.

- [ ] **Step 1: Write failing tests** (fixture: 60 frames, 320×180 @ 30 fps):
  - `hardware_decode_reads_all_frames`: on `create_gpu(primary adapter)`, read until `None` → 60 frames, non-decreasing pts, last pts ≈ 1 966 667 µs ± 1 000. `path()` is Hardware on a hardware GPU.
  - `rewind_restarts_at_zero`: after `rewind()`, the first `pts_us` < 1 000.
  - `software_path_when_forced`: `force_software = true` → `path() == Software` and 60 frames.
  - `warp_path_works`: `create_warp()` → `path() == Warp` and 60 frames.
  - `open_missing_and_garbage_files_fail_cleanly`: a missing path → `NotFound`; a file of 4 KiB random bytes → `Unsupported`; neither panics.
- [ ] **Step 2:** Run `cargo test -p livepaper decoder`. Expected: FAIL.
- [ ] **Step 3:** Implement `gpu.rs` and `decoder.rs`.
- [ ] **Step 4:** Run `cargo test -p livepaper decoder`. Expected: 5 passed.
- [ ] **Step 5:** Commit: `feat: GPU device creation and decoder with hardware/software/WARP paths`.

---

### Task 8: Presenter

**Files:**
- Create: `crates/livepaper/src/platform/windows/presenter.rs`, `crates/livepaper/src/platform/windows/convert.hlsl` (`include_str!`, compiled at runtime with `D3DCompile` from the in-box `d3dcompiler_47.dll`)

**Interfaces:**
- Consumes: `Gpu`, `DecodedFrame`, `FrameTexture` (Task 7); `fit_rects`, `FitMode` (Tasks 1–2)
- Produces:
  - `enum PresentResult { Shown, Occluded }`
  - `Presenter::for_hwnd(gpu: &Gpu, hwnd: HWND, size: (u32,u32), force_shader: bool) -> Result<Presenter>`: flip-model swap chain, `FLIP_DISCARD`, 2 buffers, BGRA8
  - `Presenter::offscreen(gpu: &Gpu, size: (u32,u32), force_shader: bool) -> Result<Presenter>` (for tests)
  - `draw(&mut self, frame: &DecodedFrame, src_size: (u32,u32), fit: FitMode) -> Result<()>`: clears to black, then converts and scales into `dst`
  - `present(&mut self) -> Result<PresentResult>`: `Present(1, 0)`; `DXGI_STATUS_OCCLUDED` → `Occluded`; a no-op for offscreen
  - `resize(&mut self, size: (u32,u32)) -> Result<()>`, `uses_shader(&self) -> bool`, `read_pixel(&self, x: u32, y: u32) -> Result<[u8; 4]>` (offscreen only; BGRA)
- Conversion: use `ID3D11VideoProcessor` (source rect = fit src, dest rect = fit dst) for NV12 and BGRA input. If the video device/processor can't be created, or `force_shader` / `LIVEPAPER_FORCE=shader` is set, use the shader path: a full-screen-triangle vertex shader with two pixel shaders (NV12 via R8 + R8G8 SRVs with BT.709 limited-range→RGB, and a plain BGRA sample), using a linear sampler and a viewport set to the dst rect.

- [ ] **Step 1: Write failing tests**, using a 320×180 frame from the fixture's first (red) frame and an offscreen target of 200×200:
  - `fit_letterboxes_with_video_processor`: Fit → pixel (100,100) has R > 200, G < 60, B < 60; pixel (100,5) is black (all < 10).
  - `fill_covers_whole_target`: Fill → pixel (100,5) is red.
  - `shader_path_matches`: the same two assertions with `force_shader = true`, and `uses_shader()` is true.
  - `software_frame_draws`: a Bgra frame from a `force_software` decoder → center pixel is red.
- [ ] **Step 2:** Run `cargo test -p livepaper presenter`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p livepaper presenter`. Expected: 4 passed.
- [ ] **Step 5:** Commit: `feat: presenter with video processor and shader fallback`.

---

### Task 9: Desktop attach

**Files:**
- Create: `crates/livepaper/src/platform/windows/desktop.rs`, `crates/livepaper/examples/attach_color.rs`

**Interfaces:**
- Consumes: `MonitorInfo`, `Rect`
- Produces:
  - `enum DesktopLayout { Modern, Legacy }`
  - `struct DesktopHost { worker: HWND, layout: DesktopLayout, origin: (i32, i32) }`. `origin` is the worker client (0,0) in virtual-screen physical pixels (`ClientToScreen`).
  - `attach() -> Result<DesktopHost>`. Finds `Progman` and sends `0x052C` (wParam 0xD, lParam 0x1) with `SendMessageTimeoutW` (1000 ms). Modern layout = a `WorkerW` child of Progman. Legacy = the top-level `WorkerW` that follows the one containing `SHELLDLL_DefView`. Errors if neither is found.
  - `create_monitor_window(host: &DesktopHost, rect: Rect) -> Result<HWND>`: class `Livepaper.Monitor`, `WS_CHILD | WS_VISIBLE`, `WS_EX_NOACTIVATE`, placed at `to_host_coords(rect, host.origin)`, at the bottom of the z-order in Modern layout so it stays below `SHELLDLL_DefView`
  - `to_host_coords(rect: Rect, origin: (i32,i32)) -> Rect` (pure)
  - `repaint_wallpaper()`: `SystemParametersInfoW(SPI_GETDESKWALLPAPER)`, then `SPI_SETDESKWALLPAPER` with the same path and `SPIF_SENDCHANGE`. Safe to call from any thread, and called at startup before attaching.
  - `destroy_monitor_window(hwnd: HWND)`

- [ ] **Step 1: Write failing test** `host_coords_offset_negative_origin`: origin (−1920, 0); rect (−1920,0,0,1080) → (0,0,1920,1080); rect (0,0,2560,1440) → (1920,0,4480,1440).
- [ ] **Step 2:** Run `cargo test -p livepaper desktop`. Expected: FAIL. Implement `desktop.rs`. Run again. Expected: pass.
- [ ] **Step 3:** Write `examples/attach_color.rs`. It enumerates monitors, attaches, creates a window per monitor, fills each with a solid color (monitor 1 teal, monitor 2 orange) through `Presenter`, waits 5 s, then destroys the windows and calls `repaint_wallpaper()`.
- [ ] **Step 4: Manual check.** Run `cargo run -p livepaper --example attach_color`. Expected: both monitors show their color *behind* the desktop icons; icons and the desktop right-click menu still work; after 5 s the normal wallpaper is back with no black area. Then run `taskkill /im explorer.exe /f; start explorer` and rerun: it must still attach.
- [ ] **Step 5:** Commit: `feat: attach behind desktop icons (24H2 and legacy layouts)`.

---

### Task 10: Playback thread

**Files:**
- Create: `crates/livepaper/src/platform/windows/playback.rs`
- Modify: `crates/livepaper/src/ui_model.rs` (create it with just `PauseReasons` here; Task 11 fills in the rest)

**Interfaces:**
- Consumes: Tasks 2, 7, 8 (`FrameClock`, `Gpu`, `Decoder`, `Presenter`)
- Produces:
  - `ui_model::PauseReasons(u16)` with consts `USER=1, COVERED=2, FULLSCREEN_APP=4, OCCLUDED=8, LOCKED=16, DISPLAY_OFF=32, BATTERY_SAVER=64, TELEMETRY_ISOLATION=128`, plus `is_empty()`, `insert()`, `remove()`, `contains()`
  - `struct Assignment { monitor_id: String, hwnd: HWND, size: (u32,u32), file: PathBuf, fit: FitMode }` (HWND is wrapped as `Send`)
  - `enum PlaybackCmd { Assign(Vec<Assignment>), SetPause { monitor_id: String, reasons: PauseReasons }, Quit }`
  - `struct MonitorStats { video_pos_us: AtomicI64, loop_no: AtomicU32, presented: AtomicU64, dropped: AtomicU64, paused: AtomicBool, decode_path: AtomicU8, file_gen: AtomicU32 }`
  - `type StatsTable = Arc<RwLock<HashMap<String, Arc<MonitorStats>>>>`
  - `enum PlaybackEvent { DecodePath { monitor_id: String, file: PathBuf, path: DecodePath }, Error { monitor_id: String, file: PathBuf, error: String } }`
  - `spawn(adapter: AdapterId, stats: StatsTable, notify: Box<dyn Fn(PlaybackEvent) + Send>) -> PlaybackHandle`
  - `PlaybackHandle::{send(&self, PlaybackCmd), quit_and_join(self, timeout: Duration) -> bool, uses_warp(&self) -> bool}`
- Thread rules:
  - Each thread owns `MfRuntime`, `Gpu`, decoders keyed by file path (one per file, shared across monitors), and a `Presenter` per monitor.
  - It waits on `WaitForMultipleObjects([cmd_event, timer, occlusion_event])`. The timer is a `CREATE_WAITABLE_TIMER_HIGH_RESOLUTION` waitable timer, armed only when some decoder is active. With nothing playing it waits `INFINITE` on events only. `occlusion_event` comes from `IDXGIFactory2::RegisterOcclusionStatusEvent`. On `Occluded`, set `OCCLUDED` for that monitor; the event clears it.
  - Each decoder keeps a one-frame lookahead and uses `FrameClock::decide`. When it presents, every unpaused monitor showing that file is drawn and presented. The clock pauses when all of that decoder's monitors are paused and resumes at the same position.
  - At end of stream: `rewind()`, `clock.wrap(duration)`, `loop_no += 1`. The first frame is pre-read before the last frame's due time.
  - A single-frame video presents once, then the timer is not re-armed.
  - `PlaybackEvent::DecodePath` is sent once per (monitor, file) when the path isn't Hardware. Errors are sent as `Error` and that monitor is left black.

- [ ] **Step 1: Write failing tests** (a hidden top-level 320×180 window as the HWND; fixture of 90 frames @ 30 fps):
  - `presents_at_video_rate_not_refresh`: run 2 s → `presented` between 54 and 63.
  - `pause_stops_and_resume_continues`: pause 500 ms → `presented` doesn't change, and `video_pos_us` doesn't move by more than 34 ms. After resume, it keeps increasing.
  - `same_file_two_monitors_one_decoder`: two windows with the same file → both see `presented` ≈ 60 in 2 s. Add a debug-only `decoder_count()` command reply and assert it is 1.
  - `single_frame_video_presents_once`: `presented == 1` after 1 s.
  - `quit_joins_fast`: `quit_and_join(2 s)` returns true within 2 s.
- [ ] **Step 2:** Run `cargo test -p livepaper playback`. Expected: FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test -p livepaper playback`. Expected: 5 passed. Check that CPU while paused is ~0 by also asserting that thread kernel+user time (`GetThreadTimes`) grows < 1 ms during a 1 s pause.
- [ ] **Step 5:** Commit: `feat: per-GPU playback thread with frame-due presentation`.

---

### Task 11: UI model, tray and app wiring (single monitor path end to end)

**Files:**
- Modify: `crates/livepaper/src/ui_model.rs`
- Create: `crates/livepaper/src/{app.rs,reconcile.rs}` (`reconcile.rs` with just `plan_assignments` here), `crates/livepaper/src/platform/windows/{events.rs,tray.rs,shell.rs}`
- Modify: `crates/livepaper/src/main.rs`

**Interfaces:**
- Consumes: everything above
- Produces (`ui_model.rs`, all pure):
  - `enum MonitorStatus { Empty, Playing(DecodePath), Paused(PauseReasons) }`
  - `struct MonitorView { number: u32, width: u32, height: u32, primary: bool, fit: FitMode, status: MonitorStatus }`
  - `monitor_label(&MonitorView) -> String` → `"Monitor 1 — 2560×1440 (primary)"` / `"Monitor 2 — 1920×1080"`
  - `enum MenuCmd { ChooseFile(u32), SetFit(u32, FitMode), Clear(u32), SameFileAll, TogglePause, RecordAll, RecordOnly(u32), RecordStop, OpenTelemetryFolder, ToggleAutostart, Quit }` (u32 = monitor number)
  - `struct MenuItem { label: String, cmd: Option<MenuCmd>, checked: bool, enabled: bool, separator: bool, children: Vec<MenuItem> }`
  - `build_menu(monitors: &[MonitorView], paused: bool, recording: Option<RecordMode>, autostart: bool) -> Vec<MenuItem>`. Exact labels: `Choose file…`, `Fill`, `Fit`, `Clear`, `Same file on all monitors…` (only when ≥ 2 monitors), `Pause` / `Resume`, `Record telemetry` ▸ `All monitors`, `Monitor N only` (only when ≥ 2 monitors), `Stop` (enabled only while recording), `Open telemetry folder`, `Start with Windows` (checked = autostart), `Quit`.
  - `tooltip(monitors: &[MonitorView], paused: bool) -> String`, at most 127 UTF-16 units; when truncated it ends with `…`. Exact copy:
    - no monitor has a file → `Livepaper — no wallpaper set`
    - user pause → `Livepaper — paused`
    - all monitors with files paused, with the same top reason → `Livepaper — paused (<reason>)`, where reasons are `locked`, `display off`, `battery saver`, `fullscreen app` (FULLSCREEN_APP or COVERED), `hidden` (OCCLUDED), `recording another monitor`. The top reason follows the priority USER > LOCKED > DISPLAY_OFF > BATTERY_SAVER > FULLSCREEN_APP > COVERED > OCCLUDED > TELEMETRY_ISOLATION.
    - otherwise → `Livepaper — playing on N monitor(s)` (`monitor` when N = 1)
    - plus one line `\nMonitor N — CPU decoding (higher CPU use)` for each Software/Warp monitor
- Produces (`reconcile.rs`):
  - `plan_assignments(monitors: &[MonitorInfo], cfg: &Config) -> BTreeMap<AdapterId, Vec<(MonitorInfo, PathBuf, FitMode)>>`. Monitors without a file are omitted, and adapters with nothing to play are absent.
- Platform:
  - `events.rs`: a hidden **top-level** window of class `Livepaper.Hidden` (`WS_POPUP`, `WS_EX_TOOLWINDOW`, never shown). It is not message-only, because message-only windows don't get `TaskbarCreated`/`WM_DISPLAYCHANGE` broadcasts. App messages: `WM_APP+1` tray callback, `WM_APP+2` show menu, `WM_APP+3` playback event, `WM_APP+4` GIF conversion done.
  - `tray.rs`: `Tray::new(hwnd)`, `set_tooltip(&str)`, `set_theme_icon(dark: bool)`, `show_menu(&[MenuItem]) -> Option<MenuCmd>` (`SetForegroundWindow` + `TrackPopupMenuEx`), `notify(title, text)` (`NIF_INFO`), `remove()`. Icons are drawn in code as two 32×32 32-bpp DIBs (light glyph for dark taskbars, dark glyph for light), chosen from `SystemUsesLightTheme` and updated on `WM_SETTINGCHANGE` "ImmersiveColorSet". File dialog: `IFileOpenDialog` filtered to `*.mp4;*.mov;*.mkv;*.webm;*.wmv;*.avi;*.m4v;*.gif`.
  - `shell.rs`: `set_autostart(bool)` (`HKCU\...\Run`, value `Livepaper` = `"<exe>"`), `ensure_start_menu_shortcut()` (`IShellLinkW` → `%APPDATA%\Microsoft\Windows\Start Menu\Programs\Livepaper.lnk`), `open_folder(path)`.
- `main.rs`:
  - `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)`.
  - Single-instance mutex `Local\Livepaper.SingleInstance`. If it already exists: `FindWindowW("Livepaper.Hidden")`, `AllowSetForegroundWindow(owner pid)`, post `WM_APP+2`, exit 0.
  - Panic hook: append the message to `crash.log`, `repaint_wallpaper()`, remove the tray icon (handle stored in a static).
- `app.rs`:
  - Startup: `repaint_wallpaper()` → load config → enumerate → attach → create windows → `plan_assignments` → spawn/assign playback threads.
  - Choosing a GIF converts it on a worker thread with the notification `Converting GIF to video… this happens once per file.`, then assigns the cached MP4.
  - Missing configured files, decode errors and fallbacks raise notifications with this exact copy:
    - `Can't play this file: {name}. Try an MP4 (H.264) video.`
    - `Couldn't convert {name}: {error}`
    - `Monitor {n} is decoding {name} on the CPU. Re-encode it to H.264 so your GPU can decode it.` (once per file per session)
  - First run: `Livepaper is running in the tray. To keep its icon visible: Settings › Personalization › Taskbar › Other system tray icons › Livepaper.`, plus the Start menu shortcut, then set `first_run_done`.
  - Left-click toggles pause; right-click shows the menu. Every config change is saved immediately.
  - **Quit path** (`App::shutdown`), also run from `WM_ENDSESSION(TRUE)`: stop the recorder → `quit_and_join(2 s)` for each thread → destroy monitor windows → `repaint_wallpaper()` → `tray.remove()` → `PostQuitMessage`.

- [ ] **Step 1: Write failing tests** for `ui_model` and `plan_assignments`:
  - `labels`: as in the exact copy above.
  - `single_monitor_menu_hides_multi_items`: no `Same file on all monitors…` and no `Monitor 1 only`.
  - `two_monitor_menu_has_record_only_items`.
  - `tooltip_playing_two`: → `Livepaper — playing on 2 monitors`.
  - `tooltip_fullscreen`: both paused with COVERED → `Livepaper — paused (fullscreen app)`.
  - `tooltip_cpu_line`: monitor 2 Software → contains `Monitor 2 — CPU decoding (higher CPU use)`.
  - `tooltip_truncates`: 6 CPU monitors → `encode_utf16().count() <= 127` and ends with `…`.
  - `plan_skips_monitors_without_file`.
  - `plan_groups_same_adapter`.
- [ ] **Step 2:** Run `cargo test -p livepaper ui_model reconcile`. Expected: FAIL. Implement. Run again. Expected: pass.
- [ ] **Step 3:** Implement the platform wiring, `app.rs` and `main.rs`.
- [ ] **Step 4: Manual check** (`cargo run -p livepaper --release`):
  - The tray icon appears; the menu matches §5.7 for the current monitors.
  - Choose a video for monitor 1 → it plays behind the icons.
  - Fill/Fit switch takes effect live.
  - Choose a GIF → the convert notification, then it plays.
  - Pause/Resume via left-click.
  - The tooltip text is correct.
  - A second launch pops the menu at the cursor.
  - **Quit → normal wallpaper, no black, the process is gone** (check Task Manager).
  - Win+B, arrow keys and Enter operate the menu; Narrator reads the items.
- [ ] **Step 5:** Commit: `feat: tray app, config persistence, clean quit`.

---

### Task 12: Monitors coming and going

**Files:**
- Modify: `crates/livepaper/src/reconcile.rs`, `crates/livepaper/src/app.rs`, `crates/livepaper/src/platform/windows/events.rs`

**Interfaces:**
- Produces:
  - `enum ThreadAction { Spawn(AdapterId), Assign(AdapterId), Quit(AdapterId) }`
  - `diff_threads(running: &BTreeSet<AdapterId>, planned: &BTreeMap<AdapterId, _>) -> Vec<ThreadAction>` (pure). Quit actions come first, then Spawn, then Assign, ordered by AdapterId within each group.
  - `App::on_topology_changed()`, triggered by `WM_DISPLAYCHANGE`, `WM_DEVICECHANGE` (`DBT_DEVNODES_CHANGED`) and `TaskbarCreated`. Each trigger (re)starts a 500 ms one-shot `SetTimer`. When the timer fires: kill it → re-enumerate → re-`attach()` → destroy and recreate all monitor windows → `diff_threads` → apply → send fresh `Assign` to every surviving thread → rebuild menu and tooltip.

- [ ] **Step 1: Write failing tests**:
  - `reconcile_two_to_one_quits_nothing_when_same_adapter`: planned {A} with running {A} → `[Assign(A)]`.
  - `reconcile_gpu_disappears`: running {A, B}, planned {A} → `[Quit(B), Assign(A)]`.
  - `reconcile_new_gpu`: running {}, planned {A} → `[Spawn(A), Assign(A)]`.
  - `reconcile_returning_monitor_keeps_config`: `plan_assignments` with config entries for 2 monitors but only 1 enumerated → 1 assignment, and `cfg.monitors.len()` stays 2.
- [ ] **Step 2:** Run `cargo test -p livepaper reconcile`. Expected: FAIL. Implement. Run again. Expected: pass.
- [ ] **Step 3:** Wire the debounce and apply into `app.rs`/`events.rs`.
- [ ] **Step 4: Manual check.**
  - Two monitors with different files → Win+P "PC screen only" → within 2 s monitor 1 keeps playing, and the tray menu shows one monitor.
  - Win+P "Extend" → monitor 2 resumes its file within 2 s.
  - Win+P "Duplicate" → one wallpaper.
  - Restart Explorer → re-attaches.
  - Sleep/resume → plays.
  - No black areas at any point.
- [ ] **Step 5:** Commit: `feat: follow monitor changes without restart`.

---

### Task 13: Visibility pausing

**Files:**
- Create: `crates/livepaper/src/platform/windows/visibility.rs`
- Modify: `crates/livepaper/src/app.rs`, `crates/livepaper/src/platform/windows/events.rs`

**Interfaces:**
- Produces:
  - `struct WindowSnapshot { rect: Rect, visible: bool, minimized: bool, cloaked: bool, ex_style: u32, class: String, ours: bool }`
  - `is_covering_candidate(w: &WindowSnapshot) -> bool`. False when the window is: invisible, minimized, cloaked (`DWMWA_CLOAKED`), ours, of class `Progman` | `WorkerW` | `Shell_TrayWnd` | `Shell_SecondaryTrayWnd`, `WS_EX_LAYERED` combined with `WS_EX_TRANSPARENT`, `WS_EX_TOOLWINDOW`, or `WS_EX_NOACTIVATE`.
  - `covered_monitors(windows: &[WindowSnapshot], monitors: &[(String, Rect /*work*/)]) -> HashSet<String>`: a candidate whose `rect.contains_rect(work)` covers that monitor
  - `Visibility::install(hwnd_notify)`. Installs `SetWinEventHook(WINEVENT_OUTOFCONTEXT)` for `EVENT_SYSTEM_FOREGROUND` and `EVENT_SYSTEM_MINIMIZESTART..MINIMIZEEND`. On every foreground change it re-hooks `EVENT_OBJECT_LOCATIONCHANGE`, scoped to the foreground window's process and thread id only (so cursor movement elsewhere doesn't wake us), and filtered to `OBJID_WINDOW`. Each relevant event runs `EnumWindows` → snapshots → `covered_monitors`, plus `SHQueryUserNotificationState` (`QUNS_BUSY` / `QUNS_RUNNING_D3D_FULL_SCREEN` / `QUNS_PRESENTATION_MODE` → FULLSCREEN_APP on `MonitorFromWindow(foreground)`).
  - In `events.rs`:
    - `WTSRegisterSessionNotification` → LOCKED on lock, cleared on unlock.
    - `RegisterPowerSettingNotification(GUID_CONSOLE_DISPLAY_STATE)` → DISPLAY_OFF when the value is 0.
    - `GUID_ENERGY_SAVER_STATUS`, or `GUID_POWER_SAVING_STATUS` if registration fails → BATTERY_SAVER.
    - `PBT_APMSUSPEND` / `PBT_APMRESUMEAUTOMATIC` → treated as DISPLAY_OFF.
  - `App` keeps `HashMap<String, PauseReasons>` and sends `SetPause` only when a monitor's reasons change. A pause lasting more than 60 s calls `EmptyWorkingSet(GetCurrentProcess())` once.

- [ ] **Step 1: Write failing tests**:
  - `maximized_window_covers`: rect (−8,−8,2568,1408) vs work (0,0,2560,1392) → covered.
  - `snapped_half_does_not_cover`.
  - `overlay_and_cloaked_windows_do_not_cover`: a full-monitor window with `WS_EX_LAYERED | WS_EX_TRANSPARENT` → not covered; a cloaked full-monitor window → not covered.
  - `taskbar_does_not_cover`.
  - `window_on_one_monitor_covers_only_that_one`.
- [ ] **Step 2:** Run `cargo test -p livepaper visibility`. Expected: FAIL. Implement. Run again. Expected: pass.
- [ ] **Step 3:** Wire the hooks and OS notifications.
- [ ] **Step 4: Manual check.**
  - Maximize a browser on monitor 1 → the tooltip shows monitor 1 paused, and Task Manager shows Livepaper CPU at 0.0 while monitor 2 keeps playing.
  - Restore it → resumes within 100 ms.
  - A fullscreen game/video → paused.
  - Win+L → paused.
  - The NVIDIA overlay (Alt+Z) does **not** pause it.
  - Moving the mouse over the desktop doesn't raise CPU.
- [ ] **Step 5:** Commit: `feat: event-driven visibility pausing`.

---

### Task 14: Telemetry recorder

**Files:**
- Create: `crates/livepaper/src/platform/windows/telemetry.rs`
- Modify: `crates/livepaper/src/app.rs`

**Interfaces:**
- Consumes: `telemetry::{Header, Sample, Writer, Engine, RecordMode}` (Task 3), `StatsTable` (Task 10), `PauseReasons::TELEMETRY_ISOLATION`
- Produces:
  - `struct EngineInstance { pid: u32, adapter: AdapterId, engine: Engine }`
  - `parse_engine_instance(name: &str) -> Option<EngineInstance>`. `engtype_3D` → ThreeD, `engtype_VideoDecode`, `engtype_VideoProcessing`, `engtype_Copy`; any other engtype (including vendor names and empty) → Other.
  - `parse_memory_instance(name: &str) -> Option<(u32, AdapterId)>`
  - `struct AdapterGpu { ours: [f32; 5], dwm: [f32; 5], system_total: f32 }`
  - `aggregate(values: &[(EngineInstance, f64)], our_pid: u32, dwm_pid: Option<u32>) -> HashMap<AdapterId, AdapterGpu>`. `ours` and `dwm` are sums per engine type, capped at 100. `system_total` = the max over engine types of the all-process sum, capped at 100.
  - `Recorder::start(mode: RecordMode, monitors: &[MonitorInfo], stats: StatsTable, dir: &Path) -> io::Result<Recorder>`, `Recorder::stop(self)`. The sampler thread:
    - Opens a PDH query with `PdhAddEnglishCounterW` for `\GPU Engine(*)\Utilization Percentage`, `\GPU Process Memory(*)\Dedicated Usage` and `\GPU Process Memory(*)\Shared Usage`, and discards the first collect.
    - Resolves the dwm pid via a ToolHelp snapshot, and again whenever a sample finds no dwm instances.
    - Every 100 ms writes one `Sample` per monitor in the stats table. CPU comes from `GetProcessTimes` deltas ÷ logical CPUs, working set from `GetProcessMemoryInfo`.
    - Adds a `FileEntry` (with `sha256_file`) the first time a file appears.
    - Flushes every 1 s and stops itself at 30 min.
  - `App`: menu `RecordAll` / `RecordOnly(n)` start a recorder. `Only` adds TELEMETRY_ISOLATION to all other monitors, and stopping removes it. Recording also stops on Quit.

- [ ] **Step 1: Write failing tests**:
  - `parses_3d`: `"pid_1234_luid_0x00000000_0x0000D1F3_phys_0_eng_0_engtype_3D"` → pid 1234, `AdapterId(0xD1F3)`, ThreeD.
  - `parses_high_luid`: `"pid_7_luid_0x00000001_0x00000002_phys_0_eng_3_engtype_VideoDecode"` → `AdapterId((1 << 32) | 2)`, VideoDecode.
  - `vendor_engine_is_other`: `..._engtype_Compute_0` → Other; `..._engtype_` → Other.
  - `garbage_is_none`.
  - `aggregate_splits_ours_dwm_system`: ours 3D 5.0, dwm 3D 2.0, another pid 3D 40.0, ours VideoDecode 3.0 → `ours[0] = 5`, `ours[1] = 3`, `dwm[0] = 2`, `system_total = 47`.
- [ ] **Step 2:** Run `cargo test -p livepaper telemetry`. Expected: FAIL. Implement. Run again. Expected: pass.
- [ ] **Step 3:** Integration test `records_and_reads_back` (playback on a hidden window plus `Recorder` for 2 s): `read()` returns ≥ 15 samples, `presented` > 0 summed, and the header has `interval_ms == 100`.
- [ ] **Step 4:** Commit: `feat: telemetry recorder (PDH, ours + dwm)`.

---

### Task 15: Analyzer — fold and spikes

**Files:**
- Create: `crates/livepaper-analyze/src/{fold.rs,spikes.rs}`

**Interfaces:**
- Consumes: `telemetry::{Recording, Sample, Engine}`
- Produces:
  - `group_samples(rec: &Recording) -> BTreeMap<(u16 /*monitor*/, u32 /*file*/), Vec<Sample>>`: excludes `FLAG_PAUSED` and `NO_FILE`
  - `dwm_baseline(rec: &Recording) -> Option<[f32; 5]>`: the per-engine median of `dwm` over the `t_ms` values at which every sample is paused; `None` if there are none
  - `percentile(values: &mut [f32], p: f32) -> f32` (nearest rank: index `ceil(p * n) - 1`; empty → 0)
  - `struct Bin { start_us: i64, n: u32, mean: [f32; 5], p95: [f32; 5], dwm_attr: [f32; 5], sys_mean: f32, presented: u32, cpu_decode: bool }`
  - `fold(samples: &[Sample], duration_us: i64, bin_us: i64, baseline: Option<[f32; 5]>) -> Vec<Bin>`. Uses `pos = video_pos_us.rem_euclid(duration_us)`. `dwm_attr = max(0, dwm - baseline)`, or raw dwm when there is no baseline.
  - `value(bin, e) = mean[e] + dwm_attr[e]`
  - `struct Segment { start_us: i64, end_us: i64, engines: Vec<Engine>, peak: f32, mean: f32 }`
  - `find_spikes(bins: &[Bin]) -> Vec<Segment>`. Per engine, a bin is flagged when `value > p90(values) && value >= 1.5 * median && value >= 1.0`. Adjacent flagged bins (any engine) merge. Sorted by `peak` descending.

- [ ] **Step 1: Write failing tests**:
  - `percentile_nearest_rank`: 1..=20 at p = 0.95 → 19.
  - `fold_three_loops`: 4 s video, samples every 100 ms for 12 s, ThreeD 10.0 except positions [2.0, 2.25) s at 40.0 → 16 bins, bin 8 mean 40.0, bin 0 mean 10.0.
  - `spike_found_and_merged`: bins 8 and 9 at 40 and the rest at 10 → one segment [2.0 s, 2.5 s), peak 40.
  - `flat_has_no_spikes`.
  - `tiny_noise_not_a_spike`: all 0 and one bin at 0.5 → none.
  - `baseline_from_paused`: samples where all are paused with dwm ThreeD 3.0 → baseline[0] = 3.0, and `dwm_attr` for dwm 5.0 = 2.0.
- [ ] **Step 2:** Run `cargo test -p livepaper-analyze`. Expected: FAIL. Implement. Run again. Expected: pass.
- [ ] **Step 3:** Commit: `feat(analyze): fold across loops and spike detection`.

---

### Task 16: Analyzer — video profile and causes

**Files:**
- Create: `crates/livepaper-analyze/src/{profile.rs,causes.rs}`

**Interfaces:**
- Consumes: `MfRuntime`, `testutil::make_test_video` (Task 5); `Bin`, `Segment` (Task 15)
- Produces:
  - `struct FrameInfo { pts_us: i64, bytes: u32, keyframe: bool }`
  - `struct VideoProfile { duration_us: i64, width: u32, height: u32, fps: f32, codec: String, frames: Vec<FrameInfo>, scene: Vec<(i64, f32)> }`. `codec` is one of `"H.264" | "HEVC" | "AV1" | "VP9" | other subtype GUID string`.
  - `profile(path: &Path) -> Result<VideoProfile>`. Compressed samples come from a Source Reader with no output type set (size via `GetTotalLength`, keyframe via `MFSampleExtension_CleanPoint`). Scene scores come from a second reader with advanced video processing, RGB32 at 64×36.
  - `scene_score(prev: &[u8], cur: &[u8]) -> f32`: mean absolute luma difference ÷ 255 (luma = (77R + 150G + 29B) >> 8)
  - `hardware_decoders() -> Vec<String>`: codecs from `MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_HARDWARE)` that match HEVC/AV1/VP9/H.264
  - `enum Cause { Keyframe, BitrateBurst, SceneChange, LoopSeam, Stall, ExternalLoad, CpuDecode, Mixed }`
  - `attribute(seg: &Segment, bins: &[Bin], bin_us: i64, profile: Option<&VideoProfile>, mixed: bool) -> Vec<Cause>`. Rules (planning calls):
    - Keyframe: a keyframe pts in `[start - bin_us, end)`.
    - BitrateBurst: the max frame bytes in the segment ≥ 2.0 × the median frame bytes.
    - SceneChange: a score ≥ 0.25 in the segment.
    - LoopSeam: `start < 500_000 || end > duration - 500_000`.
    - Stall: presented in the segment < 0.5 × expected frames in it.
    - ExternalLoad: mean of `sys_mean - max_e value(bin, e)` ≥ 30.0.
    - CpuDecode: any bin `cpu_decode`.
    - Mixed: as passed in.
  - `suggestion(c: Cause) -> &'static str`, exact copy:
    - Keyframe → `Re-encode with a longer keyframe interval (GOP), e.g. 5–10 s.`
    - BitrateBurst → `Re-encode with constrained VBR or a lower peak bitrate.`
    - SceneChange → `Scene changes are expensive to decode; a lower bitrate or resolution reduces their cost.`
    - LoopSeam → `Trim the clip so the last frame matches the first, or cut the loop on a keyframe.`
    - Stall → `Frames were dropped here; check the decode path and other GPU load.`
    - ExternalLoad → `Another app was using the GPU heavily here; this spike may not be Livepaper's.`
    - CpuDecode → `This video is CPU-decoded; re-encode to H.264 so the GPU decodes it in hardware.`
    - Mixed → `Two different videos shared this GPU; record one monitor only for a clean reading.`
  - `file_suggestions(profile: &VideoProfile, bins: &[Bin], monitor: (u32, u32), hw: &[String]) -> Vec<String>`:
    - mean VideoProcessing ≥ mean VideoDecode and the size differs from the monitor → `Pre-scale the video to the monitor's resolution ({w}×{h}) to cut scaling work.`
    - fps > 30.5 → `Reduce the video to 30 fps.`
    - codec H.264 and `hw` contains HEVC or AV1 → `This GPU decodes {HEVC/AV1} in hardware; re-encoding to it can lower the bitrate at the same quality.`

- [ ] **Step 1: Write failing tests**:
  - `profile_fixture`: 60 frames @ 30 fps → `frames.len() == 60`, `frames[0].keyframe`, duration 2 s ± 34 ms, codec `"H.264"`, scene scores > 0.25 at the color changes (every 10 frames).
  - `scene_score_bounds`: identical → 0.0; all-black vs all-white → 1.0.
  - `keyframe_cause`, `seam_cause`, `external_cause`: each a synthetic bin/segment set → the expected `Cause` is present.
  - `suggestions_exact_copy`: `suggestion(Cause::Keyframe)` equals the copy above.
  - `fps_suggestion`: a profile with fps 60 → contains `Reduce the video to 30 fps.`
- [ ] **Step 2:** Run `cargo test -p livepaper-analyze`. Expected: FAIL. Implement. Run again. Expected: pass.
- [ ] **Step 3:** Commit: `feat(analyze): video profiling and cause attribution`.

---

### Task 17: Analyzer — HTML report, compare and CLI

**Files:**
- Create: `crates/livepaper-analyze/src/{compare.rs,html.rs}`
- Modify: `crates/livepaper-analyze/src/main.rs`

**Interfaces:**
- Consumes: Tasks 3, 15, 16
- Produces:
  - `struct Summary { ours: [f32; 5], dwm_attr: [f32; 5], per_adapter_total: BTreeMap<u16, f32>, cpu_pct: f32, working_set_mb: f32, presented_per_s: f32, dropped: u64 }`
  - `summarize(rec: &Recording, monitor: u16, baseline: Option<[f32; 5]>) -> Summary`: averages over unpaused samples
  - `pair_monitors(a: &Header, b: &Header, overrides: &[(u32, u32)]) -> Vec<(u16, u16)>`: matches on the same `MonitorMeta.id`; overrides are monitor *numbers* as shown in the tray (`--pair 1=2`)
  - `needs_normalized(dur_a: i64, dur_b: i64) -> bool`: `|a - b| / max(a, b) > 0.02`
  - `mixed_groups(rec: &Recording) -> HashSet<(u16, u32)>`: groups whose samples overlap in time with an unpaused sample of a *different* file on the same adapter
  - `escape(s: &str) -> String`, `render_report(model: &ReportModel) -> String`, `render_compare(model: &CompareModel) -> String`.
    - `ReportModel` holds the header, per-group bins, segments with causes and suggestions, profile, summary and notes.
    - `CompareModel` holds paired summaries and bins.
    - HTML is a single document with inline `<style>` and inline SVG charts: per-engine mean lines + p95 band, compressed-size bars, keyframe ticks, scene markers. It also has the ranked segment table, the summary cards and a notes list (e.g. "Video file not found; profile-based causes unavailable.", "No idle baseline; dwm shown in full.", "Mixed — not attributable"). It contains no `http://` or `https://`.
  - CLI:
    - `livepaper-analyze report <rec.lptl> [--out <file>]` (default `<rec>.html`)
    - `livepaper-analyze compare <before> <after> [--out <file>] [--pair N=M]...` (default `<after>.compare.html`)
    - Exit 0 on success, 2 on usage errors (the usage text goes to stderr), 1 on other errors. A truncated recording adds a note but still renders.

- [ ] **Step 1: Write failing tests**:
  - `escape_html`: `a&b<c>` → `a&amp;b&lt;c&gt;`.
  - `report_is_self_contained`: the rendered report contains `<svg`, contains no `http://` or `https://`, and has one table row per segment.
  - `report_without_video_file`: a model built with `profile = None` renders and contains the note text above.
  - `pair_by_id`, `pair_override`.
  - `normalized_threshold`: 10 s vs 10.1 s → false; 10 s vs 10.5 s → true.
  - `mixed_detected`: two files unpaused on the same adapter at the same t → both groups mixed.
- [ ] **Step 2:** Run `cargo test -p livepaper-analyze`. Expected: FAIL. Implement. Run again. Expected: pass.
- [ ] **Step 3:** End-to-end: record 60 s with the app (Task 14), then run `cargo run -p livepaper-analyze --release -- report <file>`. Expected: an HTML file that opens offline and shows the timeline, spikes table and summary.
- [ ] **Step 4:** Commit: `feat(analyze): HTML report, compare and CLI`.

---

### Task 18: Whole-system verification on the test machine

**Files:**
- Create: `docs/verification-2026-12.md` (filled-in results)

- [ ] **Step 1:** Run `cargo test --workspace` and `cargo build --workspace --release`. Expected: all pass; note the size of `livepaper.exe`.
- [ ] **Step 2: §6 targets.** Use a 1080p30 H.264 clip on both monitors and record 5 minutes with "All monitors". Measure from the report and Task Manager:
  - CPU < 1% while playing.
  - Presents per second ≈ 30 on the 200 Hz monitor.
  - GPU (ours + dwm) in low single digits.
  - Working set < 60 MB.
  - Then pause via the tray for 2 minutes → CPU 0.0 and process CPU time not increasing (Process Explorer cycles delta ≈ 0).
- [ ] **Step 3: Fallbacks** (hardware-agnostic). Run with `LIVEPAPER_FORCE=software`, then `=warp`, then `=shader`. Each must play, show the CPU-decoding tooltip line where applicable, and record the fallback flags in telemetry.
- [ ] **Step 4: Desktop safety matrix.** Each must leave a normal desktop and no crash:
  - Quit from the tray.
  - Sign out.
  - Restart Explorer while playing.
  - Win+P single ↔ extend ↔ duplicate.
  - Monitor 2 power off/on.
  - Sleep/resume.
  - Lock/unlock.
  - A configured file deleted, then app restart (notification shown, monitor blank).
  - A corrupt `.mp4` chosen.
  - `taskkill /f` (desktop may be stale), then relaunch (fixed on startup).
- [ ] **Step 5:** Write the results into `docs/verification-2026-12.md`, including any target missed and its measured value. Commit: `docs: verification results`.
