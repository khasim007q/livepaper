# Previous wallpapers window — design

Date: 2026-12-03. Status: draft for approval.

## Intent

Switching back to a wallpaper you used before currently means finding the file again in the
file picker. The user wants a "previous wallpapers" section for **faster selection**. It
should have a switch between two views: wallpapers shown moving, as the wallpapers they were,
and a plain list.

## Goals

- One window lists the wallpapers chosen before. One click puts one back on the monitor.
- A **Previews | List** switch. Previews shows looping, moving tiles; List shows a table.
- The window also works as the way to pick a new file ("Choose another file…").

## Non-goals

- Browsing folders or online wallpaper galleries.
- Editing, trimming or renaming videos.
- Playlists or automatic rotation.

## Anti-goals (a failure even if it works)

- **Any cost while the window is closed.** Livepaper's idle and playing resource use must
  stay where it is: no extra threads, timers or decoders once the window closes.
- **A slow window.** Opening it must not wait for 12 videos to decode.
- **Losing keyboard or Narrator access.** The tray menu works with both today, and so must the
  window.

## Constraints

- Livepaper is a tray-only Rust app (windows crate 0.101, raw Win32). It has no window, UI
  framework or web view today, and none is added.
- Settings live in `%APPDATA%\Livepaper\config.toml`, saved atomically. The cache lives in
  `%LOCALAPPDATA%\Livepaper\cache`, where converted GIFs go as `<sha256>.mp4`.
- GIFs are converted to MP4 before playing (`gif::convert_gif`, cached by content hash). The
  monitor's config then points at the converted MP4, not the GIF.
- The UI thread is a message loop. The app uses `with_app` borrows, and dialogs are shown
  outside a borrow (`PendingDialog`).

## Approaches considered

1. **Windows' own list control (ListView), picked.** It has an icon view and a details view
   built in, so the switch is a view change. Scrolling, keyboard use and Narrator come free,
   and nothing new is added to the build. Tiles animate by swapping each visible tile's
   picture in the control's image list about 15 times a second.
2. **Drawn with the wallpaper's GPU code.** Tiles would be the smoothest, but text,
   scrolling, list layout, keyboard and accessibility would all be built by hand: about three
   times the work.
3. **A built-in web page (WebView2).** The easiest to make polished, but it adds a dependency,
   uses about 100–150 MB while open and is slow to appear. It goes against the near-zero
   resources goal.

**Tiles play small preview clips, not the originals.** The user agreed to this. Playing 12
original videos would take hundreds of MB, and 4K files would be slow to start. A preview is
about 4 s of the video at tile size, saved once in the background.

## What the user decided

- **One window, both views.** It is opened from the tray menu, for one monitor (or for all
  monitors).
- **Built with Windows' list control**, with tiles looping small preview clips.
- **The layout as mocked up and approved.**
  - The title reads "Livepaper — Previous wallpapers for Monitor N".
  - The top bar has a Previews | List switch and a "Choose another file…" button.
  - **Previews:** a grid of 16:9 moving tiles. Each tile shows the file name and when it was
    last used. The current wallpaper is marked "▶ Playing", and GIFs have a "GIF" badge.
  - **List:** columns Name, Type (Video / GIF), Size (pixels) and Last used, with a small
    still picture (the first frame) beside each name.
- **Behaviour, proposed and accepted with the mockup:**
  - Clicking a wallpaper applies it at once, and the window stays open.
  - Right-clicking offers "Remove from this list" and "Show in folder".
  - Most recently used comes first.
  - The window replaces "Choose file…" in the menu.
- **Defaults stated and not objected to:**
  - It remembers the last 12 files.
  - Files that no longer exist are hidden (not deleted from history, so a reconnected drive
    brings them back).
  - A GIF shows as the converted video Livepaper actually plays.

## Design

### History (livepaper-core, pure and unit-tested)

- `config.toml` gains `[[recent]]` entries. Each holds:
  - `file`: the path the user chose (the `.gif` for a GIF, so the name reads right).
  - `last_used`: Unix seconds.
  - `plays`: for a GIF, the converted MP4 it plays as. The monitor's config holds that path,
    so this is how the "▶ Playing" mark finds the GIF. *(Builder-check call.)*
  - `size`: the video's native width and height, filled in when its preview is made, for the
    List view's Size column. *(Builder-check call.)*
- `[ui] history_view = "previews" | "list"` holds the last view, default `previews`.
- **Upgrading:** the first time a config without `[[recent]]` loads, the history is seeded
  with each monitor's current file. Files in Livepaper's cache (converted GIFs, whose
  original path isn't known) are skipped. *(Builder-check call.)*
- **One shared list for all monitors.** A wallpaper chosen for Monitor 2 is offered for
  Monitor 1 too. The window applies the pick to the monitor it was opened for.
- **Operations:**
  - `touch(file, now)` moves the file to the front, or adds it. Paths are compared without
    regard to case. The list is capped at 12; the oldest drop off.
  - `remove(file)`.
  - `visible(exists)` filters out missing files without deleting them.
- **When a file counts as used:** when the user chooses it (picker or window) and it applies,
  the history entry is touched. For a GIF, that means after its conversion succeeds. Files
  that fail to play are not added.
- **Missing config:** an existing `config.toml` without `[[recent]]` loads with no saved
  history (`serde(default)`), then gets seeded as described under Upgrading.

### Preview clips (livepaper, background)

- **Key:** a SHA-256 of the path, file size and modified time. Hashing the content (as GIFs
  do) would read whole 4K files.
- **File:** `cache\previews\<key>.mp4`.
- **Content:** H.264, 256×144 with letterbox bars (Fit), 15 fps, 4 s, taken from the start
  of the video. Expected size is under 1 MB.
  - Videos shorter than 4 s: the whole video.
  - A GIF previews its converted MP4.
- **When it's made:** on a worker thread when the file is touched, or when the window opens
  and finds an entry without one. It reuses the existing decoder (CPU path, output capped to
  256×144) and `Mp4Writer`. It is written as `.part`, then renamed.
- **If making it fails:** the tile shows a plain placeholder with the name. No notification.
- **Clean-up:** removing an entry deletes its preview. Previews whose key no longer matches
  any history entry are deleted when the window opens.

### The window (livepaper, Win32)

- **Single instance.** Opening it again while it's open brings it to the front and switches
  it to the new monitor.
- **If its monitor disappears** (turned off, unplugged, or a Win+P switch) while the window is
  open, the window closes. *(Builder-check call.)*
- **Picking while paused** behaves as choosing a file does today; the window adds no special
  case. *(Builder-check call.)*
- **Size and place:** about 760×560 at 100 %, on the monitor it is for, centred.
  Per-monitor-DPI aware.
- **Controls, in tab order:**
  - Previews | List: two push-like radio buttons.
  - "Choose another file…": a button.
  - The ListView, in icon view (Previews) or details view (List).
- **Keyboard:** Enter on a selected item applies it. Delete removes it from the list. Esc
  closes the window.
- **Animation:**
  - Only while the window is visible and not minimized, and only in Previews view.
  - Only for items in view. The loop is a window timer at about 66 ms, not a thread.
  - Each item decodes its preview with a Media Foundation source reader set to RGB32 output
    (CPU) and replaces its picture in the image list.
  - All readers, the timer and the image lists are released when the window closes or
    switches to List. Then the app trims its working set once, as it does after setup.
- **List view:** a still first-frame picture per row (small image list), plus the columns
  above. Size comes from the decoder's native size, read when the preview is made and stored
  with it.
- **Empty state:** "No previous wallpapers yet", with the "Choose another file…" button.
- **Applying a pick:**
  - Same path as today: `set_file(ids, file)`, with GIF conversion and its notification.
  - Then the "▶ Playing" mark moves.
  - The file picker opened from the window is owned by the window.
- **Show in folder:** opens Explorer with the file selected.

### Tray menu

- **Each monitor's submenu:** "Choose file…" becomes **"Choose wallpaper…"**, which opens the
  window for that monitor.
- **With two or more monitors:** "Same file on all monitors…" opens the window for all of
  them, titled "Previous wallpapers for all monitors".

## Testing

- **Unit (core):**
  - touch moves an entry to the front, adds new ones and caps at 12.
  - Case-insensitive matching.
  - remove.
  - visible hides missing files without deleting them.
  - Config round-trip with and without `[[recent]]` and `history_view`.
- **Unit (livepaper):**
  - The preview maker writes a 256×144 MP4 of about 4 s, or the whole video if shorter.
  - A changed file gets a new key.
  - A failed preview leaves no `.part` file.
- **Menu model:** the "Choose wallpaper…" item and the all-monitors entry.
- **Window smoke test:** the window opens and closes.
  - After closing, no timer, reader or extra thread remains: the thread count returns to its
    starting value.
- **Manual checks** (added to the verification doc):
  - Previews move and List shows stills.
  - A click applies, and Narrator reads the names.
  - Task Manager shows no change in Livepaper's memory or CPU a few seconds after closing.

## Left to the builder

- Light or dark: follow the system app theme, as the tray icon does. The dark mockup was
  illustrative.
- Exact spacing and fonts within Windows' list control (the system defaults are fine).
- How "Last used" is worded: "Today", "Yesterday", then a short date.
