# Livepaper verification — December 2026

Test machine: Windows 11 Pro (build 26300), NVIDIA GeForce RTX 5060, Intel UHD 770 (no outputs).
Main monitor Acer XV272U 2560×1440 @ 200 Hz (DisplayPort, RTX 5060). The secondary Acer
H226HQL (1920×1080 @ 60 Hz, HDMI, RTX 5060) was **off** during these runs, so every
measurement below is single-monitor.

Legend: **Measured** = done and read by the builder on this machine. **Your check** = needs
hands on the machine (display switching, sleep, sign-out, a fullscreen game, the tray UI);
the steps are written so you can do them in a few minutes each.

## 1. Build and tests

**Measured.** `cargo test --workspace`: 185 passed, 0 failed (livepaper 106, livepaper-analyze
32, livepaper-core 47), after the Previous wallpapers window (151 after the CPU-decode memory fix).
`cargo build --workspace --release`: clean.
`livepaper.exe` is 1,181 KB (1,054 KB before the Previous wallpapers window; 739 KB before the
embedded icons, of which the 256 px image alone is 256 KB)
and `livepaper-analyze.exe` is 409 KB.

## 2. §6 targets (1080p30 H.264 clip, hardware decode)

Clip: 1920×1080, 30 fps, H.264 at 8 Mbps, 10 s loop. It has a detailed scrolling pattern and
a hard cut every 3 s, written by `record_sample make-clip`. It played on Monitor 1 (1440p
@ 200 Hz) behind the icons.

Two tools were used, because the tray app pauses whenever a maximized window covers the
monitor, and on this machine one always did:

- **5-minute telemetry recording:** `record_sample` (the same playback code, without the
  visibility pausing, plus the telemetry recorder). It was analyzed with
  `livepaper-analyze report`.
- **Memory and CPU without the recorder:** a playback-only build of the same code, sampled
  externally once a second for 20 s.

| Target (§6) | Measured | Result |
|---|---|---|
| CPU < 1 % of the machine while playing | 0.24 % (953 ms of CPU in 20 s; 4.8 % of one core). The telemetry run shows 0.2 %. | **Met** |
| Frames shown per second = video fps | 30.0 per second on the 200 Hz monitor, 0 dropped in 5 minutes (2,999 samples) | **Met** |
| GPU in low single digits (ours + our share of dwm) | 2.8 % total: Livepaper process 2.3 % (Video Decode 1.6 %, 3D 0.7 %), compositor 0.5 % | **Met** |
| Working set < 60 MB while playing | **15–17 MB** total working set, 7–9 MB private (Task Manager's Memory column), sampled every 15 s for 2 minutes after the fix below. Before it: 91 MB. | **Met** (after the fix) |
| Lower after a pause trim | 76–87 MB right after pausing, **1 MB** after the 60 s trim | **Met** |
| 0 % CPU with no wake-ups while paused | Tray app, paused: 16 ms of CPU in 60 s, and 16 ms in each later 60 s. All Livepaper threads (UI and playback) used 0 ms. Over 180 s, one unnamed pool thread (OS or driver) used one 15.6 ms scheduler tick. Covered by a maximized window: 0 ms in 30 s. | **Met for our threads**; residual OS/driver tick noted |
| Resume within 100 ms | Not measured with a timer. | Your check 4/6 (by eye) |
| One ↔ two monitors within 2 s | Not measured: the secondary monitor was off. | Your checks 9–10 |

**Memory fix (after the first measurement).** A stage-by-stage probe showed where the 91 MB
went:

| Stage | Working set added |
|---|---|
| Creating the GPU device | about 34 MB, mostly shared NVIDIA driver DLL pages |
| Opening the hardware decoder | about 28 MB |
| The first second of playback | about 25 MB |

Nearly all of it was touched once during setup and never again. Windows only reclaims those
pages under memory pressure, so they stayed counted. Two changes:

1. **Low-latency hardware decoding** (`MF_LOW_LATENCY`). The decoder queues fewer frames, so
   the steady state drops from 94 MB to 79 MB before any trim. B-frame content still decodes
   in display order (test `b_frames_decode_in_display_order`).
   - Low-latency mode is **not** used on the CPU path. There, Windows' software decoder
     loses the last frames of each loop in that mode.
2. **One working-set trim, 5 s after playback is set up** (start, file change, display
   change). Afterwards only the pages playback actually uses come back: 15–17 MB.
   - Playback stays at 30 frames/s, 0 dropped in 2 minutes.
   - CPU use is unchanged within noise: 1.8 s vs 1.5 s of CPU per 100 s.

The real tray app, measured covered and paused, now holds 3–4 MB; before the fix it held
84–87 MB. The playing numbers come from a probe running the same playback thread, because a
maximized window always covers monitor 1 here, so the tray app pauses. Please confirm in
Task Manager with the desktop visible (your check 2).

The analyzer found one spike, at 0.00–0.25 s: Video Decode at 3.0 %, from the keyframe,
a bitrate burst and the loop seam. The three hard cuts are marked as scene changes, but
none of them raised GPU use above the spike threshold.

## 3. Fallbacks (any GPU / any CPU)

**Measured.** Each run used the same 1080p30 clip for 15 s through `record_sample`, with
`LIVEPAPER_FORCE` set. The telemetry flags were counted in each recording.

| Path | Frames/s | Dropped | CPU (machine) | GPU (ours + dwm) | Working set | Flags in telemetry |
|---|---|---|---|---|---|---|
| Hardware decode (default) | 30.0 | 0 | 0.2 % | 2.8 % | 91 MB* | none (correct) |
| `shader`: video processor replaced by the pixel-shader fallback | 29.9 | 0 | 0.1 % | 2.4 % | 98 MB | none (correct: still hardware decode) |
| `software`: CPU decode, GPU presents | 29.9 | 1 | 1.7 % | 3.6 % | **306 MB** | CPU decode in 149/149 samples |
| `warp`: CPU decode and CPU rendering (no usable GPU) | 29.9 | 6 | 6.9 % | 0 % | **302 MB** | CPU decode + WARP in 149/149 samples |

\* Without the recorder. The other rows include it, which adds about 8 MB. All rows were
measured before the memory fix in section 2. After it, the hardware path settles at 15–17 MB.
For the CPU paths after their own fix, see below.

All three fallbacks play smoothly and report themselves. The CPU-decoding tooltip line and the
one-time notification follow the recorded flags; those are covered by unit tests and are
your check 1 on screen.

**Finding, now fixed:** CPU decode used about 237 MB of working set (370 MB private).

**Measured after the fix**, with a playback probe (no recorder), 40 s runs, the same 1080p30 clip:

| Path | Working set | CPU (machine) |
|---|---|---|
| `software` | 237 MB → **55–61 MB** | 2.9–3.2 % → 0.9–2.0 % |
| `warp` | 263–265 MB → **79–80 MB** | 7.3 % → 9–10 % (the trade is explained in the report) |

The memory went to three places, and each was dealt with:
- Windows' software H.264 decoder ran one worker thread per CPU thread (20 here), each with
  its own frame buffers. The threads are now capped by the video's size and frame rate.
- An RGB32 conversion stage. The CPU decoder now outputs NV12.
- A scratch copy of every frame. Frames are now uploaded straight from the decoder's buffer.

Details and the remaining options are in `optimization-report-2026-12.md`.

## 4. Desktop safety matrix

The builder's runs used the release `livepaper.exe` with a separate test config (its own
`APPDATA`/`LOCALAPPDATA`, so your settings were not touched). Quit used the same Windows
shutdown message that sign-out sends. "Windows" means Livepaper's wallpaper windows behind
the icons, counted across the whole desktop.

| Case | Result | |
|---|---|---|
| Quit (shutdown message) while playing | Exits in 55–66 ms; 0 windows left; no crash.log | **Measured** |
| Quit while paused | Exits in 32–60 ms; 0 windows left | **Measured** |
| `taskkill /f` while playing, then relaunch | 1 window before; 0 after the kill (Windows removes them with the process); relaunch has 1 window; it repaints the wallpaper on startup; clean quit | **Measured** (whether a stale frame was visible between kill and relaunch needs eyes) |
| Corrupt `.mp4` configured | App stays up, 0 windows (monitor left as normal wallpaper), clean quit, no crash.log | **Measured** |
| Configured file deleted, app restarted | Same: stays up, 0 windows, clean quit, no crash.log | **Measured** |
| Topology burst (simulated display changes) | One rebuild per burst (500 ms debounce) | **Measured** earlier (Task 12) |
| Quit from the tray menu | | Your check 13 |
| Sign out | | Your check 14 |
| Restart Explorer while playing | | Your check 11 |
| Win+P single ↔ extend ↔ duplicate | | Your check 9 |
| Monitor 2 power off/on | | Your check 10 |
| Sleep / resume | | Your check 12 |
| Lock / unlock | | Your check 8 |

**Not covered by the builder's runs:** two monitors, and anything that needs the screen
watched. The builder had no screen access, so nothing was checked by eye.

## 5. Your checks

These need you at the machine. Install with `.\install.ps1` in the project folder. It builds
the exe, installs it to `%LOCALAPPDATA%\Programs\Livepaper`, creates a desktop shortcut, asks
whether to start with Windows, and starts Livepaper. `.\install.ps1 -Uninstall` removes it
and keeps your settings. For each check, the expected result is in bold. If one fails, note
what you saw.

1. **Tray and menu.** Hover the tray icon (it may be in the overflow ˄ area). Right-click it.
   **The menu lists only the monitors that are on, "Same file on all monitors…" appears only
   with two monitors, and Win+B → arrow keys → Enter (or the Menu key) opens and operates it.
   Narrator reads every item.**
2. **Choose a video** for Monitor 1 (Choose wallpaper… → Choose another file…). **It plays
   behind the desktop icons.** Switch Fill/Fit.
   **The change shows immediately.** Press Win+D so the desktop is visible, wait 10 s, and
   look at Livepaper in Task Manager (Details tab or Processes): **Memory under 60 MB**
   (expected about 10–20 MB for a 1080p video).
3. **Choose a GIF.** **A "Converting GIF to video…" notification appears, then it plays.**
4. **Left-click the icon.** **Playback pauses; left-click again resumes.** The tooltip says
   "Livepaper — paused" / "playing on 1 monitor", and **the play mark on the icon morphs
   into a pause mark (and back) in about a quarter of a second.** Maximizing a window over
   the wallpaper does the same.
5. **Second launch.** Start `livepaper.exe` again while it runs. **The tray menu opens at the
   cursor; no second icon appears.**
6. **Covered = paused.** With a video playing, maximize a window on that monitor.
   **Task Manager shows Livepaper at 0 % CPU; restoring the window resumes playback at once.**
   Minimize everything (Win+D): **it plays.**
7. **Fullscreen game or video** on that monitor: **paused**. **NVIDIA overlay (Alt+Z): still playing.**
8. **Win+L**, then unlock: **paused while locked, plays after unlocking.**
9. **Two monitors.** Turn on the secondary monitor and set a different video on Monitor 2.
   Win+P → *PC screen only*: **within 2 s Monitor 1 keeps playing and the menu shows one
   monitor.** Win+P → *Extend*: **Monitor 2 resumes its own video within 2 s.**
   Win+P → *Duplicate*: **one wallpaper.** No black areas at any point.
10. **Monitor 2 power off/on** (button on the monitor): **same as 9.**
11. **Restart Explorer** (Task Manager → Windows Explorer → Restart): **the icon comes back
    and the wallpaper plays again within a couple of seconds.**
12. **Sleep, then wake:** **plays.**
13. **Quit** from the tray: **normal wallpaper, no black, and the process is gone in Task Manager.**
14. **Sign out and back in** with Livepaper running: **normal desktop; no error.**
15. **Record telemetry ▸ Monitor 1 only** (with two monitors): **Monitor 2 freezes on its last
    frame while recording and resumes after Stop**; a "Telemetry saved" notification names the
    file; `livepaper-analyze report <file>` writes an HTML report next to it.
16. **Choose wallpaper…** (in a monitor's submenu). **The "Previous wallpapers for Monitor N"
    window opens on that monitor, listing the wallpapers chosen before, newest first.**
17. **Previews and List.** **The tiles move (about 15 frames a second) and the current one says
    "▶ Playing"; GIFs say "GIF".** Click List: **a table with a still picture, Name, Type, Size
    and Last used.** Close and reopen: **it opens in the view you left it in.**
18. **Click a wallpaper** (or select it and press Enter). **It plays at once, "▶ Playing" moves
    to it, and the window stays open.** Right-click: **Remove from this list / Show in folder
    work.** Delete removes the selected one; Esc closes the window.
19. **Narrator** (Win+Ctrl+Enter) with the window open: **Tab moves Previews/List → Choose
    another file… → the list, and the arrow keys read each wallpaper's name.**
20. **After closing the window**, wait 10 s: **Task Manager shows Livepaper back at its idle
    memory (a few MB) and 0 % CPU.**

## 6. Previous wallpapers window

**Measured** (release build, window opened off-screen in a test process with 12 previews, 6 of
them in view and moving; the test process itself idles at 0.2 MB and 10 threads):

| | Working set | Threads | CPU |
|---|---|---|---|
| Before opening | 0.2 MB | 10 | — |
| Open, tiles moving | 45 MB | 25 | about 3 % of one core |
| 10 s after closing (after the one-off trim) | 0.2 MB | 10 | 0 |

- Before each preview reader was held to one decoder thread, the open window used 80 MB and
  104 threads (Media Foundation gave every tile one decoder thread per core).
- **Installed app, window never opened:** 3.4 MB and 28 threads 20 s after start, against
  3.3 MB and 28 threads for the previous build. The upgrade seeded the history with the two
  monitors' current files; no preview is made until the window opens or a file is chosen.
- The window was also rendered to an image in both views (dark theme) and checked by eye:
  tiles, badges, labels, column widths and heading colours.
