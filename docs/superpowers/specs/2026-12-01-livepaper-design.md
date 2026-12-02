# Livepaper — design

Date: 2026-12-01
Status: approved 2026-12-03, with the hardware-agnostic amendment (§3, §5.4)
Working name: **Livepaper** (crates `livepaper` and `livepaper-analyze`; rename freely)

## 1. Intent

A live wallpaper for Windows 11 that plays a GIF or video behind the desktop icons, and
costs as close to nothing as possible. The defining quality is not features — it is
**resource cost**: near-zero CPU, minimal GPU, small memory, and *zero* work whenever the
wallpaper cannot be seen. It should feel like part of Windows: native APIs only, no
bundled runtimes, no browser engine, no player library.

A companion **telemetry analyzer** exists so we can see *which moments of a given video*
make the GPU work hardest, and use that to drive methods for lowering GPU cost (re-encode
settings, decode paths, presentation tricks).

Linux support is a later goal. Now: Windows 11 only, but platform code is kept behind a
clear boundary so a Linux backend can be added later.

## 2. Goals, non-goals, anti-goals

**Goals**
- Play an imported video (MP4/MOV/MKV/WebM with codecs Windows can decode in hardware) or
  GIF as the desktop wallpaper, behind icons, looping seamlessly.
- Per-monitor wallpaper: each monitor can show its own file (or none).
- Tray icon is the *only* UI.
- Pause all decoding and presenting when the wallpaper is not visible; resume instantly.
- Telemetry recording toggled from the tray; a separate analyzer turns recordings into a
  report that pinpoints GPU spikes by video timestamp.

**Non-goals (for this version)**
- Audio (audio streams are never decoded).
- Web/HTML, shader, or interactive wallpapers.
- Settings window, playlists, slideshows, scheduling, workshop/online library.
- GIF transparency (transparent pixels become black).
- Linux (boundary only, no implementation).

**Anti-goals — failure even if it "works"**
- Rendering at monitor refresh rate (e.g. 200 Hz) instead of video frame rate.
- Any polling loop or timer wake-ups while paused.
- Breaking the desktop: icons vanish, right-click/desktop menu stops working, focus stolen,
  or a black desktop left behind after exit or crash.
- Telemetry costing anything when it is switched off.
- Shipping extra DLLs/runtimes (FFmpeg, mpv, WebView, .NET).

## 3. Constraints and environment facts

- **OS:** Windows 11. Dev/test machine is build 10.0.26200 (post-24H2). Windows 11 24H2
  changed the desktop window hierarchy (the WorkerW used for wallpapers became a child of
  Progman instead of a top-level sibling). Must work with the 24H2+ layout; should also
  handle the pre-24H2 layout (detect, don't assume).
- **Language:** Rust (stable; dev machine has 1.97.1). Windows APIs via Microsoft's
  `windows` crate. Keep the dependency list short.
- **Any hardware:** must work on any GPU vendor, any number of GPUs, and machines with no
  usable GPU (falling back to the CPU), on Windows 11. See §5.4.
- **Test hardware** (the dev machine; nothing may be specific to it):
  - Primary: Acer XV272U, 2560×1440 @ 200 Hz, DisplayPort → **NVIDIA GeForce RTX 5060**.
  - Secondary: Acer H226HQL, 1920×1080 @ 60 Hz, HDMI → **the same RTX 5060**. Verified
    by each monitor's parent device. (`Win32_VideoController` wrongly shows the Intel
    UHD 770 at 1080p; don't trust it for this.)
  - Intel UHD Graphics 770 (integrated) and a Parsec Virtual Display Adapter are also
    present, with no monitors attached. Ignore adapters with no attached desktop outputs.
  - So today **both monitors share one GPU**: one playback thread, and if both show the
    same file it is decoded once. The design must still not depend on which GPU drives
    which monitor (§5.3a). Each monitor decodes and presents on the GPU it is attached to,
    and cross-adapter copies must not happen in the normal path.
- **Native only:** Media Foundation (decode, GIF→video encode), Direct3D 11 + DXGI
  (presentation, scaling), WIC (GIF reading), PDH (telemetry counters), Win32 shell
  (tray, notifications).

## 4. Approaches considered

| | Approach | Trade-off | Verdict |
|---|---|---|---|
| **A** | **Own the frame pipeline:** Media Foundation Source Reader with hardware decode → D3D11 textures → per-monitor scale/convert on the GPU → DXGI flip-model swap chain, presenting only when a new video frame is due. | Most code (we write timing + looping), but full control of when frames appear and exact per-frame knowledge for telemetry; shared decode per GPU. | **Chosen** by the user. |
| B | Windows' built-in media engine (`IMFMediaEngine`) rendering into a window. | Less code, but it chooses its own redraw cadence (tends toward refresh rate) and hides per-frame details, so telemetry could only say roughly where cost is. | Rejected: undermines the analyzer and the refresh-rate anti-goal. |
| C | Bundle mpv/FFmpeg. | More formats, but ~30 MB extra, more memory, not native. | Rejected: against the core intent. |

## 5. Design

### 5.1 Process shape

- `livepaper.exe` — the wallpaper. Windows GUI subsystem (no console), per-monitor DPI
  aware v2, single instance (named mutex; a second launch just exits).
- `livepaper-analyze.exe` — offline analyzer CLI. Never runs alongside the wallpaper
  unless the user runs it. Kept separate so the wallpaper binary carries no analysis code.
- Cargo workspace with three crates: `livepaper` (bin), `livepaper-analyze` (bin),
  `livepaper-core` (shared: config types, telemetry record format, MF helpers usable by
  both). Windows-specific code lives in a `platform::windows` module so a Linux backend
  can slot in later.

### 5.2 Threads

- **UI thread:** message-only/hidden window owning the tray icon, menus, and all OS
  notifications (power, session, display changes, Explorer restart). Event-driven only.
- **One playback thread per active GPU** (adapter). It owns that GPU's D3D11 device, the
  decoders for files shown on that GPU, and the swap chains for that GPU's monitors. It
  sleeps on a high-resolution waitable timer until the next frame is due, or on an event
  when paused. There are as many threads as GPUs currently driving monitors (on the test
  machine, one). A machine with no usable GPU gets one WARP thread.
- **Telemetry sampler thread:** exists only while recording is on.

### 5.3 Attaching behind the desktop icons

- Find Progman; send it the undocumented 0x052C message to spawn the wallpaper WorkerW.
- Detect the layout:
  - 24H2+: WorkerW is a child of Progman, below `SHELLDLL_DefView`.
  - Older: WorkerW is a top-level window after the one hosting `SHELLDLL_DefView`.
- Create one child window per monitor inside that WorkerW, positioned at the monitor's
  rectangle in the WorkerW's coordinate space (virtual-desktop coordinates can be
  negative; convert correctly).
- Re-attach when Explorer restarts (`TaskbarCreated` registered message) and when
  monitors change (`WM_DISPLAYCHANGE`, device arrival/removal).
- **Quit from the tray must leave a normal desktop, every time** (user requirement). On
  Quit: stop the playback threads, release decoders and swap chains, destroy our windows,
  and force the desktop to repaint its normal wallpaper. The same path runs on Windows
  sign-out or shutdown (`WM_QUERYENDSESSION` / `WM_ENDSESSION`), and best-effort on panic
  via a panic hook. Quit must never crash or leave a black or frozen frame. This is an
  explicit test case.
- **No watchdog** (user decision). If the process is force-killed, the desktop may stay
  black or frozen until Livepaper starts again. On startup, Livepaper always repaints the
  desktop before attaching, which fixes any leftover state.

### 5.3a Monitors coming and going (user requirement)

The user regularly switches between one monitor (Win+P "PC screen only", or the
secondary turned off) and two (Extend). Livepaper must follow this without a restart:

- Monitors and GPUs are **never hard-coded**. The set of active monitors, and which GPU
  drives each, is re-read on every display change.
- When a monitor disappears, its playback stops and its window is destroyed. If its GPU
  now drives no monitors, that GPU's playback thread exits and releases its device, so
  the idle GPU costs nothing.
- When a monitor comes back, it is matched by its stable id (§5.8) and its saved file and
  fit mode resume automatically.
- **Duplicate mode** (one desktop cloned to both screens): Windows reports one logical
  monitor, so Livepaper plays one wallpaper using that monitor's saved file.
- If a cable moves to another GPU's port, the monitor simply shows up on the new GPU, and
  decoding moves with it.
- Explorer may rebuild its desktop windows on display changes, so the WorkerW is
  re-detected each time (§5.3).
- Display changes are debounced (about 500 ms), because Windows sends several events
  during a single switch.

### 5.4 Decode and present (Approach A)

- **Hardware-agnostic (user requirement).** No vendor, model, or GPU count is assumed or
  special-cased. NVIDIA, AMD, Intel, Qualcomm, multi-GPU and no-GPU machines all go
  through the same code. All decisions come from what the OS reports at runtime: DXGI
  adapters and outputs, D3D11 feature level, and Media Foundation decoder availability.
  The RTX 5060 below is just the test machine.
- **Decode — best available path, tried in order, per (file, GPU):**
  1. **Hardware decode on the monitor's GPU.** `IMFSourceReader` with a DXGI device
     manager bound to that GPU's D3D11 device and hardware transforms enabled, producing
     GPU textures (typically NV12). This is the normal path on any GPU with a hardware
     decoder for the codec.
  2. **Software (CPU) decode.** Used when the GPU has no hardware decoder for this codec
     (e.g. AV1 on an older GPU), or when decoder creation fails. Media Foundation's
     software decoder runs on the CPU, and each frame is uploaded to the GPU, then follows
     the same scale and present path.
  3. **No usable GPU** (Microsoft Basic Display Adapter, broken driver, VM): D3D11 on
     **WARP** (Windows' CPU renderer), plus software decode. Slow but works.
  - Fallbacks are **visible, not silent**. The tray tooltip says e.g. "Monitor 2 — CPU
    decoding (higher CPU use)". A one-time notification suggests re-encoding the file to
    a codec this GPU decodes in hardware (H.264 works on virtually every GPU). Telemetry
    records which path each playback uses, and the analyzer flags CPU-decoded segments.
  - On a software path, decoding at full resolution can be heavy. The decoder is asked
    for output no larger than the biggest monitor showing that file (e.g. a 4K file shown
    only on a 1080p monitor is downscaled during decode where the decoder supports it).
  - Audio stream deselected on every path.
- **Shared decode:** one decoder per (file, GPU). If both monitors show the same file but
  sit on different GPUs, each GPU decodes its own copy. On the user's setup both monitors
  are on the RTX 5060, so the same file on both monitors means one decode, scaled twice
  (1440p and 1080p).
- **Scale + convert:** D3D11 video processor (`ID3D11VideoProcessor`) converts NV12→BGRA
  and scales into the swap chain back buffer in one pass, on the GPU's video-processing
  hardware. If a GPU or driver doesn't offer a video processor for the format (or under
  WARP), a simple pixel-shader pass does the same conversion and scaling. Scaling mode
  per monitor: **Fill** (crop to cover, default) or **Fit**
  (letterbox, black bars).
- **Present:** flip-model swap chain (`DXGI_SWAP_EFFECT_FLIP_DISCARD`), 2 buffers, sized
  to the monitor. Present happens **only when the video's clock reaches the next frame's
  timestamp**. Between frames the thread is asleep. A 30 fps video on the 200 Hz monitor
  produces 30 presents per second, not 200.
- **Timing:** the frame clock is per-decoder and starts from a high-resolution monotonic
  clock. If the thread wakes late, drop late frames rather than catching up in a burst.
- **Looping:** on end of stream, seek to 0. Pre-roll the first frame before the last one
  finishes so the seam doesn't stutter. (The analyzer specifically flags the seam.)
- **Variable frame rate:** honor each sample's timestamp; don't assume constant fps.

### 5.5 Pausing (visibility)

Each monitor pauses independently. When every monitor on a GPU is paused, that GPU's
playback thread blocks on an event: no timer, no decode, no presents. The last frame stays
on screen. Pause triggers, all event-driven:

| Trigger | Mechanism |
|---|---|
| Fullscreen or maximized window covering that monitor | `SetWinEventHook` on foreground change, minimize/restore, and location change of the foreground window. Check whether a non-desktop window covers the monitor's work area. Filter events cheaply. |
| Fullscreen D3D game / presentation mode | `SHQueryUserNotificationState`, checked on the foreground-change events above |
| Present reports occluded | `DXGI_STATUS_OCCLUDED` from Present |
| Session locked or user switched | `WTSRegisterSessionNotification` |
| Display off / sleep | `RegisterPowerSettingNotification(GUID_CONSOLE_DISPLAY_STATE)`, suspend/resume |
| Battery saver on | `GUID_ENERGY_SAVER_STATUS` (falls back to `GUID_POWER_SAVING_STATUS`) |
| User pause | Tray "Pause" |

After a pause longer than 60 s, trim the working set once (`EmptyWorkingSet` on our own
process) to give memory back. (Builder's call: the exact threshold.)

### 5.6 GIF import

- On choosing a GIF, convert it once to an H.264 MP4 using Media Foundation's Sink Writer
  with the hardware encoder. Read frames with WIC, preserving per-frame delays as
  timestamps (MP4 supports variable frame rate) and compositing frame disposal correctly.
  Transparent pixels become black.
- Cache in `%LOCALAPPDATA%\Livepaper\cache\<content-hash>.mp4`. The same GIF is never
  converted twice. The tray shows a "Converting…" balloon while it runs.
- Playback then uses the normal video path. A GIF is never decoded per frame on the CPU
  during playback.

### 5.7 Tray menu

```
Livepaper
├─ Monitor 1 — 2560×1440 (primary)  ▸  Choose file…  |  Fill ● / Fit  |  Clear
├─ Monitor 2 — 1920×1080            ▸  Choose file…  |  Fill ● / Fit  |  Clear
├─ Same file on all monitors…
├─ ─────────
├─ Pause / Resume
├─ Record telemetry  ▸  All monitors  |  Monitor 1 only  |  Monitor 2 only  |  Stop
├─ Open telemetry folder
├─ Start with Windows (checkmark)
└─ Quit
```

- The menu lists **only monitors that are active right now**. With one monitor connected,
  it shows one monitor entry, and "Same file on all monitors" is hidden.
- File picker: `IFileOpenDialog`, filtered to supported extensions.

**Accessibility and reach** (user request):
- The tray menu uses standard Win32 menus, so it works with the keyboard (Win+B to reach
  the tray, arrow keys, Enter), Narrator, and high-contrast themes with no extra code.
  Every item has a plain text label; nothing is icon-only.
- The tray tooltip shows status in words (e.g. "Livepaper — playing on 2 monitors",
  "Livepaper — paused (fullscreen app)").
- The tray icon has light and dark variants that follow the taskbar theme.
- Errors (unsupported file, conversion failed) appear as standard Windows notifications,
  which screen readers announce.
- Reach: a Start menu shortcut is created on first run. Windows 11 hides new tray icons
  in the overflow area and apps can't pin themselves, so a first-run notification tells
  the user how to keep the icon visible. Launching Livepaper again while it runs shows the
  tray menu at the cursor instead of doing nothing.
- "Start with Windows": `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`.
- Left-click on the tray icon toggles Pause/Resume.

### 5.8 Config

`%APPDATA%\Livepaper\config.toml`: per monitor, file path + fit mode; global paused
flag and autostart. Monitors are keyed by a stable identifier (monitor device interface
path), not by index, so the setup survives reboots and reordering. If a configured monitor
is absent, keep its entry and skip it.

### 5.9 Telemetry recording (in the wallpaper)

- **Off by default.** When off, the sampler thread doesn't exist and no counters are open.
- **When on:** a sampler thread wakes every **100 ms** and appends one record per active
  playback (per monitor) to `%LOCALAPPDATA%\Livepaper\telemetry\<YYYYMMDD-HHMMSS>.lptl`.
- **Record contents:**
  - wall-clock time
  - monitor id, GPU (adapter LUID + name), file path + content hash
  - current video timestamp and loop number
  - frames presented / dropped since last sample
  - paused flag
  - **GPU utilization of our own process per engine type** from PDH
    `\GPU Engine(pid_<ourpid>_luid_*_engtype_*)\Utilization Percentage`, summed per
    (adapter, engine type): 3D, VideoDecode, VideoProcessing, Copy
  - our dedicated + shared GPU memory (`\GPU Process Memory(...)`)
  - process CPU % and working set
  - system-wide GPU utilization per adapter, so we can tell when other apps are skewing
    the readings
  - **`dwm.exe` GPU utilization per (adapter, engine type)**, from the same PDH counter
    using dwm's PID. Each of our presents makes the compositor redraw, and Windows counts
    that work against `dwm.exe`, not against us. *(Call made after review: true cost =
    our process + compositor.)* The analyzer reports the two separately and also as a sum.
    It keeps a short baseline of dwm cost from moments when every playback is paused,
    and treats only dwm cost above that baseline as ours.
- **Format:** a header (format version, machine/GPU info, monitor list) followed by
  fixed-size records. Writes are buffered and flushed every second. Defined in
  `livepaper-core` so both binaries share it.
- Recording stops on toggle off, on Quit, or after a cap (default 30 minutes) to bound
  file size.

Note: PDH GPU-engine counters are derived from engine running time and can be coarse at
100 ms. The analyzer compensates by averaging across loops (below). If the builder finds
100 ms too noisy, 250 ms is acceptable. Record the actual interval in the header.

### 5.10 Telemetry analyzer (`livepaper-analyze`)

Usage:
```
livepaper-analyze report <recording.lptl> [--out report.html]
livepaper-analyze compare <before.lptl> <after.lptl> [--out compare.html]
```

**Report:**
1. Read the recording and group samples by (monitor, file).
2. **Profile the video file itself** (offline, no cost to the wallpaper). Read the file
   with a Source Reader *without* decoding to get each frame's compressed size,
   timestamp, and keyframe flag. Also compute a scene-change score by decoding at low
   resolution and diffing successive frames.
3. **Fold across loops.** Map every sample to its video timestamp. Bin the video timeline
   (default 250 ms bins) and compute mean and p95 per engine type across all loops. This
   turns noisy 100 ms readings into a stable cost curve for the video.
4. **Find spikes.** Flag bins where an engine's utilization exceeds the video's median by
   a threshold (default: above p90 *and* at least 1.5× the median). Merge adjacent bins
   into segments.
5. **Attribute likely causes** per segment, from what overlaps it:
   - keyframe(s)
   - bitrate burst (compressed bytes vs. median)
   - scene change
   - loop seam
   - drop in presents (stall)
   - system-wide GPU busy (an external app, not our fault)
6. **Suggest methods** per cause, as text:
   - Keyframe spikes → re-encode with a longer GOP.
   - Bitrate bursts → constrained VBR / lower peak bitrate.
   - Seam → trim the clip so the last frame matches the first, or add a keyframe-aligned
     loop point.
   - High VideoProcessing on a scaled monitor → pre-scale the source to the monitor
     resolution.
   - High fps → reduce to 30 fps.
   - Codec → HEVC/AV1 if the GPU decodes it in hardware.
7. Emit a **single self-contained HTML file** (inline CSS/JS/SVG, no network). It shows:
   a timeline per (monitor, file) with GPU % per engine (mean line + p95 band), compressed
   frame size bars, keyframe ticks, and scene-change markers; a ranked table of spike
   segments (timestamps, peak/mean %, causes, suggestions); and summary numbers (average
   GPU % per engine and per GPU, CPU %, memory, frames presented and dropped).

**Compare:** the same per-video curves for two recordings, overlaid, with per-engine
deltas. This is for checking whether an optimization actually helped. *(Calls made after
review.)* Most optimizations produce a re-encoded file with a new hash, so curves are
paired **by monitor**, not by file. `--pair <monitorA>=<monitorB>` overrides the pairing.
Headline numbers are whole-recording averages (per engine, per GPU, ours + dwm), which
stay valid even if the clip's length or fps changed. Timelines are overlaid in seconds.
When the two durations differ by more than 2%, a second overlay on a 0–100% timeline is
added and labeled as approximate.

**Mixed cost on one GPU** *(call made after review).* GPU counters can't split cost
between two monitors on the same GPU that play *different* files. When that happens, the
analyzer still reports the per-GPU totals, but it marks those per-file curves and spike
segments as "mixed — not attributable". Same file on two monitors of one GPU is fine
(shared decode, same timeline).

This **does** arise on the user's machine, because both monitors are on the RTX 5060. So
the tray's telemetry item becomes a submenu: **Record telemetry ▸ All monitors /
Monitor 1 only / Monitor 2 only**. "Only" pauses the other monitors' playback for the
length of the recording (they keep their last frame), so that GPU's counters measure one
video cleanly. Normal playback resumes when recording stops. The recording header stores
which mode was used.

The analyzer may use more dependencies than the wallpaper (e.g. an HTML templating
crate), since it isn't resident.

## 6. Targets (to measure, not promises)

Measured with the analyzer and Task Manager, on the test machine, with a 1080p30 H.264
clip on both monitors:

- CPU: < 1% average for the whole process while playing; **0% with no wake-ups while
  paused**.
- These targets apply to the hardware-decode path. On CPU decode, the goal is "plays
  smoothly and reports the fallback". The CPU-cost target there is whatever the analyzer
  measures, and it is improved by re-encoding.
- GPU: low single-digit % per GPU while playing, counting **our process + our share of
  dwm.exe**. Presents per second equal the video fps (verified in telemetry).
- Memory: working set < 60 MB while playing; lower after a pause trim.
- Resume from pause: next frame shown within 100 ms.
- Switching between one and two monitors: the correct wallpapers are playing within 2 s,
  with no restart and no black screen.

## 7. Left to the builder

- Exact Win32 call sequence for WorkerW detection, and the safest repaint-on-exit method.
- Swap chain on a child HWND vs. DirectComposition, if child-HWND flip-model shows
  problems behind the icons.
- Synchronization primitives, crate choices (beyond the `windows` crate), error handling
  style.
- Exact scene-change algorithm and thresholds in the analyzer (defaults above are starting
  points).
- Tray icon artwork (a simple generated .ico is fine).
- Testing strategy: unit tests for pure logic (timing, folding, spike detection, config,
  record format); manual verification on the test machine for desktop integration.
