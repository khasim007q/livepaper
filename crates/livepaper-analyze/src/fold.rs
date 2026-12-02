//! Folding a recording onto the video's own timeline, across loops.
//!
//! One 100 ms GPU reading is noisy. The same moment of a looping video is seen
//! once per loop, so averaging per video position gives a stable cost curve.

use livepaper_core::telemetry::{ENGINE_COUNT, Engine, FLAG_CPU_DECODE, FLAG_PAUSED, NO_FILE, Recording, Sample};
use std::collections::BTreeMap;

/// Samples of playing monitors, keyed by (monitor index, file index).
pub fn group_samples(rec: &Recording) -> BTreeMap<(u16, u32), Vec<Sample>> {
    let mut g: BTreeMap<(u16, u32), Vec<Sample>> = BTreeMap::new();
    for s in rec.samples.iter().filter(|s| s.flags & FLAG_PAUSED == 0 && s.file != NO_FILE) {
        g.entry((s.monitor, s.file)).or_default().push(s.clone());
    }
    g
}

/// Nearest-rank percentile (`p` in 0..=1). Sorts `values`. Empty → 0.
pub fn percentile(values: &mut [f32], p: f32) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let rank = (p * values.len() as f32).ceil() as usize;
    values[rank.clamp(1, values.len()) - 1]
}

/// The compositor's own cost while nothing of ours plays: the per-engine median
/// of `dwm` over the moments when every monitor was paused.
pub fn dwm_baseline(rec: &Recording) -> Option<[f32; ENGINE_COUNT]> {
    let mut by_t: BTreeMap<u64, Vec<&Sample>> = BTreeMap::new();
    for s in &rec.samples {
        by_t.entry(s.t_ms).or_default().push(s);
    }
    let idle: Vec<&Sample> = by_t.values().filter(|v| v.iter().all(|s| s.flags & FLAG_PAUSED != 0)).flatten().copied().collect();
    if idle.is_empty() {
        return None;
    }
    let mut out = [0.0; ENGINE_COUNT];
    for (e, o) in out.iter_mut().enumerate() {
        let mut v: Vec<f32> = idle.iter().map(|s| s.dwm[e]).collect();
        *o = percentile(&mut v, 0.5);
    }
    Some(out)
}

/// One slice of the video timeline, averaged over every loop.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bin {
    pub start_us: i64,
    /// Number of samples that fell in this slice.
    pub n: u32,
    /// Our process's GPU %, per engine.
    pub mean: [f32; ENGINE_COUNT],
    pub p95: [f32; ENGINE_COUNT],
    /// Compositor cost attributed to us (dwm above its idle baseline).
    pub dwm_attr: [f32; ENGINE_COUNT],
    /// Whole-GPU busy %, for spotting other apps.
    pub sys_mean: f32,
    pub presented: u32,
    pub cpu_decode: bool,
}

/// Our cost for one engine in a bin: our process plus our share of the compositor.
pub fn value(bin: &Bin, e: Engine) -> f32 {
    bin.mean[e as usize] + bin.dwm_attr[e as usize]
}

fn mean(v: &[f32]) -> f32 {
    if v.is_empty() { 0.0 } else { v.iter().sum::<f32>() / v.len() as f32 }
}

pub fn fold(samples: &[Sample], duration_us: i64, bin_us: i64, baseline: Option<[f32; ENGINE_COUNT]>) -> Vec<Bin> {
    if duration_us <= 0 || bin_us <= 0 {
        return Vec::new();
    }
    let count = ((duration_us + bin_us - 1) / bin_us) as usize;
    let mut members: Vec<Vec<&Sample>> = vec![Vec::new(); count];
    for s in samples {
        let pos = s.video_pos_us.rem_euclid(duration_us);
        members[((pos / bin_us) as usize).min(count - 1)].push(s);
    }
    members
        .iter()
        .enumerate()
        .map(|(i, ss)| {
            let mut b = Bin { start_us: i as i64 * bin_us, n: ss.len() as u32, ..Default::default() };
            for e in 0..ENGINE_COUNT {
                let mut ours: Vec<f32> = ss.iter().map(|s| s.ours[e]).collect();
                b.mean[e] = mean(&ours);
                b.p95[e] = percentile(&mut ours, 0.95);
                let dwm: Vec<f32> = ss.iter().map(|s| s.dwm[e] - baseline.map_or(0.0, |base| base[e])).map(|v| v.max(0.0)).collect();
                b.dwm_attr[e] = mean(&dwm);
            }
            b.sys_mean = mean(&ss.iter().map(|s| s.system_total).collect::<Vec<_>>());
            b.presented = ss.iter().map(|s| s.presented as u32).sum();
            b.cpu_decode = ss.iter().any(|s| s.flags & FLAG_CPU_DECODE != 0);
            b
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use livepaper_core::telemetry::{FLAG_PAUSED, Header, RecordMode, Recording, Sample};

    pub(crate) fn sample(t_ms: u64, pos_us: i64, three_d: f32) -> Sample {
        let mut s = Sample { t_ms, video_pos_us: pos_us, presented: 3, ..Default::default() };
        s.ours[0] = three_d;
        s
    }

    pub(crate) fn recording(samples: Vec<Sample>) -> Recording {
        Recording {
            header: Header { version: 1, interval_ms: 100, started_unix_ms: 0, mode: RecordMode::All, our_pid: 1, adapters: vec![], monitors: vec![] },
            files: vec![],
            samples,
            truncated: false,
        }
    }

    #[test]
    fn percentile_nearest_rank() {
        let mut v: Vec<f32> = (1..=20).map(|x| x as f32).collect();
        assert_eq!(percentile(&mut v, 0.95), 19.0);
        assert_eq!(percentile(&mut [], 0.5), 0.0);
        assert_eq!(percentile(&mut [7.0], 0.9), 7.0);
        let mut unsorted = [5.0, 1.0, 3.0];
        assert_eq!(percentile(&mut unsorted, 0.5), 3.0);
    }

    #[test]
    fn fold_three_loops() {
        let duration = 4_000_000;
        let samples: Vec<Sample> = (0..120)
            .map(|i| {
                let pos = i as i64 * 100_000; // keeps counting across loops
                let in_spike = (2_000_000..2_250_000).contains(&pos.rem_euclid(duration));
                sample(i * 100, pos, if in_spike { 40.0 } else { 10.0 })
            })
            .collect();
        let bins = fold(&samples, duration, 250_000, None);
        assert_eq!(bins.len(), 16);
        assert_eq!(bins[8].mean[0], 40.0);
        assert_eq!(bins[0].mean[0], 10.0);
        assert_eq!(bins[8].start_us, 2_000_000);
        assert_eq!(bins[0].n, 9, "3 loops x 3 samples per 250 ms bin");
        assert_eq!(bins[0].presented, 27);
    }

    #[test]
    fn group_excludes_paused_and_no_file() {
        let mut a = sample(0, 0, 1.0);
        a.file = 0;
        let mut paused = sample(100, 0, 1.0);
        paused.flags = FLAG_PAUSED;
        let mut nofile = sample(200, 0, 1.0);
        nofile.file = livepaper_core::telemetry::NO_FILE;
        let mut other = sample(300, 0, 1.0);
        other.monitor = 1;
        let g = group_samples(&recording(vec![a, paused, nofile, other]));
        assert_eq!(g.len(), 2);
        assert_eq!(g[&(0, 0)].len(), 1);
        assert_eq!(g[&(1, 0)].len(), 1);
    }

    #[test]
    fn baseline_from_paused() {
        let mut s = Vec::new();
        for t in 0..10u64 {
            // Two monitors, both paused: the compositor's idle cost.
            for m in 0..2u16 {
                let mut p = sample(t * 100, 0, 0.0);
                p.monitor = m;
                p.flags = FLAG_PAUSED;
                p.dwm[0] = 3.0;
                s.push(p);
            }
        }
        // One monitor playing while the other is paused: not a baseline moment.
        let mut playing = sample(5_000, 0, 10.0);
        playing.dwm[0] = 9.0;
        let mut paused = sample(5_000, 0, 0.0);
        paused.monitor = 1;
        paused.flags = FLAG_PAUSED;
        paused.dwm[0] = 9.0;
        s.push(playing);
        s.push(paused);
        let b = dwm_baseline(&recording(s)).unwrap();
        assert_eq!(b[0], 3.0);

        let mut d = sample(0, 0, 10.0);
        d.dwm[0] = 5.0;
        let bins = fold(&[d.clone()], 1_000_000, 250_000, Some(b));
        assert_eq!(bins[0].dwm_attr[0], 2.0);
        assert_eq!(value(&bins[0], Engine::ThreeD), 12.0);
        let raw = fold(&[d], 1_000_000, 250_000, None);
        assert_eq!(raw[0].dwm_attr[0], 5.0);
        assert!(dwm_baseline(&recording(vec![sample(0, 0, 1.0)])).is_none());
    }
}
