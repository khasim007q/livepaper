# Livepaper

A live wallpaper for Windows 11. It plays a video or GIF behind your desktop icons, and costs almost nothing while it does.

## The core idea

Most live wallpaper apps are a browser engine or a media player library running full time on your desktop. Livepaper is built the other way round. What matters most here isn't the feature list but the **resource cost**:

- **Near-zero CPU, minimal GPU, small memory** while playing.
- **No work at all when you can't see it.** When a window covers the wallpaper, a game is fullscreen, the screen is locked or the display is off, decoding and drawing stop completely. There are no timers and no polling; the playback thread sleeps until something changes.
- **Native Windows only.** Media Foundation decodes the video, Direct3D 11 and DXGI draw it, WIC reads GIFs, and WinHTTP handles update checks. There is no FFmpeg, mpv, WebView, .NET, or Visual C++ Redistributable required—the app is a single ~1.5 MB static-CRT exe.
- **Frames at the video's rate, not the monitor's.** A 30 fps video on a 200 Hz monitor is drawn 30 times a second, not 200.
- **Leave the desktop normal.** Quitting, signing out or even a crash leaves your usual wallpaper, never a black or frozen desktop.

Launching Livepaper opens a clean native Manager Window (and closing it keeps your wallpaper running quietly in the system tray). A separate analyzer tool shows which moments of a video make the GPU work hardest, so you can tell how to re-encode it to cost less.

## What it does

- Plays a video (MP4, MOV, MKV, WebM, WMV, AVI, M4V) or GIF as your wallpaper, behind the desktop icons, looping seamlessly without end-of-clip pauses.
- Works across any Intel, AMD, or NVIDIA hardware combination with automatic GPU → CPU → WARP fallback.
- Opens directly into the **Livepaper Manager** window on launch so picking wallpapers and changing settings takes one click (while **Start with Windows** boots quietly in the tray).
- Gives each monitor its own wallpaper, or one wallpaper on all of them, and follows monitor changes (Win+P, display off/on, cable moves) without a restart.
- Pauses each monitor on its own whenever its wallpaper can't be seen, and resumes at once.
- Keeps a list of your previous wallpapers with looping preview tiles so you can switch back with one click.
- Downloads verified updates silently in the background from GitHub Releases and applies them cleanly on restart.
- Records telemetry on request and turns it into an HTML report of where the GPU cost comes from.

## Measured cost

On the test machine (Windows 11, NVIDIA RTX 5060, 2560×1440 @ 200 Hz), playing a 1080p30 H.264 clip:

| | Result |
|---|---|
| CPU while playing | 0.2 % of the machine |
| GPU while playing | 2.8 % (Livepaper 2.3 %, plus 0.5 % for the Windows compositor drawing our frames) |
| Frames drawn | 30 per second on the 200 Hz monitor, none dropped in 5 minutes |
| Memory while playing | 15–17 MB |
| Memory while paused | 1–4 MB |
| CPU while paused | 0 ms for Livepaper's own threads |
| Quitting | Back to the normal wallpaper in 32–66 ms |

The full measurements are in [docs/verification-2026-12.md](docs/verification-2026-12.md) and [docs/optimization-report-2026-12.md](docs/optimization-report-2026-12.md).

## Install

### Windows installer (recommended)

Download `Livepaper-Setup-<version>.exe` from the [GitHub Releases](https://github.com/khasim007q/livepaper/releases) page and run it.

- Installs for the current user to `%LOCALAPPDATA%\Programs\Livepaper` (no administrator prompt).
- No Visual C++ Redistributable or other runtime is needed.
- Creates Start Menu and optional Desktop shortcuts, optionally enables **Start with Windows**, and registers in Windows **Installed Apps** for clean removal.
- Checks GitHub Releases automatically for updates and applies them silently on restart (can be turned off in Settings).

A portable zip (`Livepaper-<version>-windows-x64.zip`) with `livepaper.exe` and `livepaper-analyze.exe` is also attached to each release. Automatic updates are enabled by default and upgrade via the standard installer (or can be turned off in Settings).

### Build from source

You need Windows 11, Rust 1.87 or newer and the MSVC build tools. In the project folder, run:

```powershell
.\install.ps1
```

This builds `livepaper.exe`, installs it to `%LOCALAPPDATA%\Programs\Livepaper` (no admin rights needed), creates a desktop shortcut, asks whether to start with Windows, and starts Livepaper.

- `.\install.ps1 -Startup Enable` or `-Startup Disable` skips the question.
- `.\install.ps1 -NoBuild` installs the exe already in `target\release`.
- `.\install.ps1 -NoLaunch` doesn't start Livepaper at the end.
- `.\install.ps1 -Uninstall` removes Livepaper and keeps your settings.

Windows 11 puts new tray icons in the overflow area (˄). Drag the icon onto the taskbar to keep it visible.

## Using it

### Manager window

Click the **Livepaper** desktop or Start Menu shortcut (or left-click the tray icon) to open the **Livepaper Manager** window. Launching Livepaper while it is already running brings the window straight to the front instead of starting a second copy.

- **Wallpapers tab:**
  - Pick which monitor to configure from the dropdown (or **All monitors** when two or more displays are connected).
  - Switch between **Fill** (crops to cover the screen), **Fit** (shows the entire video with letterboxing), or **Clear** (restores Windows' normal wallpaper).
  - Click **Choose another file…** to pick any video or GIF, or click any of your last 12 wallpapers in **Previews** (looping tiles with `▶ Playing` and `GIF` badges) or **List** view (Name, Type, Size, Last used).
  - Right-click any history item for **Remove from this list** or **Show in folder** (`Delete` removes, `Enter` plays, `Esc` closes the window).
- **Pause / Resume:** Always one click away in the top-right header.
- **Closing vs. Quitting:** Closing the window (`×` or `Esc`) frees preview memory and keeps your wallpaper playing quietly in the system tray. Use **Quit Livepaper** (in Settings or the tray menu) to exit completely and restore your normal wallpaper.

Preview clips are small (256×144, 15 fps, 4 s) and made once in the background. Only tiles on screen move, and animation stops immediately when minimized or switched to Settings. After you close the window, memory and CPU return to playback baseline (~15 MB).

### Settings

Open the **Settings** tab inside the Manager window to control everything in one place:

| Setting | What it does |
|---|---|
| **Start with Windows (minimized to tray)** | Launches `livepaper.exe --background` at sign-in so your wallpaper starts silently without popping up a window. |
| **Automatically download updates in the background** | Checks GitHub Releases once a day over TLS 1.2/1.3 (skipped on Battery Saver), verifies the SHA-256 checksum, and stages the update silently. Apply anytime via **Restart to update**, or let it apply automatically on next startup. |
| **Check for updates** | Runs an immediate update check and shows version/update status (`Up to date` or `Update ready`). |
| **Telemetry & Hardware** | Choose a monitor scope (`All monitors` or `Monitor N only`), start/stop a `.lptl` telemetry recording, open the telemetry folder, and inspect active monitors, refresh rates, GPU adapters, and live decode paths (`Hardware`, `CPU`, or `WARP`). |
| **Quit Livepaper** | Stops playback cleanly, removes the tray icon, and restores Windows' desktop wallpaper. |

### System tray menu

Right-click the tray icon at any time for quick access to the same controls:

```
Open Livepaper
─────────────────────────────────
Monitor 1 — 2560×1440 (primary)  ▸  Choose wallpaper…  |  Fill / Fit  |  Clear
Monitor 2 — 1920×1080            ▸  Choose wallpaper…  |  Fill / Fit  |  Clear
Same file on all monitors…
─────────────────────────────────
Pause / Resume
Record telemetry                 ▸  All monitors  |  Monitor 1 only  |  Monitor 2 only  |  Stop
Open telemetry folder
Start with Windows
Check for updates / Restart to update
─────────────────────────────────
Quit
```

- The tooltip reports live state in plain words, such as `"Livepaper — playing on 2 monitors"` or `"Livepaper — paused (fullscreen app)"`.

### GIFs

A GIF is converted once to an H.264 MP4 with Windows' own encoder, keeping each frame's timing, and played like any video. Converted files are cached, so the same GIF is never converted twice. Transparent pixels become black.

## Features

### Playback

- **Decoding falls back when it has to.** It uses the GPU's hardware decoder when it can, the CPU when the GPU can't decode that format, and WARP (Windows' software renderer) when there is no usable GPU. Nothing is specific to one GPU maker, model or GPU count. A fallback is never silent: the tooltip says, for example, "Monitor 2 — CPU decoding (higher CPU use)", and a one-time notification suggests re-encoding.
- **One decode per file per GPU.** The same file on two monitors attached to one GPU is decoded once and scaled twice.
- **Scaling and colour conversion run on the GPU's video hardware**, in one pass. If the driver doesn't offer that, a small shader does the same job.
- **Frame timing follows each frame's timestamp**, so variable frame rate videos play correctly. Late frames are dropped rather than played in a burst.
- **Seamless loops.** The loop length is measured from the first frame, so files that don't start at 0 don't pause at the seam.
- **Audio is never decoded.**

### Desktop integration

- Draws behind the icons in both Windows 11 desktop layouts (24H2 and newer, and the older one). It detects which one is in use instead of assuming.
- Re-attaches when Explorer restarts, and retries every 2 s if Explorer's desktop isn't ready yet.
- Rebuilds only when monitors or the desktop really change. Plugging in a USB device or headset doesn't restart the videos.
- Bursts of display-change events are handled once, after 500 ms.
- Monitors are remembered by a stable ID, not their order, so each one gets its wallpaper back after a reboot or a Win+P switch.
- Repaints the normal wallpaper on quit, sign-out and shutdown, on a crash (where possible) and at startup, so a killed process can't leave the desktop broken.

### Pausing

Each monitor pauses on its own, and every trigger is an event from Windows, not a timer:

| Pauses when | How it's detected |
|---|---|
| A maximized or fullscreen window covers that monitor | Window events from Windows |
| A fullscreen game or presentation is running | Windows' notification state |
| Windows reports the window as hidden | DXGI occlusion status |
| The session is locked or switched | Session notifications |
| The display is off, or the PC sleeps | Power notifications |
| Battery saver is on | Power notifications |
| You pause from the tray | Left-click or the menu |

When every monitor on a GPU is paused, that GPU's playback thread blocks completely, and after 60 s paused Livepaper gives its memory back to Windows.

### Tray

- The icon is a sheet of paper with a play mark, drawn in code so it's sharp at every size. It changes into a pause mark (and back) in 240 ms when every wallpaper pauses, and it isn't animated at any other time.
- The menus are standard Windows menus, so they work with the keyboard (Win+B, the arrow keys, Enter), Narrator and high-contrast themes.
- Errors appear as standard Windows notifications, which screen readers announce.
- A Start menu shortcut is created on first run. **Start with Windows** uses the usual `HKCU\...\Run` entry.

### Telemetry and the analyzer

Recording is off by default, and while it's off it costs nothing: no thread and no open counters. When it's on, Livepaper samples every 100 ms per monitor:

- its own GPU use per engine (3D, video decode, video processing, copy)
- the compositor's (`dwm.exe`) GPU use per engine
- GPU memory, CPU and working set
- frames drawn and dropped
- the video position and loop number
- which decode path is in use

Recordings stop when you choose Stop or Quit, or after 30 minutes.

"Monitor N only" pauses the other monitors while recording, so a GPU shared by two monitors measures one video cleanly.

`livepaper-analyze` turns a recording into a single self-contained HTML file:

```powershell
livepaper-analyze report <recording.lptl> [--out report.html]
```

```powershell
livepaper-analyze compare <before.lptl> <after.lptl> [--out compare.html] [--pair N=M]
```

- **report:**
  - Folds the samples across loops into a stable cost curve over the video's timeline.
  - Finds spikes and names their likely causes: keyframes, bitrate bursts, scene changes, the loop seam, stalls, or another app using the GPU.
  - Suggests fixes, such as a longer keyframe interval, a capped bitrate, trimming the seam, pre-scaling to the monitor's size, 30 fps, or a codec your GPU decodes in hardware.
- **compare:** overlays two recordings, for example before and after a re-encode, with the change per engine.

## Fixes along the way

**Playback**
- **End-of-loop stalls on MP4s with audio/edit-list padding:**
  - final-frame tail durations are clamped against observed frame spacing so long audio tails never freeze the last frame
  - loop wraps re-anchor cleanly even when rewinding returns a shifted first timestamp
  - resuming from pause re-anchors stale holds (> 250 ms) so playback resumes immediately
- **Frozen pictures after a few loops:**
  - the frame clock re-anchors on timestamp jumps
  - a rewind that yields no frame reopens the file
  - the decoder stops on Media Foundation's error flag instead of retrying forever
  - visibility is checked again on cloak, hide and close events
- **Device loss:** after a driver update or GPU reset, the device is recreated with every monitor's file, fit and pause state.
- **Decode errors:** errors in the middle of a video are reported instead of freezing silently. Files that can't seek are reopened at the end of each loop.
- **Single-frame videos** are drawn again after a fit change, a monitor change, a resume or an occlusion.

**Desktop and events**
- **Device plug-ins** (USB, headsets) no longer restart every video.
- **The wallpaper no longer disappears** when Explorer rebuilds its desktop or starts slowly.
- **Windows events are no longer lost while the app is busy.** One case was the display-on event during resume, which left every monitor paused.

**Performance**
- **Memory while playing:** from 91 MB to 15–17 MB, with low-latency hardware decoding and a one-time memory trim 5 s after playback starts.
- **Memory with CPU decoding:** from 237 MB to 55–61 MB. Decoder threads are capped to suit the video's size and frame rate, frames stay in the decoder's NV12 format, and they're uploaded straight from the decoder's buffer.

**Analyzer**
- Spikes in clips shorter than 2.5 s are now found.

- **Universal PC distribution & updates:**
  - statically linked MSVC CRT (`+crt-static`) with automated PE import checks so no VC++ Redistributable is required
  - WinHTTP TLS 1.2/1.3 stage-and-apply updater with transient retries, Content-Length truncation verification, BCrypt SHA-256 verification, and 1-attempt loop-breaker protection
  - independent Energy Saver (Windows 11 24H2+) and legacy Battery Saver tracking, plus 2 px auto-hide taskbar covering tolerance

**Manager window**
- Windows' modern list control is now embedded, which view switching and the current look need.
- List columns had no proper widths, and dark-mode column headings were dark on dark.
- The selection jumped to the wrong item after a refresh.
- A click no longer rebuilds the list while Windows is still handling that click.
- Each preview decodes on one thread, which took the open window from 80 MB and 104 threads to 45 MB and 25.

## Project layout

```
crates/
  livepaper/          the tray app (livepaper.exe)
    src/app.rs          app state and event handling
    src/ui_model.rs     menu and tooltip text (no Windows calls)
    src/platform/windows/
      desktop.rs          attaching behind the icons
      monitors.rs         monitor and GPU discovery
      gpu.rs, decoder.rs, presenter.rs, playback.rs   the video pipeline
      visibility.rs, events.rs                         pausing and OS events
      tray.rs, history_window.rs, preview.rs           the Manager UI & tray
      updater.rs          native WinHTTP stage-and-apply auto-updater
      telemetry.rs        the recorder
    examples/           record_sample, attach_color, list_monitors, visibility_probe
  livepaper-core/     shared code: config, history, paths, frame clock, fit maths,
                      the telemetry format, update verification, Media Foundation helpers, the icon
  livepaper-analyze/  the analyzer (livepaper-analyze.exe)
docs/                 design, plans, build decisions, verification, optimization report
installer/            Inno Setup per-user Windows installer (livepaper.iss)
scripts/              PE import checker (check-pe-imports.ps1) & Windows E2E suite (e2e-windows.ps1)
.github/workflows/    CI pipeline (ci.yml) & automated Windows release pipeline (release.yml)
install.ps1           build and install for the current user
```

Platform code lives in `platform::windows`, so a Linux version could be added later.

## Files it uses

| What | Where |
|---|---|
| Settings and wallpaper history | `%APPDATA%\Livepaper\config.toml` |
| Converted GIFs and preview clips | `%LOCALAPPDATA%\Livepaper\cache` |
| Staged auto-updates | `%LOCALAPPDATA%\Livepaper\updates` |
| Telemetry recordings | `%LOCALAPPDATA%\Livepaper\telemetry` |

## Development

```powershell
cargo test --workspace
```

```powershell
cargo build --workspace --release
```

There are 248 unit & integration tests plus an 8-scenario sandboxed Windows E2E suite (`scripts\e2e-windows.ps1`):
- pure logic: timing, loop-seam clamping, fit maths, config lock protection, history, menu text, update parsing/checksum/loop-breaker safety, pixel-art icon rendering, the telemetry format, and the analyzer's folding and spike detection
- real Windows APIs: hardware/software/WARP decoding, presenting, WinHTTP TLS configuration, the Manager window, and freeing threads and memory on close

Test videos are generated by the tests themselves, so the repo has no binary test files.

Useful switches:

- `LIVEPAPER_FORCE=software`, `warp` or `shader` forces a fallback path, for testing.
- To play a clip and record telemetry without the tray app:
  ```powershell
  cargo run -p livepaper --release --example record_sample -- <video|make-clip> [seconds]
  ```
  `make-clip` writes a 1080p30 test clip first.

## Limits

- Windows 11 only for now.
- No audio, no web or interactive wallpapers, and no playlists or scheduling.
- GIF transparency becomes black.
- Colours assume BT.709; 10-bit HEVC may fall back to CPU decoding.
- The build decisions and known minor issues are listed in [docs/decisions-2026-12.md](docs/decisions-2026-12.md).

## Disclaimer

This project was designed, implemented, and tested with the help of AI coding assistants. While it is backed by an automated test suite, hardware-fallback checks, and sandboxed end-to-end verification, it is provided **as-is** with no warranty under the [MIT License](LICENSE).

## License

MIT. See [LICENSE](LICENSE).
