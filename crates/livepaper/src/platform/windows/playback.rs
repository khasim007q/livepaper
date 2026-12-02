//! One playback thread per GPU: decodes, and presents only when a frame is due.
//!
//! The thread sleeps on a high-resolution waitable timer armed for the next due
//! frame, and on events otherwise. With nothing to play (or everything paused)
//! it waits on events only: no timer, no decoding, no presents.

use super::decoder::{DecodePath, DecodedFrame, Decoder};
use super::gpu::{GpuKind, create_gpu};
use super::monitors::AdapterId;
use super::presenter::{PresentResult, Presenter};
use crate::ui_model::PauseReasons;
use livepaper_core::config::FitMode;
use livepaper_core::frame_clock::{FrameClock, FrameDecision};
use livepaper_core::media::MfRuntime;
use std::collections::{HashMap, HashSet};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, HWND, WAIT_OBJECT_0};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIFactory2};
use windows::Win32::System::Threading::*;
use windows::core::Interface;

/// An HWND that may be handed to the playback thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendHwnd(pub HWND);
unsafe impl Send for SendHwnd {}

pub struct Assignment {
    pub monitor_id: String,
    pub hwnd: SendHwnd,
    pub size: (u32, u32),
    pub file: PathBuf,
    pub fit: FitMode,
}

pub enum PlaybackCmd {
    /// The complete set of monitors this thread should drive (replaces the previous set).
    Assign(Vec<Assignment>),
    SetPause { monitor_id: String, reasons: PauseReasons },
    Quit,
    /// Replies with the number of open decoders (diagnostics/tests).
    DecoderCount(Sender<usize>),
}

/// Live per-monitor numbers, read by the tray and the telemetry recorder.
#[derive(Default, Debug)]
pub struct MonitorStats {
    pub video_pos_us: AtomicI64,
    pub loop_no: AtomicU32,
    pub presented: AtomicU64,
    pub dropped: AtomicU64,
    pub paused: AtomicBool,
    pub decode_path: AtomicU8,
    /// Changes whenever the monitor's file changes.
    pub file_gen: AtomicU32,
    pub adapter: AtomicI64,
    pub file: RwLock<Option<PathBuf>>,
}

pub type StatsTable = Arc<RwLock<HashMap<String, Arc<MonitorStats>>>>;

pub enum PlaybackEvent {
    DecodePath { monitor_id: String, file: PathBuf, path: DecodePath },
    Error { monitor_id: String, file: PathBuf, error: String },
}

struct OwnedHandle(HANDLE);
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

pub struct PlaybackHandle {
    tx: Sender<PlaybackCmd>,
    wake: Arc<OwnedHandle>,
    done: Receiver<()>,
    thread: Option<std::thread::JoinHandle<()>>,
    warp: Arc<AtomicBool>,
}

impl PlaybackHandle {
    pub fn send(&self, cmd: PlaybackCmd) {
        if self.tx.send(cmd).is_ok() {
            unsafe {
                let _ = SetEvent(self.wake.0);
            }
        }
    }

    /// Asks the thread to stop and waits up to `timeout`. Returns false if it didn't stop in time.
    pub fn quit_and_join(mut self, timeout: Duration) -> bool {
        self.send(PlaybackCmd::Quit);
        let ok = self.done.recv_timeout(timeout).is_ok();
        if let Some(t) = self.thread.take() {
            if ok {
                let _ = t.join();
            }
        }
        ok
    }

    /// True if this GPU fell back to WARP (CPU rendering).
    pub fn uses_warp(&self) -> bool {
        self.warp.load(Ordering::Relaxed)
    }

    /// Kernel + user CPU time of the playback thread, in 100 ns units.
    pub fn cpu_time_100ns(&self) -> u64 {
        let Some(t) = &self.thread else { return 0 };
        let h = HANDLE(t.as_raw_handle());
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetThreadTimes(h, &mut c, &mut e, &mut k, &mut u) }.is_err() {
            return 0;
        }
        let v = |f: FILETIME| ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64;
        v(k) + v(u)
    }
}

/// Starts the playback thread for one GPU.
pub fn spawn(adapter: AdapterId, stats: StatsTable, notify: Box<dyn Fn(PlaybackEvent) + Send>) -> PlaybackHandle {
    let (tx, rx) = channel();
    let (done_tx, done) = channel();
    let wake = Arc::new(OwnedHandle(unsafe { CreateEventW(None, false, false, None) }.expect("CreateEventW")));
    let warp = Arc::new(AtomicBool::new(false));
    let (w2, warp2) = (wake.clone(), warp.clone());
    let thread = std::thread::Builder::new()
        .name(format!("livepaper-playback-{:x}", adapter.0))
        .spawn(move || {
            run(adapter, rx, w2, stats, notify, warp2);
            let _ = done_tx.send(());
        })
        .expect("spawn playback thread");
    PlaybackHandle { tx, wake, done, thread: Some(thread), warp }
}

struct Mon {
    hwnd: SendHwnd,
    size: (u32, u32),
    fit: FitMode,
    file: PathBuf,
    presenter: Option<Presenter>,
    reasons: PauseReasons,
    occluded: bool,
    stats: Arc<MonitorStats>,
    reported_path: bool,
}

impl Mon {
    fn paused(&self) -> bool {
        !self.reasons.is_empty() || self.occluded
    }
}

struct Dec {
    decoder: Decoder,
    clock: FrameClock,
    cur: Option<DecodedFrame>,
    next: Option<DecodedFrame>,
    /// `next` belongs to the following loop.
    next_wraps: bool,
    /// Length of one loop, learned at the first end of stream.
    loop_len: i64,
    frames_this_loop: u64,
    loop_no: u32,
    /// A one-frame video that has been shown: nothing more to do.
    is_static: bool,
    static_shown: bool,
    failed: bool,
}

struct State {
    gpu: super::gpu::Gpu,
    mons: HashMap<String, Mon>,
    decs: HashMap<PathBuf, Dec>,
    stats: StatsTable,
    notify: Box<dyn Fn(PlaybackEvent) + Send>,
    start: Instant,
}

fn now_us(start: Instant) -> i64 {
    start.elapsed().as_micros() as i64
}

fn run(adapter: AdapterId, rx: Receiver<PlaybackCmd>, wake: Arc<OwnedHandle>, stats: StatsTable, notify: Box<dyn Fn(PlaybackEvent) + Send>, warp: Arc<AtomicBool>) {
    let Ok(_mf) = MfRuntime::start() else { return };
    let Ok(gpu) = create_gpu(adapter) else { return };
    warp.store(gpu.kind == GpuKind::Warp, Ordering::Relaxed);
    let timer = match unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) } {
        Ok(t) => OwnedHandle(t),
        Err(_) => OwnedHandle(unsafe { CreateWaitableTimerW(None, false, None) }.expect("waitable timer")),
    };
    // DXGI signals this event when a window's occlusion status changes.
    let occl_event = OwnedHandle(unsafe { CreateEventW(None, false, false, None) }.expect("CreateEventW"));
    let factory: Option<IDXGIFactory2> = gpu.device.cast::<IDXGIDevice>().ok().and_then(|d| unsafe { d.GetAdapter().ok()?.GetParent().ok() });
    let occl_cookie = factory.as_ref().and_then(|f| unsafe { f.RegisterOcclusionStatusEvent(occl_event.0).ok() });

    let mut st = State { gpu, mons: HashMap::new(), decs: HashMap::new(), stats, notify, start: Instant::now() };
    'outer: loop {
        // Drain commands.
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                PlaybackCmd::Quit => break 'outer,
                PlaybackCmd::Assign(list) => st.assign(list),
                PlaybackCmd::SetPause { monitor_id, reasons } => st.set_pause(&monitor_id, reasons),
                PlaybackCmd::DecoderCount(reply) => {
                    let _ = reply.send(st.decs.len());
                }
            }
        }
        let next_wake = st.step();
        match next_wake {
            Some(t) => {
                let rel_100ns = ((t - now_us(st.start)).max(0) * 10).max(1);
                let due = -rel_100ns;
                unsafe {
                    let _ = SetWaitableTimer(timer.0, &due, 0, None, None, false);
                }
            }
            None => unsafe {
                let _ = CancelWaitableTimer(timer.0);
            },
        }
        let handles = [wake.0, timer.0, occl_event.0];
        let r = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if r.0 == WAIT_OBJECT_0.0 + 2 {
            // Visibility may have returned: try presenting again.
            for m in st.mons.values_mut() {
                m.occluded = false;
            }
            st.refresh_decoder_pauses();
        }
    }
    if let (Some(f), Some(c)) = (factory, occl_cookie) {
        unsafe { f.UnregisterOcclusionStatus(c) };
    }
    // Remove our stats entries so the tray stops reporting these monitors.
    let ids: Vec<String> = st.mons.keys().cloned().collect();
    let mut table = st.stats.write().unwrap_or_else(|e| e.into_inner());
    for id in ids {
        table.remove(&id);
    }
}

impl State {
    fn assign(&mut self, list: Vec<Assignment>) {
        let keep: HashSet<String> = list.iter().map(|a| a.monitor_id.clone()).collect();
        let gone: Vec<String> = self.mons.keys().filter(|k| !keep.contains(*k)).cloned().collect();
        {
            let mut table = self.stats.write().unwrap_or_else(|e| e.into_inner());
            for id in &gone {
                self.mons.remove(id);
                table.remove(id);
            }
        }
        for a in list {
            let same_target = self.mons.get(&a.monitor_id).is_some_and(|m| m.hwnd == a.hwnd && m.size == a.size);
            if same_target {
                let m = self.mons.get_mut(&a.monitor_id).unwrap();
                m.fit = a.fit;
                if m.file != a.file {
                    m.file = a.file.clone();
                    m.reported_path = false;
                    m.stats.file_gen.fetch_add(1, Ordering::Relaxed);
                    *m.stats.file.write().unwrap_or_else(|e| e.into_inner()) = Some(a.file);
                }
                continue;
            }
            let stats = self
                .stats
                .write()
                .unwrap_or_else(|e| e.into_inner())
                .entry(a.monitor_id.clone())
                .or_insert_with(|| Arc::new(MonitorStats::default()))
                .clone();
            stats.adapter.store(self.gpu.adapter.0, Ordering::Relaxed);
            stats.file_gen.fetch_add(1, Ordering::Relaxed);
            *stats.file.write().unwrap_or_else(|e| e.into_inner()) = Some(a.file.clone());
            let presenter = match Presenter::for_hwnd(&self.gpu, a.hwnd.0, a.size, false) {
                Ok(p) => Some(p),
                Err(e) => {
                    (self.notify)(PlaybackEvent::Error { monitor_id: a.monitor_id.clone(), file: a.file.clone(), error: e.message() });
                    None
                }
            };
            let reasons = self.mons.get(&a.monitor_id).map(|m| m.reasons).unwrap_or_default();
            self.mons.insert(
                a.monitor_id,
                Mon { hwnd: a.hwnd, size: a.size, fit: a.fit, file: a.file, presenter, reasons, occluded: false, stats, reported_path: false },
            );
        }
        // Close decoders no monitor uses; open new ones.
        let wanted: HashSet<PathBuf> = self.mons.values().map(|m| m.file.clone()).collect();
        self.decs.retain(|f, _| wanted.contains(f));
        for file in wanted {
            if self.decs.contains_key(&file) {
                continue;
            }
            let max_out = self
                .mons
                .values()
                .filter(|m| m.file == file)
                .fold((0, 0), |acc, m| (acc.0.max(m.size.0), acc.1.max(m.size.1)));
            match Decoder::open(&file, &self.gpu, max_out, false) {
                Ok(decoder) => {
                    let now = now_us(self.start);
                    self.decs.insert(
                        file.clone(),
                        Dec {
                            decoder,
                            clock: FrameClock::new(now),
                            cur: None,
                            next: None,
                            next_wraps: false,
                            loop_len: 0,
                            frames_this_loop: 0,
                            loop_no: 0,
                            is_static: false,
                            static_shown: false,
                            failed: false,
                        },
                    );
                }
                Err(e) => {
                    for (id, m) in self.mons.iter_mut().filter(|(_, m)| m.file == file) {
                        (self.notify)(PlaybackEvent::Error { monitor_id: id.clone(), file: file.clone(), error: e.to_string() });
                        if let Some(p) = &mut m.presenter {
                            let _ = p.fill([0.0, 0.0, 0.0, 1.0]);
                            let _ = p.present();
                        }
                    }
                }
            }
        }
        // Report non-hardware decode paths once per monitor and file.
        for (id, m) in self.mons.iter_mut() {
            if let Some(d) = self.decs.get(&m.file) {
                let path = d.decoder.path();
                m.stats.decode_path.store(path as u8, Ordering::Relaxed);
                if !m.reported_path && path != DecodePath::Hardware {
                    (self.notify)(PlaybackEvent::DecodePath { monitor_id: id.clone(), file: m.file.clone(), path });
                }
                m.reported_path = true;
            }
        }
        self.refresh_decoder_pauses();
    }

    fn set_pause(&mut self, id: &str, reasons: PauseReasons) {
        if let Some(m) = self.mons.get_mut(id) {
            m.reasons = reasons;
            m.stats.paused.store(m.paused(), Ordering::Relaxed);
        }
        self.refresh_decoder_pauses();
    }

    /// A decoder's clock runs only while at least one of its monitors is unpaused.
    fn refresh_decoder_pauses(&mut self) {
        let now = now_us(self.start);
        for (file, d) in self.decs.iter_mut() {
            let any_active = self.mons.values().any(|m| &m.file == file && !m.paused());
            if any_active && d.clock.is_paused() {
                d.clock.resume(now);
            } else if !any_active && !d.clock.is_paused() {
                d.clock.pause(now);
            }
        }
        for m in self.mons.values() {
            m.stats.paused.store(m.paused(), Ordering::Relaxed);
        }
    }

    /// Presents every frame that is due. Returns when the next frame is due, if any.
    fn step(&mut self) -> Option<i64> {
        let mut wake: Option<i64> = None;
        let files: Vec<PathBuf> = self.decs.keys().cloned().collect();
        for file in files {
            if let Some(t) = self.step_decoder(&file) {
                wake = Some(wake.map_or(t, |w: i64| w.min(t)));
            }
        }
        wake
    }

    fn step_decoder(&mut self, file: &Path) -> Option<i64> {
        let start = self.start;
        loop {
            let d = self.decs.get_mut(file)?;
            if d.failed || d.clock.is_paused() || (d.is_static && d.static_shown) {
                return None;
            }
            if d.cur.is_none() {
                d.cur = match d.read() {
                    Ok(f) => f,
                    Err(_) => {
                        d.failed = true;
                        return None;
                    }
                };
                d.cur.as_ref()?;
            }
            if d.next.is_none() && !d.is_static {
                match d.read_ahead() {
                    Ok(()) => {}
                    Err(_) => {
                        d.failed = true;
                        return None;
                    }
                }
            }
            let cur_pts = d.cur.as_ref().unwrap().pts_us;
            let next_pts = d.next.as_ref().map(|n| n.pts_us + if d.next_wraps { d.loop_len } else { 0 });
            let now = now_us(start);
            match d.clock.decide(now, cur_pts, next_pts) {
                FrameDecision::WaitUntil(t) => return Some(t),
                FrameDecision::Drop => {
                    let loop_no = d.loop_no;
                    d.advance();
                    for m in self.mons.values().filter(|m| m.file == file && !m.paused()) {
                        m.stats.dropped.fetch_add(1, Ordering::Relaxed);
                        m.stats.loop_no.store(loop_no, Ordering::Relaxed);
                    }
                }
                FrameDecision::Present => {
                    let frame = d.cur.take().unwrap();
                    let size = d.decoder.size();
                    let loop_no = d.loop_no;
                    if d.is_static {
                        d.static_shown = true;
                    }
                    let mut occluded_any = false;
                    for m in self.mons.values_mut().filter(|m| m.file == file && !m.paused()) {
                        let Some(p) = &mut m.presenter else { continue };
                        if p.draw(&frame, size, m.fit).is_err() {
                            continue;
                        }
                        match p.present() {
                            Ok(PresentResult::Shown) => {
                                m.stats.presented.fetch_add(1, Ordering::Relaxed);
                            }
                            Ok(PresentResult::Occluded) => {
                                m.occluded = true;
                                occluded_any = true;
                            }
                            Err(_) => {}
                        }
                        m.stats.video_pos_us.store(frame.pts_us, Ordering::Relaxed);
                        m.stats.loop_no.store(loop_no, Ordering::Relaxed);
                    }
                    let d = self.decs.get_mut(file)?;
                    if d.is_static {
                        // Keep the frame: it is the picture until something changes.
                        d.cur = Some(frame);
                        return None;
                    }
                    d.cur = Some(frame);
                    d.advance();
                    if occluded_any {
                        self.refresh_decoder_pauses();
                    }
                }
            }
        }
    }
}

impl Dec {
    fn read(&mut self) -> windows::core::Result<Option<DecodedFrame>> {
        let f = self.decoder.next()?;
        if f.is_some() {
            self.frames_this_loop += 1;
        }
        Ok(f)
    }

    /// Fills `next`, rewinding at the end of the video so the first frame of the
    /// next loop is decoded before the last frame of this one is due.
    fn read_ahead(&mut self) -> windows::core::Result<()> {
        if let Some(f) = self.read()? {
            self.next = Some(f);
            return Ok(());
        }
        // End of stream.
        let last = self.cur.as_ref().map(|c| c.pts_us + c.duration_us.max(1)).unwrap_or(0);
        self.loop_len = if last > 0 { last } else { self.decoder.duration_us().max(33_333) };
        if self.frames_this_loop <= 1 && self.loop_no == 0 {
            self.is_static = true;
            return Ok(());
        }
        self.decoder.rewind()?;
        self.frames_this_loop = 0;
        self.next = self.read()?;
        self.next_wraps = self.next.is_some();
        if self.next.is_none() {
            self.is_static = true;
        }
        Ok(())
    }

    /// Moves to the look-ahead frame, applying the loop wrap if crossing it.
    fn advance(&mut self) {
        self.cur = self.next.take();
        if self.next_wraps {
            self.clock.wrap(self.loop_len);
            self.loop_no += 1;
            self.next_wraps = false;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::platform::windows::decoder::tests::fixture;
    use crate::platform::windows::{desktop, monitors};
    use crate::ui_model::PauseReasons;
    use livepaper_core::config::FitMode;
    use livepaper_core::geometry::Rect;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{DispatchMessageW, MSG, PM_REMOVE, PeekMessageW};

    /// Writes a 320x180 30 fps test clip (Media Foundation must be running to encode it).
    pub(crate) fn clip(frames: u32) -> std::path::PathBuf {
        let _mf = MfRuntime::start().unwrap();
        fixture(frames)
    }

    /// Desktop-attached windows are a shared resource; run these tests one at a time.
    pub(crate) static SERIAL: Mutex<()> = Mutex::new(());

    pub(crate) fn pump_for(d: Duration) {
        let end = Instant::now() + d;
        while Instant::now() < end {
            unsafe {
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&m);
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(crate) struct Rig {
        handle: Option<PlaybackHandle>,
        pub(crate) stats: StatsTable,
        windows: Vec<HWND>,
    }

    impl Rig {
        pub(crate) fn new(n: usize, file: &std::path::Path) -> Rig {
            let ms = monitors::enumerate().unwrap();
            let primary = ms.iter().find(|m| m.primary).unwrap();
            let host = desktop::attach().unwrap();
            let stats = StatsTable::default();
            let handle = spawn(primary.adapter, stats.clone(), Box::new(|_| {}));
            let mut windows = Vec::new();
            let mut assigns = Vec::new();
            for i in 0..n {
                let r = Rect { left: primary.rect.left + i as i32 * 330, top: primary.rect.top, right: primary.rect.left + i as i32 * 330 + 320, bottom: primary.rect.top + 180 };
                let hwnd = desktop::create_monitor_window(&host, r).unwrap();
                windows.push(hwnd);
                assigns.push(Assignment { monitor_id: format!("m{i}"), hwnd: SendHwnd(hwnd), size: (320, 180), file: file.to_path_buf(), fit: FitMode::Fill });
            }
            handle.send(PlaybackCmd::Assign(assigns));
            Rig { handle: Some(handle), stats, windows }
        }
        fn stat(&self, id: &str) -> Arc<MonitorStats> {
            self.stats.read().unwrap()[id].clone()
        }
        fn handle(&self) -> &PlaybackHandle {
            self.handle.as_ref().unwrap()
        }
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            if let Some(h) = self.handle.take() {
                h.quit_and_join(Duration::from_secs(2));
            }
            for w in &self.windows {
                desktop::destroy_monitor_window(*w);
            }
            desktop::repaint_wallpaper();
        }
    }

    fn presented(s: &MonitorStats) -> u64 {
        s.presented.load(Ordering::Relaxed)
    }

    #[test]
    fn presents_at_video_rate_not_refresh() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let rig = Rig::new(1, &clip(90));
        pump_for(Duration::from_millis(500));
        let s = rig.stat("m0");
        let start = presented(&s);
        pump_for(Duration::from_secs(2));
        let n = presented(&s) - start;
        assert!((54..=63).contains(&n), "presented {n} frames in 2 s");
    }

    #[test]
    fn pause_stops_and_resume_continues() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let rig = Rig::new(1, &clip(90));
        pump_for(Duration::from_millis(500));
        let s = rig.stat("m0");
        rig.handle().send(PlaybackCmd::SetPause { monitor_id: "m0".into(), reasons: PauseReasons::USER });
        pump_for(Duration::from_millis(100));
        let (n0, p0) = (presented(&s), s.video_pos_us.load(Ordering::Relaxed));
        pump_for(Duration::from_millis(500));
        assert_eq!(presented(&s), n0, "presented while paused");
        assert!(s.paused.load(Ordering::Relaxed));
        let p1 = s.video_pos_us.load(Ordering::Relaxed);
        assert!((p1 - p0).abs() <= 34_000, "position moved while paused: {p0} -> {p1}");
        rig.handle().send(PlaybackCmd::SetPause { monitor_id: "m0".into(), reasons: PauseReasons::default() });
        pump_for(Duration::from_millis(500));
        assert!(presented(&s) > n0 + 5, "did not resume");
    }

    #[test]
    fn paused_thread_uses_no_cpu() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let rig = Rig::new(1, &clip(90));
        pump_for(Duration::from_millis(300));
        rig.handle().send(PlaybackCmd::SetPause { monitor_id: "m0".into(), reasons: PauseReasons::USER });
        pump_for(Duration::from_millis(200));
        let t0 = rig.handle().cpu_time_100ns();
        pump_for(Duration::from_secs(1));
        let t1 = rig.handle().cpu_time_100ns();
        assert!(t1 - t0 < 10_000, "paused thread used {} µs of CPU", (t1 - t0) / 10);
    }

    #[test]
    fn same_file_two_monitors_one_decoder() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let rig = Rig::new(2, &clip(90));
        pump_for(Duration::from_millis(500));
        let (a, b) = (rig.stat("m0"), rig.stat("m1"));
        let (a0, b0) = (presented(&a), presented(&b));
        pump_for(Duration::from_secs(2));
        let (da, db) = (presented(&a) - a0, presented(&b) - b0);
        assert!((54..=63).contains(&da) && (54..=63).contains(&db), "{da} / {db}");
        let (tx, rx) = std::sync::mpsc::channel();
        rig.handle().send(PlaybackCmd::DecoderCount(tx));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), 1);
    }

    #[test]
    fn single_frame_video_presents_once() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let rig = Rig::new(1, &clip(1));
        pump_for(Duration::from_secs(1));
        assert_eq!(presented(&rig.stat("m0")), 1);
    }

    #[test]
    fn loops_back_to_start() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let rig = Rig::new(1, &clip(15)); // 0.5 s clip
        // Warm up first: opening the decoder takes longer when other tests load the GPU.
        pump_for(Duration::from_millis(300));
        let s = rig.stat("m0");
        let start = presented(&s);
        pump_for(Duration::from_millis(1400));
        assert!(s.loop_no.load(Ordering::Relaxed) >= 2, "loop_no {}", s.loop_no.load(Ordering::Relaxed));
        let n = presented(&s) - start;
        assert!((38..=46).contains(&n), "presented {n} in 1.4 s across loops");
    }

    #[test]
    fn quit_joins_fast() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mut rig = Rig::new(1, &clip(30));
        pump_for(Duration::from_millis(300));
        let t = Instant::now();
        assert!(rig.handle.take().unwrap().quit_and_join(Duration::from_secs(2)));
        assert!(t.elapsed() < Duration::from_secs(2));
    }
}
