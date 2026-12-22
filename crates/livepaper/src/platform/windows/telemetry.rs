//! Telemetry recorder: samples GPU engine use (ours, dwm's, the whole system),
//! GPU memory, CPU and playback position every 100 ms into a `.lptl` file.
//!
//! Off by default: without a [`Recorder`] there is no sampler thread and no
//! performance counters are open.

use super::monitors::{AdapterId, MonitorInfo};
use super::playback::StatsTable;
use crate::ui_model::DecodePath;
use livepaper_core::media::sha256_file;
use livepaper_core::telemetry::*;
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufWriter};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::Performance::*;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
use windows::core::w;

pub const INTERVAL: Duration = Duration::from_millis(100);
const FLUSH_EVERY: Duration = Duration::from_secs(1);
const MAX_DURATION: Duration = Duration::from_secs(30 * 60);

/// One `\GPU Engine(...)` counter instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineInstance {
    pub pid: u32,
    pub adapter: AdapterId,
    pub engine: Engine,
}

/// Parses `pid_<pid>_luid_0x<high>_0x<low>` at the start of a counter instance name.
fn parse_pid_luid(name: &str) -> Option<(u32, AdapterId, &str)> {
    let rest = name.strip_prefix("pid_")?;
    let (pid, rest) = rest.split_once("_luid_0x")?;
    let (high, rest) = rest.split_once("_0x")?;
    let low_len = rest.find('_').unwrap_or(rest.len());
    let (low, rest) = rest.split_at(low_len);
    let pid = pid.parse().ok()?;
    let high = i32::from_str_radix(high, 16).or_else(|_| u32::from_str_radix(high, 16).map(|v| v as i32)).ok()?;
    let low = u32::from_str_radix(low, 16).ok()?;
    Some((pid, AdapterId::from_parts(high, low), rest))
}

/// `pid_1234_luid_0x00000000_0x0000D1F3_phys_0_eng_0_engtype_3D`
pub fn parse_engine_instance(name: &str) -> Option<EngineInstance> {
    let (pid, adapter, rest) = parse_pid_luid(name)?;
    let engtype = rest.split_once("_engtype_").map(|(_, t)| t)?;
    let engine = match engtype {
        "3D" => Engine::ThreeD,
        "VideoDecode" => Engine::VideoDecode,
        "VideoProcessing" => Engine::VideoProcessing,
        "Copy" => Engine::Copy,
        _ => Engine::Other,
    };
    Some(EngineInstance { pid, adapter, engine })
}

/// `pid_42_luid_0x00000000_0x0000D1F3_phys_0`
pub fn parse_memory_instance(name: &str) -> Option<(u32, AdapterId)> {
    parse_pid_luid(name).map(|(pid, a, _)| (pid, a))
}

/// GPU use on one adapter, in percent per engine type.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AdapterGpu {
    pub ours: [f32; ENGINE_COUNT],
    pub dwm: [f32; ENGINE_COUNT],
    /// The busiest engine type's total across all processes.
    pub system_total: f32,
}

pub fn aggregate(values: &[(EngineInstance, f64)], our_pid: u32, dwm_pid: Option<u32>) -> HashMap<AdapterId, AdapterGpu> {
    let mut all: HashMap<AdapterId, [f64; ENGINE_COUNT]> = HashMap::new();
    let mut ours: HashMap<AdapterId, [f64; ENGINE_COUNT]> = HashMap::new();
    let mut dwm: HashMap<AdapterId, [f64; ENGINE_COUNT]> = HashMap::new();
    for (e, v) in values {
        let i = e.engine as usize;
        all.entry(e.adapter).or_default()[i] += v;
        if e.pid == our_pid {
            ours.entry(e.adapter).or_default()[i] += v;
        }
        if Some(e.pid) == dwm_pid {
            dwm.entry(e.adapter).or_default()[i] += v;
        }
    }
    let cap = |a: Option<&[f64; ENGINE_COUNT]>| a.map(|a| a.map(|v| v.clamp(0.0, 100.0) as f32)).unwrap_or_default();
    all.iter()
        .map(|(a, sums)| {
            let total = sums.iter().cloned().fold(0.0, f64::max).clamp(0.0, 100.0) as f32;
            (*a, AdapterGpu { ours: cap(ours.get(a)), dwm: cap(dwm.get(a)), system_total: total })
        })
        .collect()
}

/// PID of `dwm.exe` in the current Windows session, from a process snapshot.
pub fn find_dwm_pid() -> Option<u32> {
    unsafe {
        let mut our_session = 0u32;
        let have_session = ProcessIdToSessionId(std::process::id(), &mut our_session).is_ok();
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = None;
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let end = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..end]).eq_ignore_ascii_case("dwm.exe") {
                if have_session {
                    let mut proc_session = 0u32;
                    if ProcessIdToSessionId(e.th32ProcessID, &mut proc_session).is_ok() && proc_session == our_session {
                        found = Some(e.th32ProcessID);
                        break;
                    }
                } else {
                    found = Some(e.th32ProcessID);
                    break;
                }
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// An open PDH query with the three wildcard counters.
struct Pdh {
    query: PDH_HQUERY,
    engine: PDH_HCOUNTER,
    dedicated: PDH_HCOUNTER,
    shared: PDH_HCOUNTER,
}

impl Pdh {
    fn open() -> Option<Pdh> {
        unsafe {
            let mut query = PDH_HQUERY::default();
            if PdhOpenQueryW(None, 0, &mut query) != 0 {
                return None;
            }
            let mut p = Pdh { query, engine: Default::default(), dedicated: Default::default(), shared: Default::default() };
            let ok = PdhAddEnglishCounterW(query, w!("\\GPU Engine(*)\\Utilization Percentage"), 0, &mut p.engine) == 0;
            let _ = PdhAddEnglishCounterW(query, w!("\\GPU Process Memory(*)\\Dedicated Usage"), 0, &mut p.dedicated);
            let _ = PdhAddEnglishCounterW(query, w!("\\GPU Process Memory(*)\\Shared Usage"), 0, &mut p.shared);
            if !ok {
                return None; // Drop closes the query
            }
            // Rate counters need two collections; the first only sets the baseline.
            PdhCollectQueryData(query);
            Some(p)
        }
    }

    fn collect(&self) -> bool {
        unsafe { PdhCollectQueryData(self.query) == 0 }
    }

    /// Every instance of `counter` as (name, value).
    fn values(&self, counter: PDH_HCOUNTER) -> Vec<(String, f64)> {
        unsafe {
            let (mut size, mut count) = (0u32, 0u32);
            let r = PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, None);
            if r != PDH_MORE_DATA || size == 0 {
                return Vec::new();
            }
            // u64 storage keeps the item array aligned.
            let mut buf = vec![0u64; (size as usize).div_ceil(8)];
            let items = buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(counter, PDH_FMT_DOUBLE, &mut size, &mut count, Some(items)) != 0 {
                return Vec::new();
            }
            std::slice::from_raw_parts(items, count as usize)
                .iter()
                .filter(|it| it.FmtValue.CStatus == 0)
                .map(|it| (it.szName.to_string().unwrap_or_default(), it.FmtValue.Anonymous.doubleValue))
                .collect()
        }
    }
}

impl Drop for Pdh {
    fn drop(&mut self) {
        unsafe {
            PdhCloseQuery(self.query);
        }
    }
}

fn filetime_100ns(f: FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

/// Our process's total CPU time (100 ns units) and working set (bytes).
fn process_cpu_and_memory() -> (u64, u64) {
    unsafe {
        let p = GetCurrentProcess();
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let cpu = if GetProcessTimes(p, &mut c, &mut e, &mut k, &mut u).is_ok() { filetime_100ns(k) + filetime_100ns(u) } else { 0 };
        let mut pmc = PROCESS_MEMORY_COUNTERS { cb: size_of::<PROCESS_MEMORY_COUNTERS>() as u32, ..Default::default() };
        let ws = if K32GetProcessMemoryInfo(p, &mut pmc, pmc.cb).as_bool() { pmc.WorkingSetSize as u64 } else { 0 };
        (cpu, ws)
    }
}

/// `<dir>\YYYYMMDD-HHMMSS.lptl` in local time.
fn recording_path(dir: &Path) -> PathBuf {
    let t = unsafe { GetLocalTime() };
    dir.join(format!("{:04}{:02}{:02}-{:02}{:02}{:02}.lptl", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond))
}

/// A running recording. Dropping it without [`Recorder::stop`] also stops it.
pub struct Recorder {
    stop: Arc<AtomicBool>,
    finished: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    path: PathBuf,
    mode: RecordMode,
}

impl Recorder {
    pub fn start(mode: RecordMode, monitors: &[MonitorInfo], stats: StatsTable, dir: &Path) -> io::Result<Recorder> {
        std::fs::create_dir_all(dir)?;
        let path = recording_path(dir);
        let mut adapters: Vec<AdapterMeta> = Vec::new();
        for m in monitors {
            if !adapters.iter().any(|a| a.id == m.adapter.0) {
                adapters.push(AdapterMeta { id: m.adapter.0, name: m.adapter_name.clone(), warp: false });
            }
        }
        let header = Header {
            version: VERSION,
            interval_ms: INTERVAL.as_millis() as u32,
            started_unix_ms: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0),
            mode,
            our_pid: std::process::id(),
            adapters,
            monitors: monitors
                .iter()
                .enumerate()
                .map(|(i, m)| MonitorMeta { index: i as u16, id: m.id.clone(), number: m.number, width: m.size().0, height: m.size().1, refresh_hz: m.refresh_hz, adapter: m.adapter.0 })
                .collect(),
        };
        let writer = Writer::new(BufWriter::new(File::create(&path)?), &header)?;
        let (stop, finished) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (s2, f2) = (stop.clone(), finished.clone());
        let thread = std::thread::Builder::new()
            .name("livepaper-telemetry".into())
            .spawn(move || {
                sample_loop(writer, header, stats, &s2);
                f2.store(true, Ordering::SeqCst);
            })?;
        Ok(Recorder { stop, finished, thread: Some(thread), path, mode })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn mode(&self) -> RecordMode {
        self.mode
    }

    /// True once the sampler has stopped by itself (the 30-minute cap or a write error).
    pub fn finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    /// Stops sampling, flushes and closes the file.
    pub fn stop(mut self) -> PathBuf {
        self.halt();
        self.path.clone()
    }

    fn halt(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        self.halt();
    }
}

#[derive(Default)]
struct Prev {
    presented: u64,
    dropped: u64,
}

fn sample_loop(mut writer: Writer<BufWriter<File>>, header: Header, stats: StatsTable, stop: &AtomicBool) {
    let Some(pdh) = Pdh::open() else {
        let _ = writer.flush();
        return;
    };
    let our_pid = header.our_pid;
    let mut dwm_pid = find_dwm_pid();
    let cpus = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
    let start = Instant::now();
    let mut last_flush = start;
    let (mut last_cpu, _) = process_cpu_and_memory();
    let mut last_t = start;
    let mut files: HashMap<PathBuf, u32> = HashMap::new();
    let mut prev: HashMap<String, Prev> = HashMap::new();
    let mut next = start + INTERVAL;

    while !stop.load(Ordering::SeqCst) && start.elapsed() < MAX_DURATION {
        let now = Instant::now();
        if next > now {
            std::thread::sleep(next - now);
            next += INTERVAL;
        } else {
            next = now + INTERVAL;
        }
        if !pdh.collect() {
            continue;
        }
        let engines: Vec<(EngineInstance, f64)> = pdh.values(pdh.engine).into_iter().filter_map(|(n, v)| Some((parse_engine_instance(&n)?, v))).collect();
        if !engines.iter().any(|(e, _)| Some(e.pid) == dwm_pid) {
            dwm_pid = find_dwm_pid();
        }
        let gpu = aggregate(&engines, our_pid, dwm_pid);
        let mem = |c: PDH_HCOUNTER| -> HashMap<AdapterId, f64> {
            let mut m = HashMap::new();
            for (n, v) in pdh.values(c) {
                if let Some((pid, a)) = parse_memory_instance(&n) {
                    if pid == our_pid {
                        *m.entry(a).or_default() += v;
                    }
                }
            }
            m
        };
        let (dedicated, shared) = (mem(pdh.dedicated), mem(pdh.shared));

        let t = Instant::now();
        let (cpu, ws) = process_cpu_and_memory();
        let wall_100ns = (t - last_t).as_nanos() as f64 / 100.0;
        let cpu_pct = if wall_100ns > 0.0 { (cpu.saturating_sub(last_cpu)) as f64 / wall_100ns / cpus * 100.0 } else { 0.0 };
        (last_cpu, last_t) = (cpu, t);
        // One timestamp per tick, so samples of different monitors line up exactly.
        let t_ms = start.elapsed().as_millis() as u64;

        let table: Vec<(String, Arc<super::playback::MonitorStats>)> = stats.read().unwrap_or_else(|e| e.into_inner()).iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        for (id, s) in table {
            let Some(meta) = header.monitors.iter().find(|m| m.id == id) else { continue };
            let adapter_id = AdapterId(s.adapter.load(Ordering::Relaxed));
            let adapter_index = header.adapters.iter().position(|a| a.id == adapter_id.0).unwrap_or(0) as u16;
            let file_path = s.file.read().unwrap_or_else(|e| e.into_inner()).clone();
            let file = match file_path {
                Some(p) => match files.get(&p) {
                    Some(i) => *i,
                    None => {
                        let index = files.len() as u32;
                        let sha = sha256_file(&p).unwrap_or_default();
                        let _ = writer.add_file(&FileEntry { index, path: p.display().to_string(), sha256_hex: sha });
                        files.insert(p, index);
                        index
                    }
                },
                None => NO_FILE,
            };
            let p = prev.entry(id.clone()).or_default();
            let (presented, dropped) = (s.presented.load(Ordering::Relaxed), s.dropped.load(Ordering::Relaxed));
            let mut flags = 0;
            if s.paused.load(Ordering::Relaxed) {
                flags |= FLAG_PAUSED;
            }
            match DecodePath::from_u8(s.decode_path.load(Ordering::Relaxed)) {
                DecodePath::Software => flags |= FLAG_CPU_DECODE,
                DecodePath::Warp => flags |= FLAG_CPU_DECODE | FLAG_WARP,
                DecodePath::Hardware => {}
            }
            let g = gpu.get(&adapter_id).copied().unwrap_or_default();
            let sample = Sample {
                t_ms,
                monitor: meta.index,
                adapter: adapter_index,
                file,
                video_pos_us: s.video_pos_us.load(Ordering::Relaxed),
                loop_no: s.loop_no.load(Ordering::Relaxed),
                presented: presented.saturating_sub(p.presented).min(u16::MAX as u64) as u16,
                dropped: dropped.saturating_sub(p.dropped).min(u16::MAX as u64) as u16,
                flags,
                ours: g.ours,
                dwm: g.dwm,
                system_total: g.system_total,
                gpu_dedicated_mb: (dedicated.get(&adapter_id).copied().unwrap_or(0.0) / 1_048_576.0) as f32,
                gpu_shared_mb: (shared.get(&adapter_id).copied().unwrap_or(0.0) / 1_048_576.0) as f32,
                cpu_pct: cpu_pct as f32,
                working_set_mb: (ws as f64 / 1_048_576.0) as f32,
            };
            *p = Prev { presented, dropped };
            if writer.add_sample(&sample).is_err() {
                return;
            }
        }
        if last_flush.elapsed() >= FLUSH_EVERY {
            let _ = writer.flush();
            last_flush = Instant::now();
        }
    }
    let _ = writer.flush();
}

#[cfg(test)]
mod tests {
    use super::*;
    use livepaper_core::telemetry::Engine;

    #[test]
    fn parses_3d() {
        let e = parse_engine_instance("pid_1234_luid_0x00000000_0x0000D1F3_phys_0_eng_0_engtype_3D").unwrap();
        assert_eq!(e, EngineInstance { pid: 1234, adapter: AdapterId(0xD1F3), engine: Engine::ThreeD });
    }

    #[test]
    fn parses_high_luid() {
        let e = parse_engine_instance("pid_7_luid_0x00000001_0x00000002_phys_0_eng_3_engtype_VideoDecode").unwrap();
        assert_eq!(e.adapter, AdapterId((1 << 32) | 2));
        assert_eq!(e.engine, Engine::VideoDecode);
        let p = parse_engine_instance("pid_7_luid_0x00000000_0x00000002_phys_0_eng_4_engtype_VideoProcessing").unwrap();
        assert_eq!(p.engine, Engine::VideoProcessing);
        let c = parse_engine_instance("pid_7_luid_0x00000000_0x00000002_phys_0_eng_5_engtype_Copy").unwrap();
        assert_eq!(c.engine, Engine::Copy);
    }

    #[test]
    fn vendor_engine_is_other() {
        let a = parse_engine_instance("pid_1_luid_0x00000000_0x0000D1F3_phys_0_eng_9_engtype_Compute_0").unwrap();
        assert_eq!(a.engine, Engine::Other);
        let b = parse_engine_instance("pid_1_luid_0x00000000_0x0000D1F3_phys_0_eng_9_engtype_").unwrap();
        assert_eq!(b.engine, Engine::Other);
    }

    #[test]
    fn garbage_is_none() {
        assert_eq!(parse_engine_instance(""), None);
        assert_eq!(parse_engine_instance("_Total"), None);
        assert_eq!(parse_engine_instance("pid_x_luid_0x0_0x1_phys_0_eng_0_engtype_3D"), None);
        assert_eq!(parse_engine_instance("pid_1_luid_zz_0x1_phys_0_eng_0_engtype_3D"), None);
    }

    #[test]
    fn parses_memory_instance() {
        assert_eq!(parse_memory_instance("pid_42_luid_0x00000000_0x0000D1F3_phys_0"), Some((42, AdapterId(0xD1F3))));
        assert_eq!(parse_memory_instance("luid_0x00000000_0x0000D1F3_phys_0"), None);
    }

    #[test]
    fn aggregate_splits_ours_dwm_system() {
        let a = AdapterId(1);
        let e = |pid, engine| EngineInstance { pid, adapter: a, engine };
        let values = [
            (e(10, Engine::ThreeD), 5.0),
            (e(20, Engine::ThreeD), 2.0),
            (e(30, Engine::ThreeD), 40.0),
            (e(10, Engine::VideoDecode), 3.0),
        ];
        let g = &aggregate(&values, 10, Some(20))[&a];
        assert_eq!(g.ours[0], 5.0);
        assert_eq!(g.ours[1], 3.0);
        assert_eq!(g.dwm[0], 2.0);
        assert_eq!(g.system_total, 47.0);
    }

    #[test]
    fn records_and_reads_back() {
        use crate::platform::windows::playback::tests::{Rig, SERIAL, clip};
        let _g = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let rig = Rig::new(1, &clip(90));
        let mut m = crate::platform::windows::monitors::enumerate().unwrap().into_iter().find(|m| m.primary).unwrap();
        let has_hw_gpu = crate::platform::windows::gpu::create_gpu(m.adapter).is_ok_and(|g| g.kind == crate::platform::windows::gpu::GpuKind::Hardware);
        m.id = "m0".into();
        let dir = crate::platform::windows::gif::tests::test_dir();
        let rec = Recorder::start(RecordMode::All, &[m], rig.stats.clone(), &dir).unwrap();
        let t = Instant::now();
        while t.elapsed() < Duration::from_secs(2) {
            crate::platform::windows::playback::tests::pump_for(Duration::from_millis(50));
        }
        let path = rec.stop();
        let r = read(File::open(&path).unwrap()).unwrap();
        assert_eq!(r.header.interval_ms, 100);
        assert!(r.samples.len() >= 15, "{} samples", r.samples.len());
        let presented: u32 = r.samples.iter().map(|s| s.presented as u32).sum();
        assert!(presented > 0);
        if has_hw_gpu {
            assert!(r.samples.iter().any(|s| s.system_total > 0.0), "PDH returned no GPU engine data");
        }
        assert!(r.samples.iter().all(|s| s.working_set_mb > 1.0));
        assert_eq!(r.files.len(), 1);
        assert_eq!(r.files[0].sha256_hex.len(), 64);
        assert!(r.samples.iter().all(|s| s.file == 0 && s.monitor == 0));
    }

    #[test]
    fn aggregate_caps_at_100() {
        let a = AdapterId(1);
        let e = |pid| EngineInstance { pid, adapter: a, engine: Engine::ThreeD };
        let values = [(e(10), 70.0), (e(10), 60.0), (e(30), 90.0)];
        let g = &aggregate(&values, 10, None)[&a];
        assert_eq!(g.ours[0], 100.0);
        assert_eq!(g.system_total, 100.0);
    }
}
