# Livepaper v0.2.0 Implementation Plan

Orchestrator: Gemini 4 Neon (Main Orchestrator)
Verification Gate: Dedicated Verification Orchestrator (Gemini 4 Neon)

## Milestones

### M1: Hardware Hardening, Static CRT & Deferred Stability Fixes (`rust-implementer` + `release-engineer`)
- Add `.cargo/config.toml` enabling `+crt-static` for Windows MSVC targets.
- Bump workspace version to `0.2.0` in `Cargo.toml`.
- Add Win32 `VS_VERSION_INFO` resource generation in `crates/livepaper/build.rs`.
- Fix deferred reliability bugs:
  - `crates/livepaper/src/app.rs`: guard `apply()` on `self.shut_down`; distinct `missing_file_text`; separate `locked` vs `console_disconnected` flags; panic hook hides/repaints safely.
  - `crates/livepaper/src/platform/windows/events.rs`: register BOTH `GUID_ENERGY_SAVER_STATUS` and `GUID_POWER_SAVING_STATUS`.
  - `crates/livepaper/src/platform/windows/visibility.rs`: 2 px tolerance on monitor work-area covering check (auto-hide taskbar).
  - `crates/livepaper-core/src/config.rs`: preserve existing config on transient I/O errors (only move to `.bad` on corrupt TOML / invalid UTF-8); add `auto_update: bool` (default `true`) and `last_update_check: i64`.
  - `crates/livepaper-core/src/paths.rs`: add `updates_dir()` (`%LOCALAPPDATA%\Livepaper\updates`).
- Unit tests for every single fix.

### M2: Main Manager Window & Startup Behavior (`rust-implementer`)
- `crates/livepaper/src/cli.rs`: support `--background` (`Cli::Run { background: bool }`) and `--autostart on|off`.
- `crates/livepaper/src/platform/windows/shell.rs`: `set_autostart(true)` writes `"<exe>" --background`.
- `crates/livepaper/src/platform/windows/events.rs`: add `WM_SHOW_WINDOW` (and `WM_UPDATE_EVENT`).
- `crates/livepaper/src/main.rs`: second launch posts `WM_SHOW_WINDOW` to bring Manager Window to foreground; fresh launch without `--background` opens Manager Window automatically; `--background` stays quietly in tray.
- `crates/livepaper/src/platform/windows/history_window.rs`: expand into full **Livepaper Manager Window**:
  - Top bar: Monitor selector combobox (`Monitor 1…`, `Monitor 2…`, `All monitors`), `Fill` / `Fit` buttons, `Clear` button, `Pause`/`Resume` button, `Settings` toggle button.
  - Quiet Update Ready banner when an update is staged (`"Update vX.Y.Z ready"` + `"Restart to update"`).
  - Wallpapers tab: `Previews | List`, `Choose another file…`, live status readout, existing ListView with looping previews + context menu + empty-state guidance.
  - Settings tab: `Start with Windows` checkbox, `Automatic updates` checkbox, `Check for updates` button + update status, Telemetry recording controls (`Record All` / `Record Monitor N` / `Stop`, `Open telemetry folder`), Hardware & Decoder info readout, `Quit Livepaper` button.
- `crates/livepaper/src/ui_model.rs`: add `MenuCmd::OpenWindow`, `MenuCmd::CheckForUpdates`, `MenuCmd::ApplyUpdate` to tray menu (`"Open Livepaper"` at top).
- `crates/livepaper/src/app.rs`: wire all new window events, live state syncing to open window, and startup open-window behavior.
- Unit + Win32 window integration tests verifying all controls, tab switching, monitor retargeting, and clean resource teardown on close.

### M3: Stage-and-Apply Silent Auto-Updater (`rust-implementer`)
- `crates/livepaper-core/src/update.rs`:
  - `Version` semver parsing & ordering.
  - GitHub Release JSON + `SHA256SUMS.txt` parsing & strict filename validation (reject path separators / `..`).
  - `StagedUpdate` load/save/verify (path confinement inside `updates_dir`, version > current, attempt cap <= 1, SHA-256 verification).
  - Check cadence (`should_auto_check`: 24h interval, respects `auto_update` and `battery_saver`).
- `crates/livepaper/Cargo.toml`: enable `Win32_Networking_WinHttp` feature.
- `crates/livepaper/src/platform/windows/updater.rs`:
  - Native WinHTTP HTTPS client (with size limits, timeout, TLS redirect safety).
  - Background check + download + BCrypt SHA-256 verification + atomic `.part` rename + `staged.json` staging.
  - Launch staged installer with `/VERYSILENT /SUPPRESSMSGBOXES /NORESTART /CLOSEAPPLICATIONS /SP-` (and `/BACKGROUND` if launched in background).
  - Startup hook in `main.rs` / `app.rs` to apply valid staged update before starting playback (with loop-breaker) and cleanup old update files once on new version.
- Comprehensive unit & adversarial tests (tampered hash, path traversal, downgrade rejection, loop-breaker, malformed JSON).

### M4: Standard Per-User Windows Installer & GitHub Releases Pipeline (`release-engineer`)
- `installer/livepaper.iss`: per-user Inno Setup script with graceful running-app close, Installed Apps registration, Desktop/Start Menu shortcuts, Start with Windows (`--background`), silent auto-update relaunch handling, and clean uninstall.
- `.github/workflows/release.yml`: automated CI/release workflow running tests, building static-CRT release binaries, asserting PE import cleanliness, compiling Inno Setup installer + portable zip, generating `SHA256SUMS.txt`, and publishing GitHub Release.
- Update `README.md` with friend-friendly install instructions (download `Livepaper-Setup-*.exe` from GitHub Releases) alongside dev build instructions.

### M5: Dedicated Verification Orchestrator Gate & GitHub Release Publication
- Invoke `verification-orchestrator` (Gemini 4 Neon) to run the entire verification matrix:
  - Full `cargo test --workspace` and `cargo clippy --workspace --all-targets`.
  - Forced fallback matrix (`LIVEPAPER_FORCE=software`, `LIVEPAPER_FORCE=shader`, `LIVEPAPER_FORCE=warp`).
  - PE import audit on release `livepaper.exe` and `livepaper-analyze.exe`.
  - Adversarial updater, config, CLI, and window teardown verification.
  - Installer compilation / validation and workflow audit.
- Fix any findings until Verification Orchestrator gives an unconditional **PASS**.
- Commit cleanly, tag `v0.2.0`, push to GitHub, watch the GitHub Actions release build complete, and verify the live GitHub Release assets!
