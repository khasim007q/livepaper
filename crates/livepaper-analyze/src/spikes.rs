//! Finding the parts of the video that cost noticeably more GPU than the rest.

use crate::fold::{Bin, percentile, value};
pub use livepaper_core::telemetry::Engine;

/// A stretch of the video timeline where at least one engine spiked.
#[derive(Clone, Debug, PartialEq)]
pub struct Segment {
    pub start_us: i64,
    pub end_us: i64,
    /// Engines that spiked somewhere in the segment, in `Engine::ALL` order.
    pub engines: Vec<Engine>,
    /// Highest spiking value (ours + attributed dwm, %).
    pub peak: f32,
    /// Mean of the per-bin highest spiking values.
    pub mean: f32,
}

/// Bins that cost clearly more than the rest of the video: at or above the 90th
/// percentile, at least 1.5× the median, and at least 1 % (so idle noise
/// doesn't count). Adjacent bins merge into one segment. Highest peak first.
pub fn find_spikes(bins: &[Bin]) -> Vec<Segment> {
    if bins.is_empty() {
        return Vec::new();
    }
    let width = if bins.len() > 1 { bins[1].start_us - bins[0].start_us } else { 0 };
    // flagged[i] = the engines that spiked in bin i, with their values.
    let mut flagged: Vec<Vec<(Engine, f32)>> = vec![Vec::new(); bins.len()];
    for e in Engine::ALL {
        let values: Vec<f32> = bins.iter().map(|b| value(b, e)).collect();
        let p90 = percentile(&mut values.clone(), 0.9);
        let median = percentile(&mut values.clone(), 0.5);
        for (i, v) in values.iter().enumerate() {
            if *v >= p90 && *v >= 1.5 * median && *v >= 1.0 {
                flagged[i].push((e, *v));
            }
        }
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < bins.len() {
        if flagged[i].is_empty() {
            i += 1;
            continue;
        }
        let start = i;
        while i < bins.len() && !flagged[i].is_empty() {
            i += 1;
        }
        let run = &flagged[start..i];
        let mut engines: Vec<Engine> = run.iter().flatten().map(|(e, _)| *e).collect();
        engines.sort();
        engines.dedup();
        let per_bin_max: Vec<f32> = run.iter().map(|f| f.iter().map(|(_, v)| *v).fold(0.0, f32::max)).collect();
        out.push(Segment {
            start_us: bins[start].start_us,
            end_us: bins[i - 1].start_us + width,
            engines,
            peak: per_bin_max.iter().cloned().fold(0.0, f32::max),
            mean: per_bin_max.iter().sum::<f32>() / per_bin_max.len() as f32,
        });
    }
    out.sort_by(|a, b| b.peak.total_cmp(&a.peak));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fold::Bin;

    fn bins(values: &[f32]) -> Vec<Bin> {
        values
            .iter()
            .enumerate()
            .map(|(i, v)| {
                let mut b = Bin { start_us: i as i64 * 250_000, n: 3, ..Default::default() };
                b.mean[0] = *v;
                b
            })
            .collect()
    }

    #[test]
    fn spike_found_and_merged() {
        let mut v = vec![10.0; 20];
        v[8] = 40.0;
        v[9] = 40.0;
        let s = find_spikes(&bins(&v));
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!((s[0].start_us, s[0].end_us), (2_000_000, 2_500_000));
        assert_eq!(s[0].peak, 40.0);
        assert_eq!(s[0].engines, vec![Engine::ThreeD]);
    }

    #[test]
    fn spikes_sorted_by_peak() {
        let mut v = vec![10.0; 40];
        v[3] = 30.0;
        v[20] = 50.0;
        let s = find_spikes(&bins(&v));
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].peak, 50.0);
        assert_eq!(s[0].start_us, 5_000_000);
        assert_eq!(s[1].peak, 30.0);
    }

    #[test]
    fn short_clip_spike_found() {
        // A 2 s GIF loop: 8 bins of 250 ms. One clearly costlier bin must still show.
        let mut v = vec![10.0; 8];
        v[3] = 40.0;
        let s = find_spikes(&bins(&v));
        assert_eq!(s.len(), 1, "{s:?}");
        assert_eq!(s[0].start_us, 750_000);
    }

    #[test]
    fn flat_has_no_spikes() {
        assert!(find_spikes(&bins(&[10.0; 20])).is_empty());
    }

    #[test]
    fn tiny_noise_not_a_spike() {
        let mut v = vec![0.0; 20];
        v[5] = 0.5;
        assert!(find_spikes(&bins(&v)).is_empty());
    }

    #[test]
    fn dwm_attribution_counts() {
        let mut b = bins(&[10.0; 20]);
        b[4].dwm_attr[0] = 30.0;
        let s = find_spikes(&b);
        assert_eq!(s.len(), 1);
        assert_eq!(s[0].peak, 40.0);
    }
}
