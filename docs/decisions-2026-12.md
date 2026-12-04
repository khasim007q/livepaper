# Livepaper build decisions — December 2026

Decisions the builder made where the plan was silent, ambiguous or wrong, in the order they were made. Each ends with what it costs if it was the wrong call. Then the minor review findings that were deliberately not fixed.

The Task 15 spike-rule ruling was later reversed by the final-review fix (spikes now count at or above the 90th percentile).

## Rulings

- **Task 1:** build failed LNK1104 because the session folder path is too long for MSVC link outputs — cargo target-dir moved to the scratchpad via an untracked .cargo/config.toml — cost if wrong: scratchpad cleanup forces a rebuild only
- **Task 1:** test temp dirs live under %TEMP%\livepaper-test instead of target/test-tmp — target moved to scratchpad; any writable dir works — cost: none
- **Task 4:** livepaper crate gets src/lib.rs (modules) plus main.rs — examples and integration tests must reach platform code; a bin-only crate can't share it — cost: none
- **Task 5:** added core::media::duration_us(path) helper (not in plan) — tests and analyzer both need a file's duration — cost: none; MfRuntime tolerates an existing STA (RPC_E_CHANGED_MODE) since the UI thread is STA for the file dialog
- **Task 6:** Mp4Writer sets MF_TRANSCODE_CONTAINERTYPE=MPEG4 explicitly — the sink writer otherwise infers the container from the extension and fails on the .mp4.part temp name — cost: none
- **Task 7:** Gpu.dxgi_manager is Option — devices without video support (some WARP builds) can't bind one; hardware decode is skipped when absent — cost: none
- **Task 7:** Decoder::size() returns the visible picture size from MF_MT_MINIMUM_DISPLAY_APERTURE/GEOMETRIC_APERTURE — hardware decoders pad surfaces (320x180 → 320x192); presenter crops src rect from (0,0) — cost if wrong: a few rows of padding visible on files with a non-zero aperture offset
- **Task 7:** DecodedFrame keeps its IMFSample alive and CPU frames rotate through 3 upload textures — so the look-ahead frame never overwrites the frame on screen — cost: ~3 frames of VRAM on the CPU path
- **Task 8:** if a video-processor Blt fails at draw time, the presenter switches to the shader path permanently (not only when creation fails) — some drivers create a processor but reject a format — cost: slightly more GPU work on such drivers; decode-only NV12 surfaces are copied into a shader-readable texture for the shader path
- **Task 9:** manual visual check replaced by a structural check (user declined screen access) — example prints Progman's child z-order: SHELLDLL_DefView above WorkerW > Livepaper.Monitor, layout Modern, Present=Shown — cost if wrong: wallpaper could be invisible; the user must eyeball it in Task 18
- **Task 9:** added Presenter::fill(rgba) — the example needs a solid colour without a video — cost: none
- **Task 9:** repaint_wallpaper re-applies the current wallpaper path WITHOUT SPIF_UPDATEINIFILE, plus RedrawWindow(Progman) — avoids rewriting the user's saved wallpaper setting — cost if wrong: slideshow/Spotlight users might see the static current image until the next rotation
- **Task 10:** playback tests start Media Foundation in a clip() helper before writing the fixture — the decoder fixture assumes MF is already running — costs nothing if wrong (test-only)
- **Task 11:** DecodePath moved into ui_model (decoder re-exports it) so ui_model stays platform-free — costs a one-line move back if wrong
- **Task 11:** tooltip when every monitor with a file is paused but for different top reasons → "Livepaper — paused" (spec copy has no case for it) — wording only
- **Task 11:** a file that fails to open is dropped for the session (its monitor shows the normal wallpaper) instead of the thread's black fill; choosing it again retries — if wrong, user sees wallpaper instead of black
- **Task 11:** Record telemetry menu commands are no-ops until Task 14 wires the recorder — none after Task 14
- **Task 11:** keyboard select (NIN_KEYSELECT) opens the menu; left click toggles pause; context menu key / right click open the menu — keyboard users reach Pause via the menu
- **Task 11:** desktop windows exist only for monitors with a file — monitors without one show Explorer's wallpaper untouched
- **Task 11:** manual check automated where possible (release smoke run: attached window, 31 ms CPU/5 s at 30 fps, WM_ENDSESSION quit in 49 ms with windows removed, no crash log); the visual items (menu, GIF, Narrator, second launch) move to the Task 18 user check — cost: a UI defect surfaces later
- **Task 11:** playback loops test measures after a 300 ms warm-up (38..=46 presents in 1.4 s) — it flaked when counting decoder-open time under parallel load — test-only
- **Task 12:** manual check simulated by posting WM_DISPLAYCHANGE bursts and TaskbarCreated to the running release build (one debounced rebuild each, playback continued, clean quit); real Win+P / Explorer restart / sleep-resume move to the Task 18 user check — I won't change the user's display topology or kill Explorer unasked — cost: a real-topology defect surfaces later
- **Task 13:** GUID_ENERGY_SAVER_STATUS defined locally ({550e8400-e29b-41d4-a716-446655440000}) — absent from the windows crate metadata — if the value were wrong, registration falls back to GUID_POWER_SAVING_STATUS only when it fails, so battery saver would silently not pause
- **Task 13:** console disconnect/connect (fast user switching) treated as LOCKED on/off; suspend sets DISPLAY_OFF and resume also triggers the topology rebuild — cost: one extra rebuild per resume
- **Task 13:** added OS-event parsing tests (session/power/suspend) beyond the brief's list — test-only
- **Task 13:** working-set trim timer starts when every monitor with a window has a non-empty pause reason (internal DXGI occlusion not counted) — cost: trim may not fire for occlusion-only pauses
- **Task 13:** live check partially done — visibility_probe example confirmed real maximized Chrome/Claude windows cover monitor 1 and the full-screen NVIDIA Overlay window is ignored; app CPU 0 ms/3 s while covered; the playing→paused→playing transition, Win+L, fullscreen game and Alt+Z checks move to the Task 18 user check (would require minimizing the user's windows) — cost: a resume defect surfaces later
- **Task 14:** Recorder::stop returns the recording's path, and the app shows "Telemetry saved: <file>" (and "Couldn't start recording: <error>") — copy not in the spec — wording only
- **Task 14:** a 60 s timer runs only while recording to notice the 30-minute self-stop and clear isolation pauses — one wake per minute during recordings
- **Task 14:** WARP decode sets FLAG_CPU_DECODE as well as FLAG_WARP (WARP decodes on the CPU too) — analyzer treats WARP samples as CPU-decoded
- **Task 14:** samples are written for monitors present in both the stats table and the header (monitors that appear mid-recording are skipped) — cost: a monitor plugged in during a recording isn't recorded
- **Task 14:** playback test rig (Rig, SERIAL, clip, pump_for) made pub(crate) so the telemetry integration test shares the serial lock — test-only
- **Task 15:** livepaper-analyze gets a lib.rs (modules public, main.rs a thin CLI) — same pattern as the livepaper crate — none
- **Task 15:** spike_found_and_merged uses 20 bins: with the brief's rule (value > p90, nearest rank) a 2-of-16 spike sits at p90 and can't exceed it; 20 bins (a 5 s clip) matches the expected [2.0 s, 2.5 s) segment — cost: spikes covering >10% of a short clip aren't flagged
- **Task 15:** Segment.mean = mean over the segment's bins of the highest spiking engine value — brief left it undefined — display only
- **Task 16:** profile_fixture asserts > 0.25 only at the red→green and green→blue changes; blue→red is a 0.19 luma step under the brief's luma formula, so it asserts > 0.1 there — the formula is the brief's; the fixture's colors make one change small — test-only
- **Task 16:** Stall expects n × 100 ms × fps frames per bin (the recorder's fixed interval), and is skipped without a profile — cost: a recording made at a different interval would misjudge stalls
- **Task 16:** the pre-scale suggestion also requires VideoProcessing > 0 (otherwise 0 ≥ 0 would suggest it whenever sizes differ); codec advice prefers AV1 over HEVC when both decode in hardware — advice wording only
- **Task 16:** VideoProfile/FrameInfo/scene_score are platform-neutral; only profile()/hardware_decoders() are Windows-only — keeps causes.rs portable — none
- **Task 17:** recorder now stamps all monitors of one tick with the same t_ms (was per monitor) — mixed detection and the dwm baseline match samples by exact t_ms — fixes a latent mis-detection; no format change
- **Task 17:** compare pairs each monitor's most-played file (one curve per monitor pair) — cost: a recording that switched files mid-way compares only the dominant file
- **Task 17:** chart colors = validated categorical slots 1–5 (validator: all checks pass light+dark; light contrast WARN relieved by direct end labels + per-engine table); hover crosshair readout inline JS; frame-size bars aggregated to 300 slices (max per slice) — display only
- **Task 17:** added record_sample example (playback + Recorder without the tray) to run the Step 3 end-to-end: 60 s recording → report rendered offline (1.9 % GPU, 0.3 % CPU, 93 MB at 1440p for a 720p30 clip; hover verified in the browser pane) — none
- **Task 18:** §6 measured with record_sample and a playback-only probe, not the tray app — monitor 1 is always covered by the user's maximized windows, so the app (correctly) pauses; I won't rearrange the user's windows — tray app numbers may differ by its ~15 MB UI baseline.
- **Task 18:** single-monitor verification only; two-monitor, Win+P, power, sleep, Explorer restart, sign-out are the user's checks in the doc — the secondary monitor was off and I have no screen access — dual-monitor bugs would surface only in the user's checks.
- **Task 18:** working set 91 MB (target < 60 MB) and CPU-decode ~300 MB recorded as measured misses/findings, not tuned in this task — the plan says record misses; tuning without profiling data is guesswork — the memory target ships missed.
- **Later (memory fix):** the working-set target is now met (15–17 MB while playing at 1080p) with low-latency hardware decoding and a one-time trim 5 s after playback is set up. Low latency is deliberately left off the CPU path because Windows' software decoder then drops the last frames of each loop — cost if wrong: the CPU path keeps its larger memory use.
- **Task 18:** paused-CPU target graded "met for our threads" — Livepaper's own threads used 0 ms over 180 s; one OS/driver pool thread took one 15.6 ms tick — if the user counts any process wake-up, it is a residual miss outside our code.
- **Final:** the 2 s attach-retry timer (when Explorer's desktop window isn't found) is verified by reading only — attach can't be made to fail in a test without faking Explorer — if wrong, the wallpaper stays off after a slow Explorer start until the next display change.
- **Final:** device-removed detection (GetDeviceRemovedReason) is not exercised by a test — D3D11 has no API to force removal — if it misdetects, the old behaviour returns (frozen wallpaper / "can't play" after a driver update).
- **Final:** verified by reading only — the test fixtures can't produce a mid-stream decode error or a non-seekable file — if wrong, such files still freeze silently.
- **Later (frozen picture after a few loops, user report):** not reproduced. The file was a web-player download that has since been deleted. 45 s runs on B-frame, 1080p and fragmented MP4s, plus pause/trim stress, all looped cleanly. Four guards were added instead:
  1. The clock re-anchors when a frame is due more than 5 s ahead or 1 s behind, i.e. a timestamp jump.
  2. The loop length is measured from the first frame's timestamp, not from 0.
  3. A rewind that yields no frame reopens the file instead of freezing on the last frame.
  4. Hide and close events re-check visibility while a window covers a monitor, and cloak events always do.

  The decoder also stops on Media Foundation's error flag rather than retrying. No test fixture can raise that flag, so that path was checked by reading only.
  - Cost if wrong: a genuine hold longer than 5 s in a variable-frame-rate video is cut short.
- **Later (icon):** the tray icon animates only while it changes: a 240 ms play ↔ pause morph, about 8 frames, then no timer. A loop running the whole time would wake the UI thread constantly and break the "no wake-ups while paused" target.
  - Every monitor paused (covered, locked, fullscreen app) counts as paused, so the icon also changes when a window covers the wallpaper.
  - The exe icon is rendered by the same code at build time and linked in as a .res file (MSVC only).
  - Cost if wrong: a user who wants a constantly moving icon gets a still one.
- **Later (CPU decode memory):** CPU decoding fell from 237 MB to 55–61 MB of working set at 1080p (details in `optimization-report-2026-12.md`).
  1. The decoder's worker threads are capped at one per 1080p60 of pixels per second (1–4), from the video's native size and frame rate. The setting takes `VT_I4`, although the documentation says `VT_UI4`.
  2. The CPU decoder outputs NV12, uploaded straight from its buffer, instead of RGB32 through Media Foundation's converter.
  3. `FrameTexture` now says where a frame came from (`Decoder` or `Uploaded`); both are NV12. The hardware probe still rejects frames that weren't GPU-decoded. The BGRA shader is gone.

  - Cost if wrong, colour: the CPU path now assumes BT.709, like the hardware path. An SD file with BT.601 colours is slightly off (report option 5).
  - Cost if wrong, WARP: CPU rises from about 7.3 % to 9–10 % of the machine in exchange for 185 MB less memory (report option 8 reverses it).
  - Cost if wrong, slow CPUs: a very slow CPU decoding 1080p60 on one thread could drop frames.
  - Test files always declare 30 fps, so the native-size thread test uses 4K30 (expects 2 threads; the scaled 720p output alone would give 1).
- **Later (previous wallpapers):** a "Previous wallpapers" window replaces "Choose file…" (design in `superpowers/specs/2026-12-03-previous-wallpapers-design.md`).
  1. One shared history of 12 wallpapers in `config.toml` (`[[recent]]`), newest first, for every monitor. A GIF is listed by its `.gif` and remembers the MP4 it plays as.
  2. The menu item is now "Choose wallpaper…"; "Same file on all monitors…" opens the same window for all monitors. The file picker moved into the window ("Choose another file…").
  3. Tiles loop small preview clips (256×144, 15 fps, 4 s, cached in `cache\previews`), made once on a short-lived thread. Only tiles in view move, from a 66 ms window timer, and only in Previews view while the window isn't minimized. Each preview decodes on one thread.
  4. Built on Windows' list control, so the app now embeds the common controls version 6 manifest (also needed for the modern look).
  5. Closing the window releases its timer, decoders and image lists, then trims the working set once, as after setup.

  - Cost if wrong, shared history: someone who wants a separate list per monitor sees every monitor's wallpapers in each window.
  - Cost if wrong, renamed item: users looking for "Choose file…" find it one click deeper, inside the window.
  - Cost if wrong, previews: while the window is open it uses about 45 MB and 3 % of one core; a fully covered window keeps animating.
- **Final:** the reviewer's "Declined to judge" items all stand — each is either a spec decision (one-window covering rule, acrylic windows, left-click pause, battery saver on AC) or already recorded as a measured result (91 MB working set, 300 MB CPU decode, untested desktop cases left to the user's checks) — cost if wrong: those behaviours ship as described.

## Deferred minor findings (final review)

- work can start after shutdown (apply not guarded by shut_down)
- battery-saver fallback GUID registered only when the new one fails; register both
- console connect clears "locked" while the lock screen is up
- keyboard-opened tray menu appears at the mouse cursor; no & access keys
- render-target and video-processor views recreated every frame
- BT.709 hard-coded; NV12-only HW output (10-bit HEVC may fall to CPU); rotation ignored
- unreadable config (locked / bad UTF-8) is replaced by defaults and saved over
- sha256 of the video runs on the telemetry sampler thread; WARP samples filed under adapter 0
- a wrong-length chunk at the end of a recording is an error, not "truncated"
- occlusion stays forever if RegisterOcclusionStatusEvent fails
- 2 s blocking syncs on the UI thread can stall desktop input
- panic hook repaints before hiding our windows
- covering check has no pixel tolerance (auto-hide taskbar gap)
- playback thread that fails to start leaves blank windows silently
- "Can't play this file … Try an MP4" text also used for a missing file
- monitor id includes the GPU port, so a saved file won't follow a cable moved to another GPU
