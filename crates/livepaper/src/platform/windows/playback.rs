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
use livepaper_core::frame_clock::{FrameClock, FrameDecision, MAX_HOLD_US, seam_duration_us};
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
use windows::Win32::UI::WindowsAndMessaging::IsWindow;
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
        if ok && let Some(t) = self.thread.take() {
            let _ = t.join();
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
    /// Output cap this decoder was opened with (used to reopen software/WARP decoders if a larger monitor joins).
    max_out: (u32, u32),
    clock: FrameClock,
    cur: Option<DecodedFrame>,
    next: Option<DecodedFrame>,
    /// `next` belongs to the following loop.
    next_wraps: bool,
    /// Last frame's PTS and clamped hold duration across the pending loop seam.
    seam_prev_pts: i64,
    seam_dur_us: i64,
    /// Previous frame PTS in the current loop, for tracking typical frame spacing.
    prev_pts_us: Option<i64>,
    /// Observed typical frame interval (µs), used to clamp bogus audio/edit-list EOF tails.
    typical_step_us: Option<i64>,
    /// Whether the clock has been anchored to the very first decoded frame's PTS.
    anchored: bool,
    frames_this_loop: u64,
    loop_no: u32,
    /// A one-frame video that has been shown: nothing more to do.
    is_static: bool,
    static_shown: bool,
    failed: bool,
}

struct State {
    adapter: AdapterId,
    gpu: super::gpu::Gpu,
    mons: HashMap<String, Mon>,
    decs: HashMap<PathBuf, Dec>,
    stats: StatsTable,
    notify: Box<dyn Fn(PlaybackEvent) + Send>,
    start: Instant,
    occl_event: OwnedHandle,
    occl_factory: Option<IDXGIFactory2>,
    occl_cookie: Option<u32>,
}

impl Drop for State {
    fn drop(&mut self) {
        self.unregister_occlusion();
    }
}

/// The largest monitor showing `file`: decoders scale CPU output down to this.
fn max_out_for(mons: &HashMap<String, Mon>, file: &Path) -> (u32, u32) {
    mons.values().filter(|m| m.file == file).fold((0, 0), |acc, m| (acc.0.max(m.size.0), acc.1.max(m.size.1)))
}

fn now_us(start: Instant) -> i64 {
    start.elapsed().as_micros() as i64
}

fn run(adapter: AdapterId, rx: Receiver<PlaybackCmd>, wake: Arc<OwnedHandle>, stats: StatsTable, notify: Box<dyn Fn(PlaybackEvent) + Send>, warp: Arc<AtomicBool>) {
    let Ok(_mf) = MfRuntime::start() else { return };
    let Ok(mut st) = State::new(adapter, stats, notify) else { return };
    warp.store(st.gpu.kind == GpuKind::Warp, Ordering::Relaxed);
    let timer = match unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) } {
        Ok(t) => OwnedHandle(t),
        Err(_) => OwnedHandle(unsafe { CreateWaitableTimerW(None, false, None) }.expect("waitable timer")),
    };

    'outer: loop {
        // Drain commands.
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                PlaybackCmd::Quit => break 'outer,
                PlaybackCmd::Assign(list) => {
                    st.assign(list);
                    warp.store(st.gpu.kind == GpuKind::Warp, Ordering::Relaxed);
                }
                PlaybackCmd::SetPause { monitor_id, reasons } => st.set_pause(&monitor_id, reasons),
                PlaybackCmd::DecoderCount(reply) => {
                    let _ = reply.send(st.decs.len());
                }
            }
        }
        // Poll occlusion event every iteration so wake/timer signals never starve occlusion clears.
        if unsafe { WaitForSingleObject(st.occl_event_handle(), 0) } == WAIT_OBJECT_0 {
            st.clear_occluded();
        }
        let mut next_wake = st.step();
        if st.device_removed() {
            // Driver update, TDR or GPU reset: start over on a fresh device.
            if st.recreate_gpu().is_ok() {
                warp.store(st.gpu.kind == GpuKind::Warp, Ordering::Relaxed);
                next_wake = st.step();
            } else {
                // Retry after 1 s rather than sleeping forever on a transient reset.
                next_wake = Some(now_us(st.start).saturating_add(1_000_000));
            }
        }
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
        let handles = [wake.0, timer.0, st.occl_event_handle()];
        let r = unsafe { WaitForMultipleObjects(&handles, false, INFINITE) };
        if r.0 == WAIT_OBJECT_0.0 + 2 || unsafe { WaitForSingleObject(st.occl_event_handle(), 0) } == WAIT_OBJECT_0 {
            st.clear_occluded();
        }
    }
    // Remove our stats entries so the tray stops reporting these monitors.
    let ids: Vec<String> = st.mons.keys().cloned().collect();
    let mut table = st.stats.write().unwrap_or_else(|e| e.into_inner());
    for id in ids {
        table.remove(&id);
    }
}

impl State {
    fn new(adapter: AdapterId, stats: StatsTable, notify: Box<dyn Fn(PlaybackEvent) + Send>) -> windows::core::Result<State> {
        let gpu = create_gpu(adapter)?;
        let occl_event = OwnedHandle(unsafe { CreateEventW(None, false, false, None) }.expect("CreateEventW"));
        let mut st = State {
            adapter,
            gpu,
            mons: HashMap::new(),
            decs: HashMap::new(),
            stats,
            notify,
            start: Instant::now(),
            occl_event,
            occl_factory: None,
            occl_cookie: None,
        };
        st.register_occlusion();
        Ok(st)
    }

    fn occl_event_handle(&self) -> HANDLE {
        self.occl_event.0
    }

    fn register_occlusion(&mut self) {
        self.unregister_occlusion();
        let factory: Option<IDXGIFactory2> =
            self.gpu.device.cast::<IDXGIDevice>().ok().and_then(|d| unsafe { d.GetAdapter().ok()?.GetParent().ok() });
        let cookie = factory.as_ref().and_then(|f| unsafe { f.RegisterOcclusionStatusEvent(self.occl_event.0).ok() });
        if cookie.is_some() {
            self.occl_factory = factory;
            self.occl_cookie = cookie;
        }
    }

    fn unregister_occlusion(&mut self) {
        if let (Some(f), Some(c)) = (self.occl_factory.take(), self.occl_cookie.take()) {
            unsafe { f.UnregisterOcclusionStatus(c) };
        }
    }

    fn clear_occluded(&mut self) {
        let mut was_occluded = Vec::new();
        for m in self.mons.values_mut() {
            if m.occluded {
                was_occluded.push(m.file.clone());
            }
            m.occluded = false;
        }
        for f in was_occluded {
            self.redraw_stills(Some(&f));
        }
        self.refresh_decoder_pauses();
    }

    /// True after a driver update, TDR or GPU reset: every resource on the device is dead.
    fn device_removed(&self) -> bool {
        unsafe { self.gpu.device.GetDeviceRemovedReason() }.is_err()
    }

    /// Replaces the device and rebuilds every presenter and decoder on it, keeping
    /// each monitor's file, fit and pause reasons. Playback restarts from the start.
    fn recreate_gpu(&mut self) -> windows::core::Result<()> {
        let gpu = create_gpu(self.adapter)?;
        let mut list = Vec::new();
        let mut reasons = HashMap::new();
        // Presenters, decoders and DXGI occlusion registrations hold old-device resources: drop them first.
        self.unregister_occlusion();
        for (id, m) in self.mons.drain() {
            reasons.insert(id.clone(), m.reasons);
            list.push(Assignment { monitor_id: id, hwnd: m.hwnd, size: m.size, file: m.file, fit: m.fit });
        }
        self.decs.clear();
        self.gpu = gpu;
        self.register_occlusion();
        self.assign_inner(list);
        for (id, r) in reasons {
            if let Some(m) = self.mons.get_mut(&id) {
                m.reasons = r;
            }
        }
        self.refresh_decoder_pauses();
        Ok(())
    }

    /// Lets still images (single-frame videos) be presented again: after a change
    /// of monitors, fit or visibility. `None` = every decoder.
    fn redraw_stills(&mut self, file: Option<&Path>) {
        for (f, d) in self.decs.iter_mut() {
            if file.is_none_or(|x| x == f) {
                d.static_shown = false;
            }
        }
    }

    /// Stops a decoder that hit an error mid-playback and reports it, unless the
    /// device is gone (then the GPU is recreated instead; the file is fine).
    fn fail_decoder(&mut self, file: &Path, error: String) {
        if let Some(d) = self.decs.get_mut(file) {
            d.failed = true;
        }
        if self.device_removed() {
            return;
        }
        for (id, _) in self.mons.iter().filter(|(_, m)| m.file == file) {
            (self.notify)(PlaybackEvent::Error { monitor_id: id.clone(), file: file.to_path_buf(), error: error.clone() });
        }
    }

    fn assign(&mut self, list: Vec<Assignment>) {
        if self.device_removed() {
            let _ = self.recreate_gpu();
        }
        self.assign_inner(list);
        if self.device_removed() {
            // Lost while setting up: what failed was the device, not the files.
            let _ = self.recreate_gpu();
        }
    }

    fn assign_inner(&mut self, list: Vec<Assignment>) {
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
            let same_target = self
                .mons
                .get(&a.monitor_id)
                .is_some_and(|m| m.hwnd == a.hwnd && m.size == a.size && m.presenter.is_some());
            if same_target {
                let m = self.mons.get_mut(&a.monitor_id).unwrap();
                m.fit = a.fit;
                if m.file != a.file {
                    m.file = a.file.clone();
                    m.reported_path = false;
                    if let Some(p) = &mut m.presenter {
                        p.clear_input_cache();
                    }
                    m.stats.file_gen.fetch_add(1, Ordering::Relaxed);
                    *m.stats.file.write().unwrap_or_else(|e| e.into_inner()) = Some(a.file);
                }
                continue;
            }
            // Same HWND with a new size: try in-place swap-chain resize first.
            let resized_in_place = if let Some(m) = self.mons.get_mut(&a.monitor_id)
                && m.hwnd == a.hwnd
                && m.size != a.size
                && let Some(p) = &mut m.presenter
                && p.resize(a.size).is_ok()
            {
                m.size = a.size;
                m.fit = a.fit;
                if m.file != a.file {
                    m.file = a.file.clone();
                    m.reported_path = false;
                    p.clear_input_cache();
                    m.stats.file_gen.fetch_add(1, Ordering::Relaxed);
                    *m.stats.file.write().unwrap_or_else(|e| e.into_inner()) = Some(a.file.clone());
                }
                true
            } else {
                false
            };
            if resized_in_place {
                continue;
            }
            // Drop any old presenter for this monitor BEFORE creating a new flip-model swap chain on the same HWND.
            let reasons = self.mons.remove(&a.monitor_id).map(|m| m.reasons).unwrap_or_default();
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
                    let hwnd_alive = unsafe { IsWindow(Some(a.hwnd.0)).as_bool() };
                    if !self.device_removed() && hwnd_alive {
                        (self.notify)(PlaybackEvent::Error { monitor_id: a.monitor_id.clone(), file: a.file.clone(), error: e.message() });
                    }
                    None
                }
            };
            self.mons.insert(
                a.monitor_id,
                Mon { hwnd: a.hwnd, size: a.size, fit: a.fit, file: a.file, presenter, reasons, occluded: false, stats, reported_path: false },
            );
        }
        // Close decoders no monitor uses; reopen software/WARP decoders if a larger monitor joined.
        let wanted: HashSet<PathBuf> = self.mons.values().map(|m| m.file.clone()).collect();
        self.decs.retain(|f, d| {
            if !wanted.contains(f) {
                return false;
            }
            if d.decoder.path() != DecodePath::Hardware {
                let new_max = max_out_for(&self.mons, f);
                if new_max.0 > d.max_out.0 || new_max.1 > d.max_out.1 {
                    return false;
                }
            }
            true
        });
        for file in wanted {
            if self.decs.contains_key(&file) {
                continue;
            }
            let max_out = max_out_for(&self.mons, &file);
            match Decoder::open(&file, &self.gpu, max_out, false) {
                Ok(decoder) => {
                    for m in self.mons.values_mut().filter(|m| m.file == file) {
                        if let Some(p) = &mut m.presenter {
                            p.clear_input_cache();
                        }
                    }
                    let now = now_us(self.start);
                    self.decs.insert(
                        file.clone(),
                        Dec {
                            decoder,
                            max_out,
                            clock: FrameClock::new(now),
                            cur: None,
                            next: None,
                            next_wraps: false,
                            seam_prev_pts: 0,
                            seam_dur_us: 0,
                            prev_pts_us: None,
                            typical_step_us: None,
                            anchored: false,
                            frames_this_loop: 0,
                            loop_no: 0,
                            is_static: false,
                            static_shown: false,
                            failed: false,
                        },
                    );
                }
                Err(e) => {
                    let lost = self.device_removed();
                    for (id, m) in self.mons.iter_mut().filter(|(_, m)| m.file == file) {
                        if lost {
                            continue; // the device failed, not the file
                        }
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
        // Monitors, sizes or fit may have changed: still images must be drawn again.
        self.redraw_stills(None);
        self.refresh_decoder_pauses();
    }

    fn set_pause(&mut self, id: &str, reasons: PauseReasons) {
        let mut shown_again = None;
        if let Some(m) = self.mons.get_mut(id) {
            let was_paused = m.paused();
            m.reasons = reasons;
            if m.occluded && m.reasons.is_empty()
                && let Some(p) = &m.presenter
                && p.test_present() == PresentResult::Shown
            {
                m.occluded = false;
            }
            m.stats.paused.store(m.paused(), Ordering::Relaxed);
            if was_paused && !m.paused() {
                shown_again = Some(m.file.clone());
            }
        }
        if let Some(f) = shown_again {
            self.redraw_stills(Some(&f));
        }
        self.refresh_decoder_pauses();
    }

    /// A decoder's clock runs only while at least one of its monitors is unpaused.
    fn refresh_decoder_pauses(&mut self) {
        let now = now_us(self.start);
        for (file, d) in self.decs.iter_mut() {
            let any_active = self.mons.values().any(|m| &m.file == file && !m.paused() && m.presenter.is_some());
            if any_active && d.clock.is_paused() {
                d.clock.resume(now);
                if let Some(cur) = d.cur.as_ref() {
                    d.clock.resync_after_resume(now, cur.pts_us);
                }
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
        const MAX_DROPS_PER_STEP: u32 = 8;
        let start = self.start;
        let mut drops = 0u32;
        loop {
            let d = self.decs.get_mut(file)?;
            if d.failed || d.clock.is_paused() || (d.is_static && d.static_shown) {
                return None;
            }
            if d.cur.is_none() {
                d.cur = match d.read() {
                    Ok(Some(f)) => Some(f),
                    Ok(None) => {
                        self.fail_decoder(file, "video contains no frames".into());
                        return None;
                    }
                    Err(e) => {
                        self.fail_decoder(file, e.message());
                        return None;
                    }
                };
            }
            if d.next.is_none() && !d.is_static {
                match d.read_ahead() {
                    Ok(()) => {}
                    Err(ReadAhead::CantRewind) => {
                        // Some containers can't seek: open the file again instead.
                        let max_out = max_out_for(&self.mons, file);
                        let reopened = Decoder::open(file, &self.gpu, max_out, false)
                            .map_err(|e| e.to_string())
                            .and_then(|dec| d.continue_with(dec, max_out).map_err(|e| e.message()));
                        if let Err(e) = reopened {
                            self.fail_decoder(file, e);
                            return None;
                        }
                        for m in self.mons.values_mut().filter(|m| m.file == file) {
                            if let Some(p) = &mut m.presenter {
                                p.clear_input_cache();
                            }
                        }
                    }
                    Err(ReadAhead::Read(e)) => {
                        self.fail_decoder(file, e.message());
                        return None;
                    }
                }
            }
            let cur_pts = d.cur.as_ref().unwrap().pts_us;
            let fallback_step = d.typical_step_us.unwrap_or(MIN_STEP_US);
            let next_pts = d.next.as_ref().map(|n| {
                if d.next_wraps {
                    d.seam_prev_pts.saturating_add(d.seam_dur_us)
                } else if n.pts_us <= cur_pts {
                    cur_pts.saturating_add(fallback_step)
                } else {
                    n.pts_us
                }
            });
            let now = now_us(start);
            if !d.anchored {
                d.clock.anchor(now, cur_pts);
                d.anchored = true;
            }
            d.clock.resync(now, cur_pts);
            match d.clock.decide(now, cur_pts, next_pts) {
                FrameDecision::WaitUntil(t) => return Some(t),
                FrameDecision::Drop => {
                    let loop_no = d.loop_no;
                    d.advance();
                    for m in self.mons.values().filter(|m| m.file == file && !m.paused()) {
                        m.stats.dropped.fetch_add(1, Ordering::Relaxed);
                        m.stats.loop_no.store(loop_no, Ordering::Relaxed);
                    }
                    drops += 1;
                    if drops >= MAX_DROPS_PER_STEP {
                        return Some(now.saturating_add(MIN_STEP_US));
                    }
                }
                FrameDecision::Present => {
                    let frame = d.cur.take().unwrap();
                    let size = frame.size;
                    let loop_no = d.loop_no;
                    if d.is_static {
                        d.static_shown = true;
                    }
                    let can_track_occluded = self.occl_cookie.is_some();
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
                                if can_track_occluded {
                                    m.occluded = true;
                                    occluded_any = true;
                                }
                            }
                            Err(_) => {}
                        }
                        m.stats.video_pos_us.store(frame.pts_us, Ordering::Relaxed);
                        m.stats.loop_no.store(loop_no, Ordering::Relaxed);
                    }
                    let is_static = {
                        let d = self.decs.get_mut(file)?;
                        d.cur = Some(frame);
                        if !d.is_static {
                            let was_wrap = d.next_wraps;
                            d.advance();
                            if !was_wrap
                                && let Some(next_cur) = d.cur.as_ref()
                                && next_cur.pts_us <= cur_pts
                            {
                                d.clock.anchor(now.saturating_add(fallback_step), next_cur.pts_us);
                            }
                        }
                        d.is_static
                    };
                    if occluded_any {
                        self.refresh_decoder_pauses();
                    }
                    if is_static {
                        // Keep the frame: it is the picture until something changes.
                        return None;
                    }
                }
            }
        }
    }
}

/// Why the look-ahead frame couldn't be read.
enum ReadAhead {
    Read(windows::core::Error),
    /// The end was reached but the file can't seek back to the start.
    CantRewind,
}

impl From<windows::core::Error> for ReadAhead {
    fn from(e: windows::core::Error) -> Self {
        ReadAhead::Read(e)
    }
}

/// Ignore sub-4 ms PTS deltas (> 250 fps) from edit-list rounding when tracking typical frame spacing.
const MIN_STEP_US: i64 = 4_000;

impl Dec {
    fn read(&mut self) -> windows::core::Result<Option<DecodedFrame>> {
        let f = self.decoder.next()?;
        if let Some(f) = &f {
            if let Some(prev) = self.prev_pts_us {
                let delta = f.pts_us.saturating_sub(prev);
                if (MIN_STEP_US..=MAX_HOLD_US).contains(&delta) {
                    self.typical_step_us = Some(match self.typical_step_us {
                        None => delta,
                        Some(step) if delta <= step.saturating_mul(4) => (step * 3 + delta) / 4,
                        Some(step) => step,
                    });
                }
            }
            self.prev_pts_us = Some(f.pts_us);
            self.frames_this_loop += 1;
        }
        Ok(f)
    }

    /// Fills `next`, rewinding at the end of the video so the first frame of the
    /// next loop is decoded before the last frame of this one is due.
    fn read_ahead(&mut self) -> Result<(), ReadAhead> {
        if let Some(f) = self.read()? {
            self.next = Some(f);
            return Ok(());
        }
        // End of stream: record the last frame's PTS and clamped hold duration so
        // wrapping never stalls on padded audio tails or shifted rewind timestamps.
        if let Some(c) = self.cur.as_ref() {
            self.seam_prev_pts = c.pts_us;
            self.seam_dur_us = seam_duration_us(c.duration_us, self.typical_step_us);
        } else {
            self.seam_prev_pts = 0;
            self.seam_dur_us = seam_duration_us(0, self.typical_step_us);
        }
        if self.frames_this_loop <= 1 && self.loop_no == 0 {
            self.is_static = true;
            return Ok(());
        }
        if self.decoder.rewind().is_err() {
            return Err(ReadAhead::CantRewind);
        }
        self.frames_this_loop = 0;
        self.prev_pts_us = None;
        self.next = self.read()?;
        if self.next.is_none() {
            // The seek "worked" but nothing came out: open the file again rather
            // than freeze on the last frame.
            return Err(ReadAhead::CantRewind);
        }
        self.next_wraps = true;
        Ok(())
    }

    /// Continues the loop from the start of a freshly opened `decoder` (for files
    /// that can't rewind), as if the old one had rewound.
    fn continue_with(&mut self, decoder: Decoder, max_out: (u32, u32)) -> windows::core::Result<()> {
        self.decoder = decoder;
        self.max_out = max_out;
        self.frames_this_loop = 0;
        self.prev_pts_us = None;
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
            if let Some(next_first) = self.cur.as_ref() {
                self.clock.wrap_to_seam(self.seam_prev_pts, self.seam_dur_us, next_first.pts_us);
            }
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
    fn still_frame_redrawn_after_resume_and_fit_change() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let file = clip(1);
        let rig = Rig::new(1, &file);
        pump_for(Duration::from_secs(1));
        let s = rig.stat("m0");
        assert_eq!(presented(&s), 1);
        // Covered at the moment it was shown, then uncovered: draw it again.
        rig.handle().send(PlaybackCmd::SetPause { monitor_id: "m0".into(), reasons: PauseReasons::USER });
        pump_for(Duration::from_millis(100));
        rig.handle().send(PlaybackCmd::SetPause { monitor_id: "m0".into(), reasons: PauseReasons::default() });
        pump_for(Duration::from_millis(300));
        assert_eq!(presented(&s), 2, "not redrawn after resume");
        // Fill → Fit (also how a second monitor joins): draw it again.
        rig.handle().send(PlaybackCmd::Assign(vec![Assignment { monitor_id: "m0".into(), hwnd: SendHwnd(rig.windows[0]), size: (320, 180), file: file.clone(), fit: FitMode::Fit }]));
        pump_for(Duration::from_millis(300));
        assert_eq!(presented(&s), 3, "not redrawn after fit change");
    }

    #[test]
    fn gpu_recreated_after_device_loss_keeps_playing() {
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let file = clip(90);
        let _mf = MfRuntime::start().unwrap();
        let ms = monitors::enumerate().unwrap();
        let primary = ms.iter().find(|m| m.primary).unwrap();
        let host = desktop::attach().unwrap();
        let r = Rect { left: primary.rect.left, top: primary.rect.top, right: primary.rect.left + 320, bottom: primary.rect.top + 180 };
        let hwnd = desktop::create_monitor_window(&host, r).unwrap();
        let errors = Arc::new(Mutex::new(Vec::<String>::new()));
        let e2 = errors.clone();
        let notify = Box::new(move |e: PlaybackEvent| {
            if let PlaybackEvent::Error { error, .. } = e {
                e2.lock().unwrap().push(error);
            }
        });
        let mut st = State::new(primary.adapter, StatsTable::default(), notify).unwrap();
        st.assign(vec![Assignment { monitor_id: "m0".into(), hwnd: SendHwnd(hwnd), size: (320, 180), file: file.clone(), fit: FitMode::Fill }]);
        let run_for = |st: &mut State, d: Duration| {
            let end = Instant::now() + d;
            while Instant::now() < end {
                st.step();
                pump_for(Duration::from_millis(5));
            }
        };
        run_for(&mut st, Duration::from_millis(500));
        let s = st.stats.read().unwrap()["m0"].clone();
        let n0 = presented(&s);
        assert!(n0 > 5, "not playing before: {n0}");
        let old = st.gpu.device.as_raw();
        st.recreate_gpu().unwrap();
        assert_ne!(st.gpu.device.as_raw(), old, "same device");
        run_for(&mut st, Duration::from_millis(500));
        assert!(presented(&s) > n0 + 5, "stopped after recreating the GPU");
        // Pause reasons survive a recreate.
        st.set_pause("m0", PauseReasons::USER);
        st.recreate_gpu().unwrap();
        assert!(st.mons["m0"].paused());
        assert!(errors.lock().unwrap().is_empty(), "{:?}", errors.lock().unwrap());
        drop(st);
        desktop::destroy_monitor_window(hwnd);
        desktop::repaint_wallpaper();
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

    #[test]
    fn recreate_gpu_re_registers_occlusion_event() {
        let _mf = MfRuntime::start().unwrap();
        let ms = monitors::enumerate().unwrap();
        let primary = ms.iter().find(|m| m.primary).unwrap();
        let mut st = State::new(primary.adapter, StatsTable::default(), Box::new(|_| {})).unwrap();
        let had_cookie = st.occl_cookie.is_some();
        st.recreate_gpu().unwrap();
        assert_eq!(st.occl_cookie.is_some(), had_cookie, "occlusion registration must be restored after recreate_gpu");
    }
}
