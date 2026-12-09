//! The tray app: owns the config, the desktop windows and the playback threads,
//! and turns tray commands into changes.
//!
//! All of this runs on the UI thread. Modal loops (the tray menu, the file
//! picker) run with no app state borrowed, so messages that arrive meanwhile
//! are handled normally.

use crate::platform::windows::decoder::DecodePath;
use crate::platform::windows::history_window::{self, ItemView, Target, WindowEvent};
use crate::platform::windows::preview;
use crate::platform::windows::events::*;
use crate::platform::windows::monitors::{self, AdapterId, MonitorInfo};
use crate::platform::windows::playback::{self, Assignment, PlaybackCmd, PlaybackEvent, PlaybackHandle, SendHwnd, StatsTable};
use crate::platform::windows::telemetry::Recorder;
use crate::platform::windows::tray::{self, Tray};
use crate::platform::windows::visibility::{self, Visibility};
use crate::platform::windows::{desktop, gif, shell};
use crate::reconcile::{ThreadAction, diff_threads, needs_rebuild, plan_assignments};
use crate::ui_model::{self, MenuCmd, MonitorStatus, MonitorView, PauseReasons};
use livepaper_core::config::{Config, FitMode};
use livepaper_core::history::{self, RecentEntry};
use livepaper_core::paths;
use livepaper_core::telemetry::RecordMode;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::ProcessStatus::K32EmptyWorkingSet;
use windows::Win32::System::Threading::GetCurrentProcess;
use windows::Win32::UI::WindowsAndMessaging::*;

const QUIT_TIMEOUT: Duration = Duration::from_secs(2);
/// Display changes arrive in bursts; act once they've been quiet this long.
const TOPOLOGY_DEBOUNCE_MS: u32 = 500;
/// Explorer's desktop window wasn't found (Explorer starting or restarting): try again after this.
const ATTACH_RETRY_MS: u32 = 2_000;
/// `WM_DEVICECHANGE`: a device was added or removed.
const DBT_DEVNODES_CHANGED: usize = 0x0007;
/// Trim the working set once everything has been paused this long.
const TRIM_AFTER_MS: u32 = 60_000;
const WM_WTSSESSION_CHANGE_: u32 = 0x02B1;
/// While recording, check this often whether the recorder stopped by itself.
const RECORDING_CHECK_MS: u32 = 60_000;
const TIMER_RECORDING: usize = 3;
/// Once playback has been set up and is showing frames, hand back the memory that
/// only setup touched (decoder and driver initialisation). Playback itself keeps
/// about 15 MB resident at 1080p; without this the setup pages stay counted at
/// 80–90 MB until Windows runs short of memory.
const SETTLE_TRIM_MS: u32 = 5_000;
const TIMER_SETTLE: usize = 4;
/// Frames of the tray icon's play ↔ pause morph.
const TIMER_ICON: usize = 5;

/// Tray notifications (NOTIFYICON_VERSION_4): left click / keyboard select.
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;

pub const FIRST_RUN_TEXT: &str =
    "Livepaper is running in the tray. To keep its icon visible: Settings › Personalization › Taskbar › Other system tray icons › Livepaper.";
pub const CONVERTING_TEXT: &str = "Converting GIF to video… this happens once per file.";

pub fn cant_play_text(name: &str) -> String {
    format!("Can't play this file: {name}. Try an MP4 (H.264) video.")
}
pub fn couldnt_convert_text(name: &str, error: &str) -> String {
    format!("Couldn't convert {name}: {error}")
}
pub fn cpu_decode_text(monitor: u32, name: &str) -> String {
    format!("Monitor {monitor} is decoding {name} on the CPU. Re-encode it to H.264 so your GPU can decode it.")
}

fn file_name(p: &Path) -> String {
    p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.display().to_string())
}

fn is_gif(p: &Path) -> bool {
    p.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif"))
}

/// A preview made for the Previous wallpapers window.
struct PreviewDone {
    /// The history entry's file.
    file: PathBuf,
    result: Result<preview::Made, String>,
}

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The monitor ids a pick in the Previous wallpapers window goes to.
fn history_ids(target: &Target, monitors: &[MonitorInfo]) -> Vec<String> {
    monitors.iter().filter(|m| matches!(target, Target::All) || *target == Target::Monitor(m.number)).map(|m| m.id.clone()).collect()
}

/// Removes the history entry of a file that failed to play: the file itself or, for a GIF,
/// the video it plays as. False if there was none.
fn forget_failed(recent: &mut Vec<RecentEntry>, failed: &Path) -> bool {
    let before = recent.len();
    recent.retain(|e| !(history::same_path(&e.file, failed) || e.plays.as_deref().is_some_and(|p| history::same_path(p, failed))));
    recent.len() != before
}

/// The video a history entry's preview is made from: for a GIF, its converted MP4.
fn preview_source(e: &RecentEntry) -> &Path {
    e.plays.as_deref().unwrap_or(&e.file)
}

struct GifDone {
    monitor_ids: Vec<String>,
    gif: PathBuf,
    result: Result<PathBuf, String>,
}

pub struct App {
    hwnd: HWND,
    tray: Tray,
    cfg: Config,
    cfg_path: PathBuf,
    host: Option<desktop::DesktopHost>,
    monitors: Vec<MonitorInfo>,
    /// Monitor id → (window, rect it was created for).
    windows: HashMap<String, (HWND, livepaper_core::geometry::Rect)>,
    threads: HashMap<AdapterId, PlaybackHandle>,
    stats: StatsTable,
    /// Per-monitor pause reasons (covered, fullscreen app, telemetry isolation).
    reasons: HashMap<String, PauseReasons>,
    /// Pause reasons for every monitor (locked, display off, battery saver).
    global: PauseReasons,
    display_off: bool,
    suspended: bool,
    /// What each monitor's thread was last told, so unchanged reasons aren't resent.
    sent: HashMap<String, PauseReasons>,
    trimmed: bool,
    visibility: Option<Visibility>,
    os: Option<OsNotifications>,
    events: Arc<Mutex<VecDeque<PlaybackEvent>>>,
    gif_tx: Sender<GifDone>,
    gif_rx: Receiver<GifDone>,
    preview_tx: Sender<PreviewDone>,
    preview_rx: Receiver<PreviewDone>,
    /// History entries waiting for a preview: (entry file, video to preview). One at a time.
    preview_queue: VecDeque<(PathBuf, PathBuf)>,
    preview_busy: bool,
    /// Files that failed this session; not retried until chosen again.
    failed: HashSet<PathBuf>,
    /// Files already reported (missing / CPU decoding) this session.
    reported: HashSet<(PathBuf, &'static str)>,
    recorder: Option<Recorder>,
    taskbar_created: u32,
    menu_closed_at: Option<Instant>,
    shut_down: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static INBOX: RefCell<VecDeque<AppEvent>> = const { RefCell::new(VecDeque::new()) };
}

/// Notifications that must not be lost. While a handler holds the app, the UI
/// thread can still dispatch *sent* messages (power, display, device, settings)
/// inside our own cross-thread calls such as `Shell_NotifyIconW`; those wait
/// here and are applied as soon as the app is free.
#[derive(Clone, Copy, Debug, PartialEq)]
enum AppEvent {
    Topology,
    TopologyTimer,
    Os(OsEvent),
    Visibility,
    ThemeChanged,
    Playback,
    GifDone,
    PreviewDone,
    TaskbarCreated,
}

fn apply_event(a: &mut App, e: AppEvent) {
    match e {
        AppEvent::Topology => a.on_topology_changed(),
        AppEvent::TopologyTimer => a.rebuild_after_topology_change(),
        AppEvent::Os(e) => a.on_os_event(e),
        AppEvent::Visibility => a.on_visibility(),
        AppEvent::ThemeChanged => a.tray.set_theme_icon(tray::taskbar_is_light()),
        AppEvent::Playback => a.on_playback_events(),
        AppEvent::GifDone => a.on_gif_done(),
        AppEvent::PreviewDone => a.on_preview_done(),
        AppEvent::TaskbarCreated => {
            // Explorer restarted: re-add the icon; its desktop windows are new too.
            a.tray.add();
            a.on_topology_changed();
        }
    }
}

/// Applies queued events in order while the app is free. If it is borrowed,
/// the events stay queued: whoever holds it drains them when done.
fn drain_into<T>(cell: &RefCell<Option<T>>, queue: &RefCell<VecDeque<AppEvent>>, apply: impl Fn(&mut T, AppEvent)) {
    loop {
        let Ok(mut guard) = cell.try_borrow_mut() else { return };
        let Some(app) = guard.as_mut() else { return };
        let Some(e) = queue.borrow_mut().pop_front() else { return };
        apply(app, e);
    }
}

fn drain() {
    APP.with(|a| INBOX.with(|q| drain_into(a, q, apply_event)));
}

/// Queues `e` and applies it now if the app is free.
fn deliver(e: AppEvent) {
    INBOX.with(|q| q.borrow_mut().push_back(e));
    drain();
}

/// Runs `f` with the app, if it exists and isn't already borrowed; then
/// applies any events that arrived meanwhile.
fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    let r = APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f));
    drain();
    r
}

/// Starts the app on the current thread and runs its message loop until Quit.
pub fn run() -> windows::core::Result<()> {
    let hwnd = create_hidden_window(Some(wndproc))?;
    desktop::set_lost_notify(hwnd);
    let tray = Tray::new(hwnd)?;
    let (gif_tx, gif_rx) = channel();
    let (preview_tx, preview_rx) = channel();
    let cfg_path = paths::config_path();
    let app = App {
        hwnd,
        tray,
        cfg: Config::load(&cfg_path),
        cfg_path,
        host: None,
        monitors: Vec::new(),
        windows: HashMap::new(),
        threads: HashMap::new(),
        stats: StatsTable::default(),
        reasons: HashMap::new(),
        global: PauseReasons::default(),
        display_off: false,
        suspended: false,
        sent: HashMap::new(),
        trimmed: false,
        visibility: None,
        os: None,
        events: Arc::new(Mutex::new(VecDeque::new())),
        gif_tx,
        gif_rx,
        preview_tx,
        preview_rx,
        preview_queue: VecDeque::new(),
        preview_busy: false,
        failed: HashSet::new(),
        reported: HashSet::new(),
        recorder: None,
        taskbar_created: taskbar_created_msg(),
        menu_closed_at: None,
        shut_down: false,
    };
    APP.with(|a| *a.borrow_mut() = Some(app));
    with_app(|a| a.start());
    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if history_window::pre_translate(&msg) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // Normally already done by Quit; covers WM_QUIT from elsewhere.
    with_app(|a| a.shutdown());
    APP.with(|a| a.borrow_mut().take());
    Ok(())
}

impl App {
    fn start(&mut self) {
        // A previous crash may have left a stale frame behind the icons.
        desktop::repaint_wallpaper();
        if self.cfg.autostart {
            let _ = shell::set_autostart(true); // keep the Run entry pointing at this exe
        }
        self.refresh_monitors();
        self.apply();
        self.visibility = Some(Visibility::install(self.hwnd));
        self.os = Some(OsNotifications::register(self.hwnd));
        if !self.cfg.recent_seeded {
            // Upgrading: start the Previous wallpapers list with what's on the monitors now.
            self.cfg.seed_recent(&paths::cache_dir(), unix_now());
            self.save();
        }
        if !self.cfg.first_run_done {
            let _ = shell::ensure_start_menu_shortcut();
            self.tray.notify("Livepaper", FIRST_RUN_TEXT);
            self.cfg.first_run_done = true;
            self.save();
        }
        self.update_tooltip();
    }

    fn save(&self) {
        let _ = self.cfg.save(&self.cfg_path);
    }

    fn refresh_monitors(&mut self) {
        self.monitors = monitors::enumerate().unwrap_or_default();
    }

    fn monitor_by_number(&self, n: u32) -> Option<&MonitorInfo> {
        self.monitors.iter().find(|m| m.number == n)
    }

    /// Waits until a playback thread has processed every command sent so far.
    fn sync(h: &PlaybackHandle) {
        let (tx, rx) = channel();
        h.send(PlaybackCmd::DecoderCount(tx));
        let _ = rx.recv_timeout(QUIT_TIMEOUT);
    }

    /// Makes windows and playback threads match the monitors and the config.
    fn apply(&mut self) {
        // Report configured files that are gone.
        for m in &self.monitors {
            if let Some(f) = self.cfg.monitor(&m.id).and_then(|c| c.file.clone()) {
                if !f.exists() && self.reported.insert((f.clone(), "missing")) {
                    self.tray.notify("Livepaper", &cant_play_text(&file_name(&f)));
                }
            }
        }
        let mut plan = plan_assignments(&self.monitors, &self.cfg);
        for list in plan.values_mut() {
            list.retain(|(_, f, _)| f.exists() && !self.failed.contains(f));
        }
        plan.retain(|_, list| !list.is_empty());
        let wanted: HashMap<String, livepaper_core::geometry::Rect> = plan.values().flatten().map(|(m, _, _)| (m.id.clone(), m.rect)).collect();

        let actions = diff_threads(&self.threads.keys().copied().collect(), &plan);

        // 1. Stop threads whose GPU has nothing to play (releasing that GPU); tell the others what they keep.
        for a in actions.iter().filter_map(|x| if let ThreadAction::Quit(a) = x { Some(a) } else { None }) {
            if let Some(h) = self.threads.remove(a) {
                h.quit_and_join(QUIT_TIMEOUT);
            }
        }
        let stale: Vec<String> = self.windows.iter().filter(|(id, (_, r))| wanted.get(*id) != Some(r)).map(|(id, _)| id.clone()).collect();
        if !stale.is_empty() {
            // Detach stale windows from their threads before destroying them.
            for (a, h) in &self.threads {
                let keep: Vec<Assignment> = self.assignments_for(&plan[a]).into_iter().filter(|x| !stale.contains(&x.monitor_id)).collect();
                h.send(PlaybackCmd::Assign(keep));
                Self::sync(h);
            }
            for id in &stale {
                if let Some((w, _)) = self.windows.remove(id) {
                    desktop::destroy_monitor_window(w);
                }
            }
            desktop::repaint_wallpaper();
        }

        // 2. Create windows for monitors that need one.
        if !wanted.is_empty() && self.host.is_none() {
            self.host = desktop::attach().ok();
        }
        if let Some(host) = self.host {
            for (id, rect) in &wanted {
                if !self.windows.contains_key(id) {
                    if let Ok(w) = desktop::create_monitor_window(&host, *rect) {
                        self.windows.insert(id.clone(), (w, *rect));
                    }
                }
            }
        }
        if !wanted.is_empty() && self.host.is_none() {
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_TOPOLOGY, ATTACH_RETRY_MS, None);
            }
        }

        // 3. Start threads for GPUs that gained monitors, then hand out assignments.
        for action in actions {
            match action {
                ThreadAction::Quit(_) => {}
                ThreadAction::Spawn(adapter) => {
                    let (events, hwnd) = (self.events.clone(), SendHwnd(self.hwnd));
                    let h = playback::spawn(
                        adapter,
                        self.stats.clone(),
                        Box::new(move |e| {
                            events.lock().unwrap_or_else(|e| e.into_inner()).push_back(e);
                            let h = hwnd;
                            unsafe {
                                let _ = PostMessageW(Some(h.0), WM_PLAYBACK, WPARAM(0), LPARAM(0));
                            }
                        }),
                    );
                    self.threads.insert(adapter, h);
                }
                ThreadAction::Assign(adapter) => {
                    if let Some(h) = self.threads.get(&adapter) {
                        h.send(PlaybackCmd::Assign(self.assignments_for(&plan[&adapter])));
                    }
                }
            }
        }
        if !self.threads.is_empty() {
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_SETTLE, SETTLE_TRIM_MS, None);
            }
        }
        self.send_pauses(true);
        self.update_tooltip();
    }

    fn assignments_for(&self, list: &[(MonitorInfo, PathBuf, FitMode)]) -> Vec<Assignment> {
        list.iter()
            .filter_map(|(m, f, fit)| {
                let (w, _) = self.windows.get(&m.id)?;
                Some(Assignment { monitor_id: m.id.clone(), hwnd: SendHwnd(*w), size: m.size(), file: f.clone(), fit: *fit })
            })
            .collect()
    }

    fn reasons_for(&self, id: &str) -> PauseReasons {
        let mut r = self.reasons.get(id).copied().unwrap_or_default();
        r.insert(self.global);
        r.set(PauseReasons::USER, self.cfg.paused);
        r
    }

    /// Tells threads about pause reasons that changed (all of them when orce,
    /// e.g. after new assignments).
    fn send_pauses(&mut self, force: bool) {
        if force {
            self.sent.clear();
        }
        let mut changed = Vec::new();
        for m in &self.monitors {
            let r = self.reasons_for(&m.id);
            if self.threads.contains_key(&m.adapter) && self.sent.get(&m.id) != Some(&r) {
                changed.push((m.adapter, m.id.clone(), r));
            }
        }
        for (adapter, id, reasons) in changed {
            if let Some(h) = self.threads.get(&adapter) {
                h.send(PlaybackCmd::SetPause { monitor_id: id.clone(), reasons });
            }
            self.sent.insert(id, reasons);
        }
        self.update_trim_timer();
    }

    /// After everything has been paused for a minute, give memory back once.
    fn update_trim_timer(&mut self) {
        let playing_ids: Vec<&String> = self.windows.keys().collect();
        let all_paused = !playing_ids.is_empty() && playing_ids.iter().all(|id| !self.reasons_for(id).is_empty());
        unsafe {
            if all_paused && !self.trimmed {
                SetTimer(Some(self.hwnd), TIMER_TRIM, TRIM_AFTER_MS, None);
            } else if !all_paused {
                let _ = KillTimer(Some(self.hwnd), TIMER_TRIM);
                self.trimmed = false;
            }
        }
    }

    fn on_settle_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_SETTLE);
            let _ = K32EmptyWorkingSet(GetCurrentProcess());
        }
    }

    fn on_trim_timer(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TRIM);
            let _ = K32EmptyWorkingSet(GetCurrentProcess());
        }
        self.trimmed = true;
    }

    /// Re-checks which monitors are covered by a window or a fullscreen app.
    fn on_visibility(&mut self) {
        visibility::clear_pending();
        let snaps = visibility::snapshot_windows();
        let works: Vec<(String, livepaper_core::geometry::Rect)> = self.monitors.iter().map(|m| (m.id.clone(), m.work)).collect();
        let covered = visibility::covered_monitors(&snaps, &works);
        visibility::set_covered(!covered.is_empty());
        let fullscreen = visibility::fullscreen_app_monitor();
        for m in &self.monitors {
            let r = self.reasons.entry(m.id.clone()).or_default();
            r.set(PauseReasons::COVERED, covered.contains(&m.id));
            r.set(PauseReasons::FULLSCREEN_APP, fullscreen.as_deref() == Some(m.gdi_name.as_str()));
        }
        self.send_pauses(false);
        self.update_tooltip();
    }

    fn on_os_event(&mut self, e: OsEvent) {
        match e {
            OsEvent::Locked(on) => self.global.set(PauseReasons::LOCKED, on),
            OsEvent::DisplayOff(on) => self.display_off = on,
            OsEvent::BatterySaver(on) => self.global.set(PauseReasons::BATTERY_SAVER, on),
            OsEvent::Suspended(on) => {
                self.suspended = on;
                if !on {
                    // Devices may have been reset while asleep.
                    self.on_topology_changed();
                }
            }
        }
        self.global.set(PauseReasons::DISPLAY_OFF, self.display_off || self.suspended);
        self.send_pauses(false);
        self.update_tooltip();
    }

    fn views(&self) -> Vec<MonitorView> {
        let stats = self.stats.read().unwrap_or_else(|e| e.into_inner());
        self.monitors
            .iter()
            .map(|m| {
                let mc = self.cfg.monitor(&m.id);
                let has_file = mc.and_then(|c| c.file.as_ref()).is_some_and(|f| !self.failed.contains(f) && f.exists());
                let status = if !has_file {
                    MonitorStatus::Empty
                } else {
                    let reasons = self.reasons_for(&m.id);
                    match stats.get(&m.id) {
                        _ if !reasons.is_empty() => MonitorStatus::Paused(reasons),
                        Some(s) if s.paused.load(Ordering::Relaxed) => MonitorStatus::Paused(PauseReasons::OCCLUDED),
                        Some(s) => MonitorStatus::Playing(DecodePath::from_u8(s.decode_path.load(Ordering::Relaxed))),
                        None => MonitorStatus::Playing(DecodePath::Hardware),
                    }
                };
                let (w, h) = m.size();
                MonitorView { number: m.number, width: w, height: h, primary: m.primary, fit: mc.map(|c| c.fit).unwrap_or_default(), status }
            })
            .collect()
    }

    fn update_tooltip(&mut self) {
        let views = self.views();
        let t = ui_model::tooltip(&views, self.cfg.paused);
        self.tray.set_tooltip(&t);
        // The icon morphs between its play and pause marks; the timer runs only during the morph.
        if self.tray.set_paused(ui_model::icon_paused(&views, self.cfg.paused)) {
            unsafe {
                SetTimer(Some(self.hwnd), TIMER_ICON, tray::ANIM_FRAME_MS, None);
            }
        }
    }

    fn on_icon_timer(&mut self) {
        if !self.tray.anim_step() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), TIMER_ICON);
            }
        }
    }

    fn menu(&mut self) -> Vec<ui_model::MenuItem> {
        self.reap_recorder();
        let recording = self.recorder.as_ref().map(|r| r.mode());
        ui_model::build_menu(&self.views(), self.cfg.paused, recording, self.cfg.autostart)
    }

    /// Starts a telemetry recording. Only pauses every other monitor so their
    /// GPU work doesn't mix into the readings.
    fn start_recording(&mut self, mode: RecordMode) {
        if self.recorder.is_some() {
            return;
        }
        match Recorder::start(mode, &self.monitors, self.stats.clone(), &paths::telemetry_dir()) {
            Ok(r) => {
                self.recorder = Some(r);
                if let RecordMode::Only { monitor_index } = mode {
                    for (i, m) in self.monitors.iter().enumerate() {
                        self.reasons.entry(m.id.clone()).or_default().set(PauseReasons::TELEMETRY_ISOLATION, i != monitor_index as usize);
                    }
                    self.send_pauses(false);
                }
                unsafe {
                    SetTimer(Some(self.hwnd), TIMER_RECORDING, RECORDING_CHECK_MS, None);
                }
                self.update_tooltip();
            }
            Err(e) => self.tray.notify("Livepaper", &format!("Couldn't start recording: {e}")),
        }
    }

    fn stop_recording(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_RECORDING);
        }
        let Some(r) = self.recorder.take() else { return };
        let path = r.stop();
        for r in self.reasons.values_mut() {
            r.remove(PauseReasons::TELEMETRY_ISOLATION);
        }
        self.send_pauses(false);
        self.update_tooltip();
        if !self.shut_down {
            self.tray.notify("Livepaper", &format!("Telemetry saved: {}", file_name(&path)));
        }
    }

    /// Cleans up after a recording that stopped by itself (the 30-minute cap).
    fn reap_recorder(&mut self) {
        if self.recorder.as_ref().is_some_and(|r| r.finished()) {
            self.stop_recording();
        }
    }

    fn toggle_pause(&mut self) {
        self.cfg.paused = !self.cfg.paused;
        self.save();
        self.send_pauses(false);
        self.update_tooltip();
    }

    /// Points the given monitors at `file` (converting GIFs first).
    fn set_file(&mut self, ids: Vec<String>, file: PathBuf) {
        self.failed.remove(&file);
        if is_gif(&file) {
            self.tray.notify("Livepaper", CONVERTING_TEXT);
            let tx = self.gif_tx.clone();
            let hwnd = SendHwnd(self.hwnd);
            std::thread::spawn(move || {
                let _mf = livepaper_core::media::MfRuntime::start();
                let result = gif::convert_gif(&file, &paths::cache_dir()).map_err(|e| e.to_string());
                let _ = tx.send(GifDone { monitor_ids: ids, gif: file, result });
                let h = hwnd;
                unsafe {
                    let _ = PostMessageW(Some(h.0), WM_GIF_DONE, WPARAM(0), LPARAM(0));
                }
            });
            return;
        }
        self.assign(ids, &file, None);
    }

    /// Points the monitors at a playable `file` and puts it first in the history. For a GIF,
    /// `file` is its converted MP4 and `gif` the file the user chose.
    fn assign(&mut self, ids: Vec<String>, file: &Path, gif: Option<&Path>) {
        for id in ids {
            self.cfg.monitor_entry(&id).file = Some(file.to_owned());
        }
        let chosen = gif.unwrap_or(file);
        history::touch(&mut self.cfg.recent, chosen, gif.map(|_| file), unix_now());
        self.save();
        self.apply();
        self.queue_preview(chosen);
        self.refresh_history_window();
    }

    fn on_gif_done(&mut self) {
        while let Ok(d) = self.gif_rx.try_recv() {
            match d.result {
                Ok(mp4) => self.assign(d.monitor_ids, &mp4, Some(&d.gif)),
                Err(e) => self.tray.notify("Livepaper", &couldnt_convert_text(&file_name(&d.gif), &e)),
            }
        }
    }

    fn on_playback_events(&mut self) {
        let events: Vec<PlaybackEvent> = self.events.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
        let mut reapply = false;
        for e in events {
            match e {
                PlaybackEvent::Error { file, .. } => {
                    if self.failed.insert(file.clone()) {
                        self.tray.notify("Livepaper", &cant_play_text(&file_name(&file)));
                        reapply = true;
                    }
                    if forget_failed(&mut self.cfg.recent, &file) {
                        self.save();
                        self.refresh_history_window();
                    }
                }
                PlaybackEvent::DecodePath { monitor_id, file, path } => {
                    if path != DecodePath::Hardware && self.reported.insert((file.clone(), "cpu")) {
                        let n = self.monitors.iter().find(|m| m.id == monitor_id).map(|m| m.number).unwrap_or(0);
                        self.tray.notify("Livepaper", &cpu_decode_text(n, &file_name(&file)));
                    }
                }
            }
        }
        if reapply {
            self.apply();
        }
        self.update_tooltip();
    }

    /// Monitors, GPUs or Explorer's desktop may have changed. Windows sends several
    /// events per switch, so wait until they settle (each event restarts the delay).
    pub fn on_topology_changed(&mut self) {
        unsafe {
            SetTimer(Some(self.hwnd), TIMER_TOPOLOGY, TOPOLOGY_DEBOUNCE_MS, None);
        }
    }

    /// Re-reads monitors, re-finds Explorer's desktop window and rebuilds every
    /// monitor window, then lets [App::apply] start, stop and re-assign threads.
    fn rebuild_after_topology_change(&mut self) {
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_TOPOLOGY);
        }
        if self.shut_down {
            return;
        }
        let monitors = monitors::enumerate().unwrap_or_default();
        let host = desktop::attach().ok();
        let alive = self.windows.values().all(|(w, _)| unsafe { IsWindow(Some(*w)).as_bool() });
        let worker = |h: Option<desktop::DesktopHost>| h.map(|h| h.worker.0 as isize);
        if !needs_rebuild(&self.monitors, &monitors, worker(self.host), worker(host), alive) {
            return; // e.g. a USB device was plugged in: nothing to redo
        }
        // Detach every window from its thread before destroying it.
        for h in self.threads.values() {
            h.send(PlaybackCmd::Assign(Vec::new()));
            Self::sync(h);
        }
        let had_windows = !self.windows.is_empty();
        for (_, (w, _)) in self.windows.drain() {
            desktop::destroy_monitor_window(w);
        }
        self.monitors = monitors;
        self.host = host;
        // The Previous wallpapers window was for a monitor that's gone.
        if let Some(Target::Monitor(n)) = history_window::target()
            && self.monitor_by_number(n).is_none()
        {
            history_window::close();
        }
        if had_windows {
            desktop::repaint_wallpaper();
        }
        self.apply();
        self.on_visibility();
    }

    /// The Previous wallpapers window's items for `target`, most recent first. Files that
    /// no longer exist are left out (and kept in the history).
    fn history_items(&self, target: &Target) -> Vec<ItemView> {
        let now = unix_now();
        let cache = paths::cache_dir();
        let on_screen: Vec<PathBuf> = history_ids(target, &self.monitors).iter().filter_map(|id| self.cfg.monitor(id)?.file.clone()).collect();
        history::visible(&self.cfg.recent, Path::exists)
            .into_iter()
            .map(|e| ItemView {
                name: file_name(&e.file),
                is_gif: is_gif(&e.file),
                size: e.size,
                last_used: history_window::last_used_label(e.last_used, now),
                playing: on_screen.iter().any(|f| history::find_playing(std::slice::from_ref(&e), f).is_some()),
                preview: preview::preview_path(preview_source(&e), &cache).ok().filter(|p| p.exists()),
                file: e.file,
            })
            .collect()
    }

    /// Shows the history's current state in the window, if it's open.
    fn refresh_history_window(&self) {
        if let Some(t) = history_window::target() {
            history_window::update(self.history_items(&t));
        }
    }

    /// Before the window opens: deletes previews no entry uses, and queues the missing ones.
    fn prepare_history(&mut self) {
        let cache = paths::cache_dir();
        let keep: HashSet<PathBuf> = self.cfg.recent.iter().filter_map(|e| preview::preview_path(preview_source(e), &cache).ok()).collect();
        if let Ok(dir) = std::fs::read_dir(cache.join("previews")) {
            for f in dir.flatten().map(|d| d.path()) {
                // A `.part` may be a preview being written right now; make_preview clears stale ones.
                if f.extension().is_some_and(|x| x.eq_ignore_ascii_case("mp4")) && !keep.contains(&f) {
                    let _ = std::fs::remove_file(&f);
                }
            }
        }
        let files: Vec<PathBuf> = history::visible(&self.cfg.recent, Path::exists).into_iter().map(|e| e.file).collect();
        for f in files {
            self.queue_preview(&f);
        }
    }

    /// Queues the preview of a history entry unless it (and the video's size) exists already.
    fn queue_preview(&mut self, file: &Path) {
        let Some(e) = self.cfg.recent.iter().find(|e| history::same_path(&e.file, file)) else { return };
        let src = preview_source(e).to_owned();
        let made = e.size.is_some() && preview::preview_path(&src, &paths::cache_dir()).is_ok_and(|p| p.exists());
        if made || !src.exists() || self.preview_queue.iter().any(|(f, _)| history::same_path(f, file)) {
            return;
        }
        self.preview_queue.push_back((file.to_owned(), src));
        self.start_next_preview();
    }

    /// Makes the next queued preview on a thread of its own, which ends when it's done.
    fn start_next_preview(&mut self) {
        if self.preview_busy {
            return;
        }
        let Some((file, src)) = self.preview_queue.pop_front() else { return };
        self.preview_busy = true;
        let tx = self.preview_tx.clone();
        let hwnd = SendHwnd(self.hwnd);
        std::thread::spawn(move || {
            let result = {
                let _mf = livepaper_core::media::MfRuntime::start();
                preview::make_preview(&src, &paths::cache_dir())
            };
            let _ = tx.send(PreviewDone { file, result });
            let h = hwnd;
            unsafe {
                let _ = PostMessageW(Some(h.0), WM_PREVIEW_DONE, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn on_preview_done(&mut self) {
        let mut any = false;
        while let Ok(d) = self.preview_rx.try_recv() {
            self.preview_busy = false;
            if let Ok(made) = d.result
                && let Some(e) = self.cfg.recent.iter_mut().find(|e| history::same_path(&e.file, &d.file))
            {
                e.size = Some(made.native);
                any = true;
            }
        }
        if any {
            self.save();
            self.refresh_history_window();
        }
        self.start_next_preview();
    }

    /// What the user did in the Previous wallpapers window (all but Choose and Closed,
    /// which are handled without the app borrowed).
    fn on_history_event(&mut self, ev: WindowEvent) {
        match ev {
            WindowEvent::Pick(file) => self.pick_from_history(file),
            WindowEvent::Remove(file) => {
                let Some(e) = self.cfg.recent.iter().find(|e| history::same_path(&e.file, &file)).cloned() else { return };
                if let Ok(p) = preview::preview_path(preview_source(&e), &paths::cache_dir()) {
                    let _ = std::fs::remove_file(p);
                }
                history::remove(&mut self.cfg.recent, &file);
                self.save();
                self.refresh_history_window();
            }
            WindowEvent::ShowInFolder(file) => shell::show_in_folder(&file),
            WindowEvent::ViewChanged(v) => {
                self.cfg.ui.history_view = v;
                self.save();
            }
            WindowEvent::ChooseFile | WindowEvent::Closed => {}
        }
    }

    /// Applies `file` to the monitors the window is for.
    fn pick_from_history(&mut self, file: PathBuf) {
        let Some(target) = history_window::target() else { return };
        let ids = history_ids(&target, &self.monitors);
        if !ids.is_empty() {
            self.set_file(ids, file);
        }
    }

    fn handle(&mut self, cmd: MenuCmd) -> Option<PendingUi> {
        match cmd {
            MenuCmd::ChooseFile(n) => return self.monitor_by_number(n).map(|m| PendingUi::History(Target::Monitor(n), m.work)),
            MenuCmd::SameFileAll => {
                let primary = self.monitors.iter().find(|m| m.primary).or(self.monitors.first());
                return primary.map(|m| PendingUi::History(Target::All, m.work));
            }
            MenuCmd::SetFit(n, fit) => {
                if let Some(id) = self.monitor_by_number(n).map(|m| m.id.clone()) {
                    self.cfg.monitor_entry(&id).fit = fit;
                    self.save();
                    self.apply();
                }
            }
            MenuCmd::Clear(n) => {
                if let Some(id) = self.monitor_by_number(n).map(|m| m.id.clone()) {
                    self.cfg.monitor_entry(&id).file = None;
                    self.save();
                    self.apply();
                }
            }
            MenuCmd::TogglePause => self.toggle_pause(),
            MenuCmd::ToggleAutostart => {
                let on = !self.cfg.autostart;
                if shell::set_autostart(on).is_ok() {
                    self.cfg.autostart = on;
                    self.save();
                }
            }
            MenuCmd::OpenTelemetryFolder => shell::open_folder(&paths::telemetry_dir()),
            MenuCmd::RecordAll => self.start_recording(RecordMode::All),
            MenuCmd::RecordOnly(n) => {
                if let Some(i) = self.monitors.iter().position(|m| m.number == n) {
                    self.start_recording(RecordMode::Only { monitor_index: i as u16 });
                }
            }
            MenuCmd::RecordStop => self.stop_recording(),
            MenuCmd::Quit => self.shutdown(),
        }
        None
    }

    /// Clean exit: stop playback, remove our windows, restore the normal
    /// wallpaper, remove the tray icon, end the message loop.
    pub fn shutdown(&mut self) {
        if self.shut_down {
            return;
        }
        self.shut_down = true;
        history_window::close();
        self.stop_recording();
        self.visibility = None;
        self.os = None;
        for (_, h) in self.threads.drain() {
            h.quit_and_join(QUIT_TIMEOUT);
        }
        for (_, (w, _)) in self.windows.drain() {
            desktop::destroy_monitor_window(w);
        }
        desktop::repaint_wallpaper();
        self.tray.remove();
        unsafe { PostQuitMessage(0) };
    }
}

/// A window to open once the app is no longer borrowed.
enum PendingUi {
    /// The Previous wallpapers window, centred in this work area.
    History(Target, livepaper_core::geometry::Rect),
}

/// Shows the tray menu (outside any borrow) and carries out the choice.
fn show_menu_and_handle(hwnd: HWND) {
    let Some(items) = with_app(|a| a.menu()) else { return };
    let cmd = tray::show_menu(hwnd, &items);
    with_app(|a| a.menu_closed_at = Some(Instant::now()));
    let Some(cmd) = cmd else { return };
    let Some(Some(pending)) = with_app(|a| a.handle(cmd)) else { return };
    match pending {
        PendingUi::History(target, work) => open_history(hwnd, target, work),
    }
}

/// Opens (or retargets) the Previous wallpapers window. Creating it sends messages, so
/// the app isn't borrowed meanwhile.
fn open_history(hwnd: HWND, target: Target, work: livepaper_core::geometry::Rect) {
    let Some((items, view)) = with_app(|a| {
        a.prepare_history();
        (a.history_items(&target), a.cfg.ui.history_view)
    }) else {
        return;
    };
    let _ = history_window::open(target, work, items, view, Box::new(move |e| on_window_event(hwnd, e)));
}

/// An event from the Previous wallpapers window. It can arrive while the app is borrowed
/// (the app closes the window), so Closed needs nothing from it.
fn on_window_event(hwnd: HWND, ev: WindowEvent) {
    match ev {
        WindowEvent::Closed => unsafe {
            // Give back the window's memory (image lists, decoders) once, as after setup.
            SetTimer(Some(hwnd), TIMER_SETTLE, SETTLE_TRIM_MS, None);
        },
        WindowEvent::ChooseFile => {
            let Some(target) = history_window::target() else { return };
            let title = match target {
                Target::Monitor(n) => format!("Choose a video for Monitor {n}"),
                Target::All => "Choose a video for all monitors".to_owned(),
            };
            if let Some(file) = tray::choose_file(history_window::hwnd().unwrap_or(hwnd), &title) {
                with_app(|a| a.pick_from_history(file));
            }
        }
        ev => {
            with_app(|a| a.on_history_event(ev));
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            // NOTIFYICON_VERSION_4: the event is in the low word of lParam.
            match (lp.0 & 0xFFFF) as u32 {
                NIN_SELECT => {
                    with_app(|a| a.toggle_pause());
                }
                // Keyboard Enter/Space on the icon, or a right-click / menu key: show the menu.
                NIN_KEYSELECT | WM_CONTEXTMENU => {
                    // Enter can arrive twice; ignore a repeat right after the menu closed.
                    let recent = with_app(|a| a.menu_closed_at.is_some_and(|t| t.elapsed() < Duration::from_millis(300))).unwrap_or(false);
                    if !recent {
                        show_menu_and_handle(hwnd);
                    }
                }
                WM_MOUSEMOVE => {
                    with_app(|a| a.update_tooltip());
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_SHOW_MENU => {
            show_menu_and_handle(hwnd);
            LRESULT(0)
        }
        WM_PLAYBACK => {
            deliver(AppEvent::Playback);
            LRESULT(0)
        }
        WM_PREVIEW_DONE => {
            deliver(AppEvent::PreviewDone);
            LRESULT(0)
        }
        WM_GIF_DONE => {
            deliver(AppEvent::GifDone);
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            let area = if lp.0 != 0 { unsafe { windows::core::PCWSTR(lp.0 as *const u16).to_string().unwrap_or_default() } } else { String::new() };
            if area == "ImmersiveColorSet" {
                deliver(AppEvent::ThemeChanged);
            }
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            deliver(AppEvent::Topology);
            LRESULT(0)
        }
        WM_DEVICECHANGE => {
            if wp.0 == DBT_DEVNODES_CHANGED {
                deliver(AppEvent::Topology);
            }
            LRESULT(1)
        }
        WM_VISIBILITY => {
            deliver(AppEvent::Visibility);
            LRESULT(0)
        }
        WM_DESKTOP_LOST => {
            deliver(AppEvent::Topology);
            LRESULT(0)
        }
        WM_WTSSESSION_CHANGE_ => {
            if let Some(e) = parse_session_change(wp.0) {
                deliver(AppEvent::Os(e));
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            let e = if wp.0 as u32 == PBT_POWERSETTINGCHANGE { unsafe { power_setting_from_lparam(lp.0) } } else { parse_power_broadcast(wp.0 as u32) };
            if let Some(e) = e {
                deliver(AppEvent::Os(e));
            }
            LRESULT(1)
        }
        WM_TIMER if wp.0 == TIMER_RECORDING => {
            with_app(|a| a.reap_recorder());
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_TRIM => {
            with_app(|a| a.on_trim_timer());
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_SETTLE => {
            with_app(|a| a.on_settle_timer());
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_ICON => {
            with_app(|a| a.on_icon_timer());
            LRESULT(0)
        }
        WM_TIMER if wp.0 == TIMER_TOPOLOGY => {
            deliver(AppEvent::TopologyTimer);
            LRESULT(0)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wp.0 != 0 {
                with_app(|a| a.shutdown());
            }
            LRESULT(0)
        }
        _ => {
            let tc = with_app(|a| a.taskbar_created).unwrap_or(0);
            if tc != 0 && msg == tc {
                deliver(AppEvent::TaskbarCreated);
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_wait_while_app_is_busy() {
        let cell: RefCell<Option<Vec<AppEvent>>> = RefCell::new(Some(Vec::new()));
        let queue = RefCell::new(VecDeque::new());
        let apply = |v: &mut Vec<AppEvent>, e: AppEvent| v.push(e);
        {
            // A handler holds the app (e.g. inside Shell_NotifyIcon) when a sent message arrives.
            let _busy = cell.borrow_mut();
            queue.borrow_mut().push_back(AppEvent::Os(OsEvent::DisplayOff(false)));
            queue.borrow_mut().push_back(AppEvent::Topology);
            drain_into(&cell, &queue, apply);
        }
        assert_eq!(cell.borrow().as_ref().unwrap().len(), 0, "applied while busy");
        drain_into(&cell, &queue, apply);
        assert_eq!(cell.borrow().as_ref().unwrap(), &vec![AppEvent::Os(OsEvent::DisplayOff(false)), AppEvent::Topology]);
        assert!(queue.borrow().is_empty());
    }

    #[test]
    fn events_delivered_during_apply_are_not_lost() {
        let cell: RefCell<Option<Vec<AppEvent>>> = RefCell::new(Some(Vec::new()));
        let queue = RefCell::new(VecDeque::from([AppEvent::Topology]));
        drain_into(&cell, &queue, |v, e| {
            v.push(e);
            if e == AppEvent::Topology {
                // A nested sent message during this handler.
                queue.borrow_mut().push_back(AppEvent::Visibility);
                drain_into(&cell, &queue, |_, _| panic!("re-entered the app"));
            }
        });
        assert_eq!(cell.borrow().as_ref().unwrap(), &vec![AppEvent::Topology, AppEvent::Visibility]);
    }

    fn mon(id: &str, number: u32) -> MonitorInfo {
        let rect = livepaper_core::geometry::Rect { left: 0, top: 0, right: 1920, bottom: 1080 };
        MonitorInfo {
            id: id.into(),
            gdi_name: format!("\\\\.\\DISPLAY{number}"),
            rect,
            work: rect,
            primary: number == 1,
            adapter: AdapterId(1),
            adapter_name: "GPU".into(),
            number,
            refresh_hz: 60,
        }
    }

    #[test]
    fn history_ids_follow_the_target() {
        let ms = vec![mon("A", 1), mon("B", 2)];
        assert_eq!(history_ids(&Target::Monitor(2), &ms), vec!["B".to_string()]);
        assert_eq!(history_ids(&Target::All, &ms), vec!["A".to_string(), "B".to_string()]);
        assert!(history_ids(&Target::Monitor(3), &ms).is_empty());
    }

    #[test]
    fn playback_error_removes_history_entry() {
        use livepaper_core::history::{RecentEntry, touch};
        let mut recent: Vec<RecentEntry> = Vec::new();
        touch(&mut recent, Path::new(r"C:\g\x.gif"), Some(Path::new(r"C:\cache\h.mp4")), 1);
        touch(&mut recent, Path::new(r"C:\v\a.mp4"), None, 2);
        assert!(forget_failed(&mut recent, Path::new(r"C:\Cache\H.mp4")));
        assert_eq!(recent.len(), 1);
        assert!(forget_failed(&mut recent, Path::new(r"C:\v\a.mp4")));
        assert!(recent.is_empty());
        assert!(!forget_failed(&mut recent, Path::new(r"C:\v\a.mp4")));
    }

    #[test]
    fn notification_copy() {
        assert_eq!(cant_play_text("a.mkv"), "Can't play this file: a.mkv. Try an MP4 (H.264) video.");
        assert_eq!(couldnt_convert_text("b.gif", "no frames"), "Couldn't convert b.gif: no frames");
        assert_eq!(cpu_decode_text(2, "c.mp4"), "Monitor 2 is decoding c.mp4 on the CPU. Re-encode it to H.264 so your GPU can decode it.");
    }
}
