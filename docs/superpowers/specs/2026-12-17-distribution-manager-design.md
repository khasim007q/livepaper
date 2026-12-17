# Livepaper v0.2.0 — Shareable Distribution, Main Manager Window & Auto-Updates Design

Date: 2026-12-17
Status: Approved

## Intent & Goals

Livepaper v0.1.0 proved the core engine on Windows 11 (~1.2 MB exe, ~15 MB RAM, 0.2% CPU, 0 ms paused CPU). To share Livepaper reliably with friends across arbitrary Windows PCs (Intel/AMD CPUs, Intel/AMD/NVIDIA GPUs, hybrid laptops, single or multi-monitor setups):

1. **Universal hardware portability & zero runtime errors**
   - Statically link the MSVC CRT (`+crt-static`) so friends never hit missing `VCRUNTIME140.dll` errors.
   - Verify zero vendor-specific assumptions and test all fallback paths (Hardware GPU, CPU software decode, HLSL shader presenter, WARP software renderer).
   - Fix deferred reliability edge cases (shutdown guard, both battery-saver GUIDs, missing-file notification copy, config I/O lock protection, console-connect vs lock-screen state, auto-hide taskbar covering tolerance, embedded `VS_VERSION_INFO`).

2. **Friend-friendly Main Manager Window & Startup Behavior**
   - Launching Livepaper via Desktop/Start Menu shortcut opens the **Main Manager Window** immediately (both on fresh start and when Livepaper is already running in the background).
   - Windows system startup (`Start with Windows`) runs `"livepaper.exe" --background`, starting quietly in the tray without interrupting login.
   - Closing the window (`X` or `Esc`) hides/destroys the window and frees preview resources while playback continues in the tray; **Quit** exits cleanly and restores Explorer's wallpaper.
   - Expose all tray capabilities + Settings directly inside the native Win32 window (monitor selector, Fill/Fit/Clear, Pause/Resume, Previews/List wallpaper chooser, Start with Windows, Auto-updates, Telemetry controls, hardware/decoder status, Quit).

3. **Stage-and-Apply Silent Auto-Updates**
   - Check GitHub Releases (`khasim007q/livepaper`) over native Windows `WinHTTP` at most once per 24h (skipping when on Battery Saver or when automatic updates are disabled).
   - Download `Livepaper-Setup-<ver>.exe` and `SHA256SUMS.txt` into `%LOCALAPPDATA%\Livepaper\updates\`, verify SHA-256 via Windows BCrypt, and stage `staged.json`.
   - Show a quiet in-window `"Update vX.Y.Z ready — Restart to update"` banner when the window is open.
   - Otherwise apply silently on next startup using Inno Setup `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART`, with a strict 1-attempt loop-breaker so a broken update can never boot-loop the app.

4. **Standard Per-User Windows Installer & Automated GitHub Releases**
   - Per-user Inno Setup installer (`installer/livepaper.iss`, `PrivilegesRequired=lowest`, zero UAC admin prompt) installing to `%LOCALAPPDATA%\Programs\Livepaper`.
   - Registers in Windows Installed Apps (Add/Remove Programs), creates Start Menu and Desktop shortcuts, configures optional `"Start with Windows"`, and gracefully closes any running instance via `WM_QUERYENDSESSION`/`WM_ENDSESSION` before upgrading or uninstalling.
   - Automated `.github/workflows/release.yml` on `v*.*.*` tags: runs full tests, builds static-CRT release binaries, verifies PE imports, compiles the Inno Setup installer and portable zip, generates `SHA256SUMS.txt`, and publishes the GitHub Release.

## Approaches Considered

- **UI:** Expanded native Win32 Common Controls v6 window (chosen) vs WebView2 / Rust GUI framework. Native Win32 keeps the binary ~1.5 MB, RAM near-zero when closed, zero WebView2 dependency, and crisp Windows dark/light theming.
- **Installer:** Per-user Inno Setup `.exe` (chosen) vs WiX `.msi`. Inno Setup handles graceful running-app shutdown, silent auto-update handoff, and per-user no-UAC install cleanly with minimal complexity.
- **Updater:** Native Windows `WinHTTP` + existing BCrypt SHA-256 (chosen) vs `reqwest`/`rustls`. Zero extra TLS/HTTP binary bloat, uses system proxy/TLS settings, and avoids `Zone.Identifier` SmartScreen prompts on background updates.

## Non-Goals

- Windows 10 official support guarantee (though Legacy WorkerW already works on older builds).
- Audio playback, interactive web wallpapers, or paid code-signing certificate automation (can be plugged into `release.yml` later).
