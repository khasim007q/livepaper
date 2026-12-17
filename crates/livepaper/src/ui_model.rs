//! Pure presentation logic for the tray: menu contents, tooltip text, pause reasons.

/// How a video is being decoded and drawn.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodePath {
    Hardware = 0,
    Software = 1,
    Warp = 2,
}

impl DecodePath {
    pub fn from_u8(v: u8) -> DecodePath {
        match v {
            1 => DecodePath::Software,
            2 => DecodePath::Warp,
            _ => DecodePath::Hardware,
        }
    }
}

/// Why a monitor is paused. Empty = playing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PauseReasons(pub u16);

impl PauseReasons {
    pub const USER: PauseReasons = PauseReasons(1);
    pub const COVERED: PauseReasons = PauseReasons(2);
    pub const FULLSCREEN_APP: PauseReasons = PauseReasons(4);
    pub const OCCLUDED: PauseReasons = PauseReasons(8);
    pub const LOCKED: PauseReasons = PauseReasons(16);
    pub const DISPLAY_OFF: PauseReasons = PauseReasons(32);
    pub const BATTERY_SAVER: PauseReasons = PauseReasons(64);
    pub const TELEMETRY_ISOLATION: PauseReasons = PauseReasons(128);

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn contains(self, r: PauseReasons) -> bool {
        self.0 & r.0 == r.0 && r.0 != 0
    }
    pub fn insert(&mut self, r: PauseReasons) {
        self.0 |= r.0;
    }
    pub fn remove(&mut self, r: PauseReasons) {
        self.0 &= !r.0;
    }
    pub fn set(&mut self, r: PauseReasons, on: bool) {
        if on { self.insert(r) } else { self.remove(r) }
    }
}

use livepaper_core::config::FitMode;
use livepaper_core::telemetry::RecordMode;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonitorStatus {
    /// No file set for this monitor.
    Empty,
    Playing(DecodePath),
    Paused(PauseReasons),
}

#[derive(Clone, Debug, PartialEq)]
pub struct MonitorView {
    pub number: u32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub fit: FitMode,
    pub status: MonitorStatus,
}

/// `Monitor 1 — 2560×1440 (primary)`
pub fn monitor_label(m: &MonitorView) -> String {
    let mut s = format!("Monitor {} — {}×{}", m.number, m.width, m.height);
    if m.primary {
        s.push_str(" (primary)");
    }
    s
}

/// Tray menu commands. `u32` values are monitor numbers as shown in the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuCmd {
    OpenWindow,
    ChooseFile(u32),
    SetFit(u32, FitMode),
    Clear(u32),
    SameFileAll,
    TogglePause,
    RecordAll,
    RecordOnly(u32),
    RecordStop,
    OpenTelemetryFolder,
    ToggleAutostart,
    CheckForUpdates,
    ApplyUpdate,
    Quit,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MenuItem {
    pub label: String,
    pub cmd: Option<MenuCmd>,
    pub checked: bool,
    pub enabled: bool,
    pub separator: bool,
    pub children: Vec<MenuItem>,
}

impl MenuItem {
    fn item(label: &str, cmd: MenuCmd) -> MenuItem {
        MenuItem { label: label.into(), cmd: Some(cmd), enabled: true, ..Default::default() }
    }
    fn checked(mut self, on: bool) -> MenuItem {
        self.checked = on;
        self
    }
    fn enabled(mut self, on: bool) -> MenuItem {
        self.enabled = on;
        self
    }
    fn submenu(label: String, children: Vec<MenuItem>) -> MenuItem {
        MenuItem { label, enabled: true, children, ..Default::default() }
    }
    fn separator() -> MenuItem {
        MenuItem { separator: true, ..Default::default() }
    }
}

/// The tray menu for the monitors that are active right now.
pub fn build_menu(
    monitors: &[MonitorView],
    paused: bool,
    recording: Option<RecordMode>,
    autostart: bool,
    update_ready: Option<&str>,
) -> Vec<MenuItem> {
    let mut menu = Vec::new();
    menu.push(MenuItem::item("Open Livepaper", MenuCmd::OpenWindow));
    menu.push(MenuItem::separator());
    for m in monitors {
        let n = m.number;
        menu.push(MenuItem::submenu(
            monitor_label(m),
            vec![
                MenuItem::item("Choose wallpaper…", MenuCmd::ChooseFile(n)),
                MenuItem::separator(),
                MenuItem::item("Fill", MenuCmd::SetFit(n, FitMode::Fill)).checked(m.fit == FitMode::Fill),
                MenuItem::item("Fit", MenuCmd::SetFit(n, FitMode::Fit)).checked(m.fit == FitMode::Fit),
                MenuItem::separator(),
                MenuItem::item("Clear", MenuCmd::Clear(n)).enabled(m.status != MonitorStatus::Empty),
            ],
        ));
    }
    if monitors.len() >= 2 {
        menu.push(MenuItem::item("Same file on all monitors…", MenuCmd::SameFileAll));
    }
    menu.push(MenuItem::separator());
    menu.push(MenuItem::item(if paused { "Resume" } else { "Pause" }, MenuCmd::TogglePause));

    let idle = recording.is_none();
    let mut rec = vec![MenuItem::item("All monitors", MenuCmd::RecordAll).checked(recording == Some(RecordMode::All)).enabled(idle)];
    if monitors.len() >= 2 {
        for (i, m) in monitors.iter().enumerate() {
            let on = recording == Some(RecordMode::Only { monitor_index: i as u16 });
            rec.push(MenuItem::item(&format!("Monitor {} only", m.number), MenuCmd::RecordOnly(m.number)).checked(on).enabled(idle));
        }
    }
    rec.push(MenuItem::separator());
    rec.push(MenuItem::item("Stop", MenuCmd::RecordStop).enabled(!idle));
    menu.push(MenuItem::submenu("Record telemetry".into(), rec));
    menu.push(MenuItem::item("Open telemetry folder", MenuCmd::OpenTelemetryFolder));
    menu.push(MenuItem::item("Start with Windows", MenuCmd::ToggleAutostart).checked(autostart));
    if let Some(ver) = update_ready {
        menu.push(MenuItem::item(&format!("Restart to update (v{ver})"), MenuCmd::ApplyUpdate));
    } else {
        menu.push(MenuItem::item("Check for updates", MenuCmd::CheckForUpdates));
    }
    menu.push(MenuItem::separator());
    menu.push(MenuItem::item("Quit", MenuCmd::Quit));
    menu
}

/// Highest-priority reason first; `None` for the user pause (shown without a reason).
const REASON_PRIORITY: [(PauseReasons, Option<&str>); 8] = [
    (PauseReasons::USER, None),
    (PauseReasons::LOCKED, Some("locked")),
    (PauseReasons::DISPLAY_OFF, Some("display off")),
    (PauseReasons::BATTERY_SAVER, Some("battery saver")),
    (PauseReasons::FULLSCREEN_APP, Some("fullscreen app")),
    (PauseReasons::COVERED, Some("fullscreen app")),
    (PauseReasons::OCCLUDED, Some("hidden")),
    (PauseReasons::TELEMETRY_ISOLATION, Some("recording another monitor")),
];

fn top_reason(r: PauseReasons) -> Option<Option<&'static str>> {
    REASON_PRIORITY.iter().find(|(p, _)| r.contains(*p)).map(|(_, name)| *name)
}

/// Windows limits tray tooltips to 128 UTF-16 units including the terminator.
const TOOLTIP_MAX: usize = 127;

/// Tray tooltip: status in words, plus a line for each monitor decoding on the CPU.
/// Should the tray icon show the pause mark? Only when there is a wallpaper and
/// none of it is playing (paused from the menu, or every monitor paused).
pub fn icon_paused(monitors: &[MonitorView], paused: bool) -> bool {
    let mut with_file = monitors.iter().filter(|m| m.status != MonitorStatus::Empty).peekable();
    with_file.peek().is_some() && (paused || !with_file.any(|m| matches!(m.status, MonitorStatus::Playing(_))))
}

pub fn tooltip(monitors: &[MonitorView], paused: bool) -> String {
    let with_file: Vec<&MonitorView> = monitors.iter().filter(|m| m.status != MonitorStatus::Empty).collect();
    let mut s = if with_file.is_empty() {
        "Livepaper — no wallpaper set".to_string()
    } else if paused {
        "Livepaper — paused".to_string()
    } else {
        let reasons: Vec<Option<Option<&str>>> = with_file
            .iter()
            .map(|m| match m.status {
                MonitorStatus::Paused(r) => top_reason(r),
                _ => None,
            })
            .collect();
        let playing = with_file.iter().filter(|m| matches!(m.status, MonitorStatus::Playing(_))).count();
        if playing == 0 {
            // Every monitor with a file is paused.
            match reasons[0] {
                Some(Some(name)) if reasons.iter().all(|r| *r == reasons[0]) => format!("Livepaper — paused ({name})"),
                _ => "Livepaper — paused".to_string(),
            }
        } else {
            format!("Livepaper — playing on {playing} monitor{}", if playing == 1 { "" } else { "s" })
        }
    };
    for m in monitors {
        if matches!(m.status, MonitorStatus::Playing(DecodePath::Software | DecodePath::Warp)) {
            s.push_str(&format!("\nMonitor {} — CPU decoding (higher CPU use)", m.number));
        }
    }
    truncate_utf16(s, TOOLTIP_MAX)
}

fn truncate_utf16(s: String, max: usize) -> String {
    if s.encode_utf16().count() <= max {
        return s;
    }
    let mut out = String::new();
    let mut units = 0;
    for c in s.chars() {
        if units + c.len_utf16() > max - 1 {
            break;
        }
        units += c.len_utf16();
        out.push(c);
    }
    out.push('…');
    out
}

/// Concise status line for the Manager window toolbar (for a single monitor or all monitors).
pub fn status_summary(monitors: &[MonitorView], target_monitor: Option<u32>, paused: bool) -> String {
    let selected: Vec<&MonitorView> = match target_monitor {
        Some(n) => monitors.iter().filter(|m| m.number == n).collect(),
        None => monitors.iter().collect(),
    };
    let with_file: Vec<&MonitorView> = selected.into_iter().filter(|m| m.status != MonitorStatus::Empty).collect();
    if with_file.is_empty() {
        return "No wallpaper set".to_owned();
    }
    if paused {
        return "Paused".to_owned();
    }
    if with_file.len() == 1 {
        return match with_file[0].status {
            MonitorStatus::Empty => "No wallpaper set".to_owned(),
            MonitorStatus::Playing(DecodePath::Hardware) => "Playing (Hardware GPU)".to_owned(),
            MonitorStatus::Playing(DecodePath::Software) => "Playing (Software CPU)".to_owned(),
            MonitorStatus::Playing(DecodePath::Warp) => "Playing (WARP Software)".to_owned(),
            MonitorStatus::Paused(r) => match top_reason(r) {
                Some(Some(name)) => format!("Paused ({name})"),
                _ => "Paused".to_owned(),
            },
        };
    }
    let playing = with_file.iter().filter(|m| matches!(m.status, MonitorStatus::Playing(_))).count();
    if playing == 0 {
        let reasons: Vec<Option<Option<&str>>> = with_file
            .iter()
            .map(|m| match m.status {
                MonitorStatus::Paused(r) => top_reason(r),
                _ => None,
            })
            .collect();
        match reasons[0] {
            Some(Some(name)) if reasons.iter().all(|r| *r == reasons[0]) => format!("Paused ({name})"),
            _ => "Paused".to_owned(),
        }
    } else {
        format!("Playing on {playing} monitor{}", if playing == 1 { "" } else { "s" })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(number: u32, w: u32, h: u32, primary: bool, status: MonitorStatus) -> MonitorView {
        MonitorView { number, width: w, height: h, primary, fit: FitMode::Fill, status }
    }

    fn playing(n: u32) -> MonitorView {
        view(n, 1920, 1080, n == 1, MonitorStatus::Playing(DecodePath::Hardware))
    }

    fn labels(items: &[MenuItem]) -> Vec<String> {
        let mut out = Vec::new();
        for i in items {
            if !i.separator {
                out.push(i.label.clone());
            }
            out.extend(labels(&i.children));
        }
        out
    }

    #[test]
    fn labels_match_copy() {
        assert_eq!(monitor_label(&view(1, 2560, 1440, true, MonitorStatus::Empty)), "Monitor 1 — 2560×1440 (primary)");
        assert_eq!(monitor_label(&view(2, 1920, 1080, false, MonitorStatus::Empty)), "Monitor 2 — 1920×1080");
        let menu = build_menu(&[playing(1)], false, None, true, None);
        assert_eq!(menu[0].label, "Open Livepaper");
        assert_eq!(menu[0].cmd, Some(MenuCmd::OpenWindow));
        assert!(menu[1].separator);

        let l = labels(&menu);
        for want in [
            "Open Livepaper",
            "Choose wallpaper…",
            "Fill",
            "Fit",
            "Clear",
            "Pause",
            "Record telemetry",
            "All monitors",
            "Stop",
            "Open telemetry folder",
            "Start with Windows",
            "Check for updates",
            "Quit",
        ] {
            assert!(l.iter().any(|x| x == want), "missing {want}: {l:?}");
        }
        assert!(!l.iter().any(|x| x == "Choose file…"), "old label still there: {l:?}");
        let auto = menu.iter().find(|i| i.label == "Start with Windows").unwrap();
        assert!(auto.checked);
        let check_upd = menu.iter().find(|i| i.label == "Check for updates").unwrap();
        assert_eq!(check_upd.cmd, Some(MenuCmd::CheckForUpdates));

        let paused = build_menu(&[playing(1)], true, None, false, None);
        assert!(labels(&paused).iter().any(|x| x == "Resume"));

        // Fill is checked for a Fill monitor; Stop is disabled when not recording.
        let mon = &menu[2];
        assert!(mon.children.iter().find(|c| c.label == "Fill").unwrap().checked);
        let rec = menu.iter().find(|i| i.label == "Record telemetry").unwrap();
        assert!(!rec.children.iter().find(|c| c.label == "Stop").unwrap().enabled);
        let rec_on = build_menu(&[playing(1)], false, Some(RecordMode::All), false, None);
        let rec = rec_on.iter().find(|i| i.label == "Record telemetry").unwrap();
        assert!(rec.children.iter().find(|c| c.label == "Stop").unwrap().enabled);
    }

    #[test]
    fn menu_shows_restart_to_update_when_staged() {
        let menu = build_menu(&[playing(1)], false, None, false, Some("0.3.0"));
        let l = labels(&menu);
        assert!(l.iter().any(|x| x == "Restart to update (v0.3.0)"), "{l:?}");
        assert!(!l.iter().any(|x| x == "Check for updates"), "{l:?}");
        let apply = menu.iter().find(|i| i.label == "Restart to update (v0.3.0)").unwrap();
        assert_eq!(apply.cmd, Some(MenuCmd::ApplyUpdate));
    }

    #[test]
    fn single_monitor_menu_hides_multi_items() {
        let l = labels(&build_menu(&[playing(1)], false, None, false, None));
        assert!(!l.iter().any(|x| x == "Same file on all monitors…"));
        assert!(!l.iter().any(|x| x == "Monitor 1 only"));
    }

    #[test]
    fn two_monitor_menu_has_record_only_items() {
        let menu = build_menu(&[playing(1), playing(2)], false, None, false, None);
        let l = labels(&menu);
        assert!(l.iter().any(|x| x == "Same file on all monitors…"));
        let rec = menu.iter().find(|i| i.label == "Record telemetry").unwrap();
        let only1 = rec.children.iter().find(|c| c.label == "Monitor 1 only").unwrap();
        let only2 = rec.children.iter().find(|c| c.label == "Monitor 2 only").unwrap();
        assert_eq!(only1.cmd, Some(MenuCmd::RecordOnly(1)));
        assert_eq!(only2.cmd, Some(MenuCmd::RecordOnly(2)));
    }

    #[test]
    fn status_summary_covers_states() {
        let m1 = playing(1);
        let m2_sw = view(2, 1920, 1080, false, MonitorStatus::Playing(DecodePath::Software));
        let m2_paused = view(2, 1920, 1080, false, MonitorStatus::Paused(PauseReasons::FULLSCREEN_APP));
        let m1_empty = view(1, 1920, 1080, true, MonitorStatus::Empty);

        assert_eq!(status_summary(&[m1_empty], Some(1), false), "No wallpaper set");
        assert_eq!(status_summary(std::slice::from_ref(&m1), Some(1), false), "Playing (Hardware GPU)");
        assert_eq!(status_summary(std::slice::from_ref(&m1), Some(1), true), "Paused");
        assert_eq!(status_summary(&[m2_sw], Some(2), false), "Playing (Software CPU)");
        assert_eq!(status_summary(&[m2_paused], Some(2), false), "Paused (fullscreen app)");
        assert_eq!(status_summary(&[m1, playing(2)], None, false), "Playing on 2 monitors");
    }

    #[test]
    fn tooltip_empty_and_user_pause() {
        assert_eq!(tooltip(&[view(1, 1, 1, true, MonitorStatus::Empty)], false), "Livepaper — no wallpaper set");
        assert_eq!(tooltip(&[playing(1)], true), "Livepaper — paused");
        assert_eq!(tooltip(&[playing(1)], false), "Livepaper — playing on 1 monitor");
    }

    #[test]
    fn icon_shows_pause_only_when_nothing_plays() {
        let covered = view(2, 1, 1, false, MonitorStatus::Paused(PauseReasons::COVERED));
        assert!(!icon_paused(&[playing(1)], false));
        assert!(icon_paused(&[playing(1)], true), "paused from the menu");
        assert!(!icon_paused(&[playing(1), covered.clone()], false), "still playing on one");
        assert!(icon_paused(&[covered], false), "every wallpaper paused");
        assert!(!icon_paused(&[view(1, 1, 1, true, MonitorStatus::Empty)], false), "nothing set: the plain icon");
    }

    #[test]
    fn tooltip_playing_two() {
        assert_eq!(tooltip(&[playing(1), playing(2)], false), "Livepaper — playing on 2 monitors");
    }

    #[test]
    fn tooltip_fullscreen() {
        let p = MonitorStatus::Paused(PauseReasons::COVERED);
        let ms = [view(1, 1, 1, true, p), view(2, 1, 1, false, p)];
        assert_eq!(tooltip(&ms, false), "Livepaper — paused (fullscreen app)");
        let locked = MonitorStatus::Paused(PauseReasons(PauseReasons::LOCKED.0 | PauseReasons::OCCLUDED.0));
        assert_eq!(tooltip(&[view(1, 1, 1, true, locked)], false), "Livepaper — paused (locked)");
    }

    #[test]
    fn tooltip_cpu_line() {
        let ms = [playing(1), view(2, 1920, 1080, false, MonitorStatus::Playing(DecodePath::Software))];
        let t = tooltip(&ms, false);
        assert!(t.starts_with("Livepaper — playing on 2 monitors"), "{t}");
        assert!(t.contains("\nMonitor 2 — CPU decoding (higher CPU use)"), "{t}");
        assert!(!t.contains("Monitor 1 — CPU"), "{t}");
    }

    #[test]
    fn tooltip_truncates() {
        let ms: Vec<MonitorView> = (1..=6).map(|n| view(n, 1, 1, n == 1, MonitorStatus::Playing(DecodePath::Warp))).collect();
        let t = tooltip(&ms, false);
        assert!(t.encode_utf16().count() <= 127, "{} units", t.encode_utf16().count());
        assert!(t.ends_with('…'), "{t}");
    }
}
