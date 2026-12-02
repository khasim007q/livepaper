//! Whole-recording summaries, pairing two recordings, and mixed-GPU detection.

use livepaper_core::telemetry::{ENGINE_COUNT, FLAG_PAUSED, Header, NO_FILE, Recording};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Whole-recording averages for one monitor, over the samples where it played.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub ours: [f32; ENGINE_COUNT],
    /// Compositor cost above its idle baseline (or in full without one).
    pub dwm_attr: [f32; ENGINE_COUNT],
    /// Mean whole-GPU busy %, keyed by adapter index.
    pub per_adapter_total: BTreeMap<u16, f32>,
    pub cpu_pct: f32,
    pub working_set_mb: f32,
    pub presented_per_s: f32,
    pub dropped: u64,
}

pub fn summarize(rec: &Recording, monitor: u16, baseline: Option<[f32; ENGINE_COUNT]>) -> Summary {
    let ss: Vec<_> = rec.samples.iter().filter(|s| s.monitor == monitor && s.flags & FLAG_PAUSED == 0).collect();
    let mut out = Summary::default();
    if ss.is_empty() {
        return out;
    }
    let n = ss.len() as f32;
    for e in 0..ENGINE_COUNT {
        out.ours[e] = ss.iter().map(|s| s.ours[e]).sum::<f32>() / n;
        out.dwm_attr[e] = ss.iter().map(|s| (s.dwm[e] - baseline.map_or(0.0, |b| b[e])).max(0.0)).sum::<f32>() / n;
    }
    let mut per: HashMap<u16, (f32, u32)> = HashMap::new();
    for s in &ss {
        let x = per.entry(s.adapter).or_default();
        x.0 += s.system_total;
        x.1 += 1;
    }
    out.per_adapter_total = per.into_iter().map(|(a, (sum, c))| (a, sum / c as f32)).collect();
    out.cpu_pct = ss.iter().map(|s| s.cpu_pct).sum::<f32>() / n;
    out.working_set_mb = ss.iter().map(|s| s.working_set_mb).sum::<f32>() / n;
    let seconds = n * rec.header.interval_ms.max(1) as f32 / 1000.0;
    out.presented_per_s = ss.iter().map(|s| s.presented as f32).sum::<f32>() / seconds;
    out.dropped = ss.iter().map(|s| s.dropped as u64).sum();
    out
}

/// Which monitor of recording `a` to compare with which of `b`, as monitor
/// indices. `overrides` are monitor numbers as shown in the tray (`--pair 1=2`)
/// and win over matching by monitor id.
pub fn pair_monitors(a: &Header, b: &Header, overrides: &[(u32, u32)]) -> Vec<(u16, u16)> {
    let mut out: Vec<(u16, u16)> = Vec::new();
    let free = |out: &Vec<(u16, u16)>, ia: u16, ib: u16| !out.iter().any(|(x, y)| *x == ia || *y == ib);
    for (na, nb) in overrides {
        let ia = a.monitors.iter().find(|m| m.number == *na).map(|m| m.index);
        let ib = b.monitors.iter().find(|m| m.number == *nb).map(|m| m.index);
        if let (Some(ia), Some(ib)) = (ia, ib) {
            if free(&out, ia, ib) {
                out.push((ia, ib));
            }
        }
    }
    for ma in &a.monitors {
        if let Some(mb) = b.monitors.iter().find(|mb| mb.id == ma.id) {
            if free(&out, ma.index, mb.index) {
                out.push((ma.index, mb.index));
            }
        }
    }
    out.sort();
    out
}
/// Timelines of different length are also shown on a 0–100 % scale.
pub fn needs_normalized(dur_a: i64, dur_b: i64) -> bool {
    let m = dur_a.max(dur_b);
    m > 0 && (dur_a - dur_b).abs() as f64 / m as f64 > 0.02
}

/// (monitor, file) groups whose GPU readings can't be attributed to their file:
/// at some moment a *different* file was playing on the same GPU.
pub fn mixed_groups(rec: &Recording) -> HashSet<(u16, u32)> {
    let mut at: HashMap<(u64, u16), Vec<(u16, u32)>> = HashMap::new();
    for s in rec.samples.iter().filter(|s| s.flags & FLAG_PAUSED == 0 && s.file != NO_FILE) {
        at.entry((s.t_ms, s.adapter)).or_default().push((s.monitor, s.file));
    }
    let mut out = HashSet::new();
    for groups in at.values() {
        let first = groups[0].1;
        if groups.iter().any(|g| g.1 != first) {
            out.extend(groups.iter().copied());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fold::tests::{recording, sample};
    use livepaper_core::telemetry::{FLAG_PAUSED, Header, MonitorMeta, RecordMode};

    fn header(ids: &[(&str, u32)]) -> Header {
        Header {
            version: 1,
            interval_ms: 100,
            started_unix_ms: 0,
            mode: RecordMode::All,
            our_pid: 1,
            adapters: vec![],
            monitors: ids.iter().enumerate().map(|(i, (id, n))| MonitorMeta { index: i as u16, id: id.to_string(), number: *n, width: 1, height: 1, refresh_hz: 60, adapter: 0 }).collect(),
        }
    }

    #[test]
    fn pair_by_id() {
        let a = header(&[("X", 1), ("Y", 2)]);
        let b = header(&[("Y", 1), ("X", 2), ("Z", 3)]);
        assert_eq!(pair_monitors(&a, &b, &[]), vec![(0, 1), (1, 0)]);
    }

    #[test]
    fn pair_override() {
        let a = header(&[("X", 1), ("Y", 2)]);
        let b = header(&[("Q", 1), ("X", 2)]);
        // Monitor 2 before (Y) is compared with monitor 1 after (Q); X still pairs by id.
        assert_eq!(pair_monitors(&a, &b, &[(2, 1)]), vec![(0, 1), (1, 0)]);
        // An override takes precedence over an id match.
        assert_eq!(pair_monitors(&a, &b, &[(1, 1)]), vec![(0, 0)]);
    }

    #[test]
    fn normalized_threshold() {
        assert!(!needs_normalized(10_000_000, 10_100_000));
        assert!(needs_normalized(10_000_000, 10_500_000));
    }

    #[test]
    fn mixed_detected() {
        let mut a = sample(0, 0, 5.0);
        a.file = 0;
        let mut b = sample(0, 0, 5.0);
        b.file = 1;
        b.monitor = 1;
        let mut c = sample(100, 0, 5.0); // alone at t=100
        c.file = 2;
        c.monitor = 2;
        c.adapter = 1;
        let m = mixed_groups(&recording(vec![a, b, c]));
        assert!(m.contains(&(0, 0)) && m.contains(&(1, 1)));
        assert!(!m.contains(&(2, 2)));
    }

    #[test]
    fn same_file_or_paused_is_not_mixed() {
        let mut a = sample(0, 0, 5.0);
        a.file = 0;
        let mut b = sample(0, 0, 5.0);
        b.file = 0;
        b.monitor = 1;
        let mut p = sample(0, 0, 0.0);
        p.file = 3;
        p.monitor = 2;
        p.flags = FLAG_PAUSED;
        assert!(mixed_groups(&recording(vec![a, b, p])).is_empty());
    }

    #[test]
    fn summary_averages_unpaused() {
        let mut s = Vec::new();
        for t in 0..10u64 {
            let mut x = sample(t * 100, 0, 10.0);
            x.dwm[0] = 4.0;
            x.cpu_pct = 2.0;
            x.system_total = 30.0;
            s.push(x);
        }
        let mut paused = sample(1_000, 0, 99.0);
        paused.flags = FLAG_PAUSED;
        s.push(paused);
        let sum = summarize(&recording(s), 0, Some([1.0, 0.0, 0.0, 0.0, 0.0]));
        assert_eq!(sum.ours[0], 10.0);
        assert_eq!(sum.dwm_attr[0], 3.0);
        assert_eq!(sum.cpu_pct, 2.0);
        assert_eq!(sum.per_adapter_total[&0], 30.0);
        assert!((sum.presented_per_s - 30.0).abs() < 0.01, "{}", sum.presented_per_s);
    }
}
