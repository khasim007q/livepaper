# Previous Wallpapers Window Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Add a "Previous wallpapers" window. It lists past wallpapers as looping preview
tiles or as a list, and applies one with a click.

**Architecture:**
- **History:** a pure list kept in `config.toml`, in livepaper-core.
- **Previews:** small preview MP4s made once on a worker thread, cached by a path, size and
  modified-time key.
- **Window:** a Win32 window with a ListView in icon view or details view. Visible tiles are
  animated from a window timer, and only while the window is open.
- **App:** owns the history and wires the window's events to the existing `set_file` flow.

**Tech Stack:** Rust 2024, windows crate 0.101 (Win32 ListView / ImageList, Media
Foundation source reader), serde + toml.

**Spec:** `docs/superpowers/specs/2026-12-03-previous-wallpapers-design.md`

## Global Constraints

- Nothing new runs while the window is closed: no threads, timers, readers or image lists.
  The only exception is the one-off preview maker thread when a file is chosen.
- No new crates. Add windows-crate features only (`Win32_UI_Controls`,
  `Win32_UI_Input_KeyboardAndMouse` as needed).
- History cap: 12 entries. Most recent first. Paths compared case-insensitively.
- Previews: H.264 MP4, 256×144, letterboxed (Fit), 15 fps, first 4 s (the whole video if
  shorter), cached at `cache\previews\<key>.mp4`.
  - The key is the SHA-256 hex of the path, size and modified time.
  - Each is written as `.part`, then renamed.
- The animation timer runs at about 66 ms (15 fps), only while the window is visible, not
  minimized and in Previews view.
- **Copy (exact):**
  - Window title: `Livepaper — Previous wallpapers for Monitor N` or
    `Livepaper — Previous wallpapers for all monitors`
  - Switch: `Previews` / `List`
  - Button: `Choose another file…`
  - Badges and marks: `▶ Playing`, `GIF`
  - List columns: `Name`, `Type`, `Size`, `Last used`; Type values `Video` / `GIF`
  - Context menu: `Remove from this list`, `Show in folder`
  - Empty state: `No previous wallpapers yet`
  - Menu item: `Choose wallpaper…`
- Keyboard: Enter applies the selected item, Delete removes it, Esc closes the window. Tab
  order: switch, then button, then list.
- Theme follows the system app theme (light or dark), as the tray icon does.
- Commit after each task with the repo's message style (`feat: …`). Ask the user before the
  first commit; they commit only on request.

## Review Focus

1. **Portrait or odd-aspect videos** (1080×1920, 21:9): the preview must be letterboxed
   inside 256×144, never stretched. Owned by Task 2,
   `portrait_video_preview_is_letterboxed`.
2. **The same GIF chosen twice**: it must be one entry, named by the `.gif`, with `plays`
   updated to the converted MP4. Owned by Task 1, `touching_same_gif_keeps_one_entry`.
3. **A `.part` left by a crash**: it must never be read as a finished preview, and it is
   rebuilt. Owned by Task 2, `stale_part_file_is_rebuilt`.
4. **Opening while already open, or for another monitor**: one window, retargeted. Owned by
   Task 3, `second_open_retargets_the_same_window`.
5. **A file deleted while the window is open, then clicked**: the existing "Can't play"
   notification appears, the entry is removed, and the app stays up. Owned by Task 5,
   `playback_error_removes_history_entry`.

---

### Task 1: History list in config (core)

**Files:**
- Create: `crates/livepaper-core/src/history.rs`
- Modify: `crates/livepaper-core/src/lib.rs` (add `pub mod history;`)
- Modify: `crates/livepaper-core/src/config.rs` (new fields on `Config`)

**Interfaces:**
- Produces:
  - `pub const MAX_RECENT: usize = 12;`
  - `#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)] pub struct RecentEntry { pub file: PathBuf, pub last_used: i64, #[serde(default, skip_serializing_if = "Option::is_none")] pub plays: Option<PathBuf>, #[serde(default, skip_serializing_if = "Option::is_none")] pub size: Option<(u32, u32)> }`
  - `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)] #[serde(rename_all = "lowercase")] pub enum HistoryView { #[default] Previews, List }`
  - `pub fn touch(list: &mut Vec<RecentEntry>, file: &Path, plays: Option<&Path>, now: i64)`
  - `pub fn remove(list: &mut Vec<RecentEntry>, file: &Path) -> bool`
  - `pub fn find_playing<'a>(list: &'a [RecentEntry], monitor_file: &Path) -> Option<&'a RecentEntry>`: matches `file` or `plays`.
  - `pub fn visible(list: &[RecentEntry], exists: impl Fn(&Path) -> bool) -> Vec<RecentEntry>`
  - `pub fn same_path(a: &Path, b: &Path) -> bool`: case-insensitive.
  - `Config` fields:
    - `#[serde(default, rename = "recent")] pub recent: Vec<RecentEntry>`
    - `#[serde(default)] pub recent_seeded: bool`
    - `#[serde(default)] pub ui: UiPrefs`, where `UiPrefs { #[serde(default)] pub history_view: HistoryView }`
  - `impl Config { pub fn seed_recent(&mut self, cache_dir: &Path, now: i64) }`: does nothing
    if `recent_seeded`. Otherwise it touches each monitor's `file` that is not under
    `cache_dir`, then sets `recent_seeded = true`.

- [ ] **Step 1: Write the failing tests** in `history.rs`:
  - `touch_adds_to_front_and_caps_at_12`: touch 13 distinct paths (t = 1..=13). Expect
    `len == 12`, `list[0].file == p13`, and p1 gone.
  - `touch_existing_moves_to_front_case_insensitive`: touch `C:\v\A.mp4` then `C:\v\b.mp4`,
    then touch `c:\V\a.MP4` at t = 9. Expect `len == 2`, `list[0].last_used == 9`, and
    `list[0].file` keeps the latest spelling.
  - `touching_same_gif_keeps_one_entry`: touch `x.gif` with plays `h1.mp4`, then with plays
    `h2.mp4`. Expect one entry with `plays == Some("h2.mp4")`.
  - `remove_returns_whether_found`.
  - `visible_hides_missing_without_deleting`: `visible(&list, |p| p != missing)` excludes it,
    and `list.len()` is unchanged.
  - `find_playing_matches_plays_path`: a monitor file equal to an entry's `plays` returns
    that entry.

  Then in `config.rs`:
  - `recent_roundtrips_with_view`: two entries (one with `plays`/`size`) and `history_view
    = List`. Save, load, equal.
  - `old_config_without_recent_loads`: the TOML `paused = true` loads with empty `recent`,
    `recent_seeded == false` and view `Previews`.
  - `seed_recent_skips_cache_files_and_runs_once`: monitors with `C:\v\a.mp4` and
    `<cache>\abc.mp4`. After `seed_recent`, only `a.mp4` is there. A second call after
    clearing `recent` adds nothing.

- [ ] **Step 2: Run them, expect compile failure**
  Run: `cargo test -p livepaper-core history config`
  Expected: errors for missing `history` items.

- [ ] **Step 3: Implement the interfaces above.** `same_path` compares
  `to_string_lossy().to_lowercase()`. `touch` removes the existing match, inserts at index 0
  and truncates to `MAX_RECENT`.

- [ ] **Step 4: Run the tests, expect them to pass**
  Run: `cargo test -p livepaper-core`
  Expected: all pass (37 existing + 9 new).

- [ ] **Step 5: Commit** `feat(core): remember recently chosen wallpapers`

---

### Task 2: Preview clips (maker and looping reader)

**Files:**
- Create: `crates/livepaper/src/platform/windows/preview.rs`
- Modify: `crates/livepaper/src/platform/windows/mod.rs` (`pub mod preview;`)
- Modify: `crates/livepaper-core/src/media/mod.rs`: add `pub fn sha256_hex(data: &[u8]) -> String`, sharing the BCrypt code with `sha256_file`.

**Interfaces:**
- Produces:
  - `pub const PREVIEW_W: u32 = 256; pub const PREVIEW_H: u32 = 144; pub const PREVIEW_FPS: u32 = 15; pub const PREVIEW_SECONDS: u32 = 4;`
  - `pub fn preview_key(video: &Path) -> std::io::Result<String>`: `sha256_hex` of
    `"{path}|{len}|{mtime_nanos}"`.
  - `pub fn preview_path(video: &Path, cache_dir: &Path) -> std::io::Result<PathBuf>`:
    `cache_dir\previews\<key>.mp4`.
  - `pub struct Made { pub preview: PathBuf, pub native: (u32, u32) }`
  - `pub fn make_preview(video: &Path, cache_dir: &Path) -> Result<Made, String>`:
    - Returns at once if the finished `.mp4` exists. It still reads `native` from the
      video's native media type.
    - Otherwise it deletes any stale `.part`, writes the preview and renames it.
    - Needs an `MfRuntime` on the calling thread.
  - `pub struct PreviewReader`, with:
    - `pub fn open(preview: &Path) -> windows::core::Result<PreviewReader>`
    - `pub fn next_frame(&mut self) -> windows::core::Result<&[u8]>`: BGRA, top-down,
      `PREVIEW_W * 4` stride, `PREVIEW_W * PREVIEW_H * 4` bytes. At end of stream it seeks
      to 0 and returns the first frame.
  - `pub fn first_frame(preview: &Path) -> windows::core::Result<Vec<u8>>`: the same format.
- Consumes: `livepaper_core::media::{Mp4Writer, MfRuntime, sha256_hex}`.

- [ ] **Step 1: Write the failing tests** in `preview.rs`. Fixtures come from
  `make_test_video` in a `gif::tests::test_dir()` subfolder.
  - `preview_is_256x144_and_at_most_4_seconds`: a 320×180 video of 300 frames (10 s at
    30 fps). Expect `duration_us(preview) <= 4_100_000`, the preview's native size
    `(256, 144)`, and `made.native == (320, 180)`.
  - `short_video_previews_whole_length`: 45 frames (1.5 s) gives a preview duration within
    200 ms of 1.5 s.
  - `portrait_video_preview_is_letterboxed`: a red 180×320 video. In `first_frame`, pixel
    (128, 72) is red (R > 200) and pixel (8, 72) is black (all < 16).
  - `changed_file_gets_new_key`: rewrite the fixture with a different frame count; the key
    differs.
  - `stale_part_file_is_rebuilt`: write garbage to `<key>.mp4.part`, then make. The result
    is `Ok`, the `.part` is gone and the `.mp4` decodes.
  - `failed_preview_leaves_nothing`: a text file named `bad.mp4` gives `Err`, with no
    `.part` or `.mp4` in `previews`.
  - `reader_loops`: read `PREVIEW_FPS * PREVIEW_SECONDS + 5` frames from a 4 s preview with
    no error; every slice has length `256 * 144 * 4`.

- [ ] **Step 2: Run them, expect compile failure**
  Run: `cargo test -p livepaper --lib preview`

- [ ] **Step 3: Implement.**
  - Source reader (no D3D manager) with `MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING`.
  - Output `MFVideoFormat_RGB32` at the aspect-fit size inside 256×144 (even numbers; reuse
    the `capped` rule's shape).
  - Copy each frame centred into a black 256×144 BGRA buffer.
  - Keep every second frame for a source at 25 fps or more, so the preview is about 15 fps.
  - Stop at 4 s. Write with `Mp4Writer::create(part, 256, 144, 600_000)`.
  - The reader opens the preview MP4 at its own size in RGB32. Handle negative pitch through
    `IMF2DBuffer::Lock2D`, as the old RGB32 upload did (see git history of `decoder.rs`
    before db25b98).

- [ ] **Step 4: Run the tests, expect them to pass**
  Run: `cargo test -p livepaper --lib preview`, then `cargo test -p livepaper-core`

- [ ] **Step 5: Commit** `feat: small looping preview clips for previous wallpapers`

---

### Task 3: The window, with both views and stills

**Files:**
- Create: `crates/livepaper/src/platform/windows/history_window.rs`
- Modify: `crates/livepaper/src/platform/windows/mod.rs` (`pub mod history_window;`)
- Modify: `crates/livepaper/Cargo.toml` (add `Win32_UI_Controls` and
  `Win32_UI_Input_KeyboardAndMouse` if not present)

**Interfaces:**
- Produces:
  - `#[derive(Clone, Debug, PartialEq, Eq)] pub enum Target { Monitor(u32), All }`
  - `pub fn title(target: &Target) -> String`: the exact copy above.
  - `#[derive(Clone, Debug, PartialEq)] pub struct ItemView { pub file: PathBuf, pub name: String, pub is_gif: bool, pub size: Option<(u32, u32)>, pub last_used: String, pub playing: bool, pub preview: Option<PathBuf> }`
  - `#[derive(Clone, Debug, PartialEq)] pub enum WindowEvent { Pick(PathBuf), ChooseFile, Remove(PathBuf), ShowInFolder(PathBuf), ViewChanged(HistoryView), Closed }`
  - `pub fn open(target: Target, work: livepaper_core::geometry::Rect, items: Vec<ItemView>, view: HistoryView, on_event: Box<dyn Fn(WindowEvent)>) -> windows::core::Result<()>`:
    creates the window, or retargets and refreshes it and brings it to the front if already
    open.
  - `pub fn update(items: Vec<ItemView>)`: does nothing if closed.
  - `pub fn close()`, `pub fn is_open() -> bool`, `pub fn target() -> Option<Target>`
  - `pub fn hwnd() -> Option<HWND>`: the owner for the file picker.
  - `pub fn last_used_label(then: i64, now: i64) -> String`: `Today`, `Yesterday`, else
    `"2 Dec"` (local time, via `FileTimeToLocalFileTime` / `FileTimeToSystemTime`).
- Consumes: `HistoryView` (Task 1), `preview::first_frame`, `PREVIEW_W` / `PREVIEW_H`
  (Task 2).

**Rules for the module:**
- State lives in a `thread_local! RefCell<Option<State>>`.
- `on_event` is called only **after** that borrow is released, because the app may call
  `update` from inside it.
- The window is created only from outside any `with_app` borrow.

- [ ] **Step 1: Write the failing tests** in `history_window.rs`. Window tests run on one
  thread and call `close()` at the end.
  - `titles_match_copy`: `Monitor(1)` gives `"Livepaper — Previous wallpapers for Monitor 1"`;
    `All` gives `"Livepaper — Previous wallpapers for all monitors"`.
  - `last_used_labels`: now − 1 h gives `Today`; exactly 1 local day earlier gives
    `Yesterday`. For a fixed date, build `then` from a local `SYSTEMTIME` of 2 Dec, 12:00
    and expect `"2 Dec"`.
  - `opens_with_one_row_per_item_in_both_views`:
    - Open with 3 items in `Previews`. The ListView item count is 3 (`LVM_GETITEMCOUNT`) and
      the view is `LV_VIEW_ICON` (`LVM_GETVIEW`).
    - Simulate a click on the List button (`BM_CLICK`). The view is now `LV_VIEW_DETAILS`,
      with 4 columns (`Name`, `Type`, `Size`, `Last used`).
    - The recorded events include `ViewChanged(List)`.
  - `enter_picks_selected_item`: select item 1 and send `VK_RETURN` to the list. The events
    contain `Pick(items[1].file)`.
  - `empty_history_shows_message`: open with no items; the static text reads
    `No previous wallpapers yet`.
  - `second_open_retargets_the_same_window`: open `Monitor(1)`, then `Monitor(2)`. Same
    `hwnd()`, `target() == Some(Monitor(2))`, title updated.
  - `closing_reports_closed_and_frees_state`: `close()` sends `Closed`, after which
    `is_open() == false`.

- [ ] **Step 2: Run them, expect compile failure**
  Run: `cargo test -p livepaper --lib history_window`

- [ ] **Step 3: Implement.**
  - Window class `Livepaper.History`, about 760×560 DIP, centred in `work` (the target
    monitor's work area; for `All`, the app passes the primary monitor's). Scale for
    per-monitor DPI.
  - Controls:
    - Two `BS_AUTORADIOBUTTON | BS_PUSHLIKE` buttons.
    - One `BUTTON` for "Choose another file…".
    - A `WC_LISTVIEW` with `LVS_SHOWSELALWAYS | LVS_SINGLESEL`.
    - A `STATIC` for the empty state.
  - Icon view: a 256×144 32-bit image list. Each item's image is its preview's first frame
    with the badge text drawn into the bitmap (`▶ Playing` / `GIF`), or a grey placeholder
    when `preview` is `None` or fails to read.
  - Details view: a small image list (48×27), the same frames scaled.
  - Right-click: a popup with the two context items.
  - Enter, Delete and Esc as above (subclass the ListView for keys).
  - Light/dark: use `SetWindowTheme(list, "DarkMode_Explorer")` and a dark background when
    the system app theme is dark.

- [ ] **Step 4: Run the tests, expect them to pass**
  Run: `cargo test -p livepaper --lib history_window`

- [ ] **Step 5: Commit** `feat: previous wallpapers window with previews and list views`

---

### Task 4: Moving tiles

**Files:**
- Modify: `crates/livepaper/src/platform/windows/history_window.rs`

**Interfaces:**
- Consumes: `preview::PreviewReader` (Task 2).
- Produces:
  - `pub const ANIM_MS: u32 = 66;`
  - `#[cfg(test)] fn animating() -> bool`: the timer is set and readers exist.
  - `#[cfg(test)] fn open_readers() -> usize`

- [ ] **Step 1: Write the failing tests:**
  - `animates_only_visible_items_in_previews_view`: open with 3 items that have real
    previews (made with `make_preview`). Expect `animating()` and `open_readers()` between
    1 and 3. After clicking List: `!animating()` and `open_readers() == 0`.
  - `minimizing_stops_animation`: `ShowWindow(SW_MINIMIZE)`, then pump messages, gives
    `!animating()`. Restoring starts it again.
  - `closing_releases_everything`:
    - Record the process thread count (Toolhelp, as in the old memory probe) before `open`.
    - After `close()` and pumping messages: `!animating()`, `open_readers() == 0` and the
      thread count is at or below the starting count.
  - `frames_change_over_time`: read the image list bitmap of item 0, pump messages for
    300 ms, read it again; the bytes differ. The fixture's colour changes every 10 frames.

- [ ] **Step 2: Run them, expect them to fail**
  Run: `cargo test -p livepaper --lib history_window`
  Expected: the new tests fail (`animating()` is false).

- [ ] **Step 3: Implement.**
  - `SetTimer(hwnd, 1, ANIM_MS)` is active only when all of these hold: Previews view, not
    minimized, at least one item has a preview.
  - Each tick, for items in `LVM_GETTOPINDEX .. + LVM_GETCOUNTPERPAGE`:
    - Lazily open a `PreviewReader`.
    - Take `next_frame`, draw the badge, `ImageList_Replace` the item's image.
    - Invalidate only those items (`LVM_REDRAWITEMS`).
  - Readers for items scrolled out of view are dropped.
  - Kill the timer and drop all readers on List view, minimize and close.

- [ ] **Step 4: Run the tests, expect them to pass**
  Run: `cargo test -p livepaper --lib history_window`

- [ ] **Step 5: Commit** `feat: previous wallpapers tiles loop their previews`

---

### Task 5: Wire it into the app and menu

**Files:**
- Modify: `crates/livepaper/src/ui_model.rs` (label `Choose wallpaper…`; test updates)
- Modify: `crates/livepaper/src/app.rs`
- Modify: `docs/verification-2026-12.md` (new your-check steps), `docs/decisions-2026-12.md`
  ("Later (previous wallpapers)" entry)

**Interfaces:**
- Consumes: everything above.
- Changes in `app.rs`:
  - `MenuCmd::ChooseFile(n)` and `MenuCmd::SameFileAll` return
    `PendingUi::History(Target, Rect)`, with the target monitor's `work` rect (primary for `All`). This replaces `PendingDialog` for these two; the file
    picker becomes `WindowEvent::ChooseFile`. `show_menu_and_handle` opens the window
    outside the borrow.
  - `fn history_items(&self) -> Vec<ItemView>`: from
    `history::visible(&self.cfg.recent, Path::exists)`. `playing` comes from
    `find_playing` against the target monitors' files. `preview` is
    `preview_path(...)` if that file exists.
  - `fn on_history_event(&mut self, ev: WindowEvent)`:
    - `Pick` gives `set_file(target_ids, file)`.
    - `Remove` gives `history::remove`, deletes the preview, saves and calls `update`.
    - `ShowInFolder` runs `explorer.exe /select,"<file>"`.
    - `ViewChanged` saves `cfg.ui.history_view`.
    - `Closed` gives `SetTimer(TIMER_SETTLE, SETTLE_TRIM_MS)`, for the one-off trim.
    - `ChooseFile` is handled outside the borrow: `tray::choose_file(history_window::hwnd())`,
      then `set_file`.
  - `set_file`:
    - For a non-GIF, after setting config: `history::touch(&mut cfg.recent, &file, None, now)`.
    - For a GIF, `on_gif_done` passes the original GIF path, so it touches
      `(gif, Some(mp4))`.
    - Then it spawns a preview thread (`MfRuntime` + `make_preview`). The thread posts
      `WM_PREVIEW_DONE` with the result through a channel. The app stores `size` and calls
      `history_window::update`.
  - `on_playback_events`, `PlaybackEvent::Error { file }`: remove the history entry whose
    `file` or `plays` matches, then call `update`.
  - Startup: `cfg.seed_recent(&paths::cache_dir(), now)` after load, saving if it changed.
  - Opening the window: for entries whose preview is missing, spawn the same preview thread,
    one at a time. Delete orphaned files in `cache\previews`.
  - `on_topology_changed` (after rebuild): if `history_window::target()` is
    `Monitor(n)` and no monitor has number `n`, call `history_window::close()`.

- [ ] **Step 1: Write the failing tests:**
  - In `ui_model.rs`: change `labels_match_copy` to expect `Choose wallpaper…` (and not
    `Choose file…`).
  - In `app.rs` tests (or a new pure helper `fn history_ids(target: &Target, monitors: &[MonitorInfo]) -> Vec<String>`
    with a test): `Monitor(2)` maps to monitor 2's id; `All` maps to every id.
  - `playback_error_removes_history_entry`: a pure helper
    `fn forget_failed(recent: &mut Vec<RecentEntry>, failed: &Path) -> bool`. It returns
    true and removes an entry whose `plays` equals `failed`.

- [ ] **Step 2: Run them, expect them to fail**
  Run: `cargo test -p livepaper --lib ui_model app`

- [ ] **Step 3: Implement the wiring above.**

- [ ] **Step 4: Full suite and release build**
  Run: `cargo test --workspace` and `cargo build --workspace --release`
  Expected: all pass (151 before this plan, plus the new tests), with no new warnings.

- [ ] **Step 5: Measure**
  - With the window closed, after the 5 s trim: working set within 1 MB of before.
  - Open with 12 previews and close. 10 s later the working set and thread count are back
    near their starting values.
  - While open: note the CPU % and working set in the verification doc.

- [ ] **Step 6: Docs.**
  - Your-checks:
    - "Choose wallpaper… opens the window."
    - "Tiles move; List shows stills."
    - "A click applies, and the window stays open."
    - "Narrator reads names."
    - "Task Manager is back to its idle numbers a few seconds after closing."
  - Decisions entry: one shared history; menu item renamed; cost if wrong.

- [ ] **Step 7: Reinstall** with `.\install.ps1 -Startup Disable`, then **Commit**
  `feat: previous wallpapers window from the tray menu`
