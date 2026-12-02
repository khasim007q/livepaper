//! Likely causes of each spike, and what to do about them.

use crate::fold::{Bin, percentile, value};
use crate::profile::VideoProfile;
use crate::spikes::Segment;
use livepaper_core::telemetry::Engine;

/// The recorder samples every 100 ms; used to estimate expected frames per bin.
const SAMPLE_INTERVAL_S: f32 = 0.1;
const SEAM_US: i64 = 500_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Cause {
    Keyframe,
    BitrateBurst,
    SceneChange,
    LoopSeam,
    Stall,
    ExternalLoad,
    CpuDecode,
    Mixed,
}

impl Cause {
    pub fn label(self) -> &'static str {
        match self {
            Cause::Keyframe => "Keyframe",
            Cause::BitrateBurst => "Bitrate burst",
            Cause::SceneChange => "Scene change",
            Cause::LoopSeam => "Loop seam",
            Cause::Stall => "Dropped frames",
            Cause::ExternalLoad => "Other GPU load",
            Cause::CpuDecode => "CPU decoding",
            Cause::Mixed => "Mixed — not attributable",
        }
    }
}

fn in_segment(t: i64, seg: &Segment) -> bool {
    t >= seg.start_us && t < seg.end_us
}

/// What overlaps a spike segment, as likely causes.
pub fn attribute(seg: &Segment, bins: &[Bin], bin_us: i64, profile: Option<&VideoProfile>, mixed: bool) -> Vec<Cause> {
    let mut out = Vec::new();
    let seg_bins: Vec<&Bin> = bins.iter().filter(|b| in_segment(b.start_us, seg)).collect();
    if let Some(p) = profile {
        // A keyframe just before the segment counts: its decode lands in the next bin.
        if p.frames.iter().any(|f| f.keyframe && f.pts_us >= seg.start_us - bin_us && f.pts_us < seg.end_us) {
            out.push(Cause::Keyframe);
        }
        let mut sizes: Vec<f32> = p.frames.iter().map(|f| f.bytes as f32).collect();
        let median = percentile(&mut sizes, 0.5);
        let max_in = p.frames.iter().filter(|f| in_segment(f.pts_us, seg)).map(|f| f.bytes as f32).fold(0.0, f32::max);
        if median > 0.0 && max_in >= 2.0 * median {
            out.push(Cause::BitrateBurst);
        }
        if p.scene.iter().any(|(t, s)| in_segment(*t, seg) && *s >= 0.25) {
            out.push(Cause::SceneChange);
        }
    }
    let duration = profile.map(|p| p.duration_us).filter(|d| *d > 0).unwrap_or(bins.len() as i64 * bin_us);
    if seg.start_us < SEAM_US || seg.end_us > duration - SEAM_US {
        out.push(Cause::LoopSeam);
    }
    if let Some(p) = profile.filter(|p| p.fps > 0.0) {
        let expected: f32 = seg_bins.iter().map(|b| b.n as f32 * SAMPLE_INTERVAL_S * p.fps).sum();
        let presented: u32 = seg_bins.iter().map(|b| b.presented).sum();
        if expected > 0.0 && (presented as f32) < 0.5 * expected {
            out.push(Cause::Stall);
        }
    }
    if !seg_bins.is_empty() {
        let external: f32 = seg_bins.iter().map(|b| b.sys_mean - Engine::ALL.iter().map(|e| value(b, *e)).fold(0.0, f32::max)).sum::<f32>() / seg_bins.len() as f32;
        if external >= 30.0 {
            out.push(Cause::ExternalLoad);
        }
    }
    if seg_bins.iter().any(|b| b.cpu_decode) {
        out.push(Cause::CpuDecode);
    }
    if mixed {
        out.push(Cause::Mixed);
    }
    out
}

pub fn suggestion(c: Cause) -> &'static str {
    match c {
        Cause::Keyframe => "Re-encode with a longer keyframe interval (GOP), e.g. 5–10 s.",
        Cause::BitrateBurst => "Re-encode with constrained VBR or a lower peak bitrate.",
        Cause::SceneChange => "Scene changes are expensive to decode; a lower bitrate or resolution reduces their cost.",
        Cause::LoopSeam => "Trim the clip so the last frame matches the first, or cut the loop on a keyframe.",
        Cause::Stall => "Frames were dropped here; check the decode path and other GPU load.",
        Cause::ExternalLoad => "Another app was using the GPU heavily here; this spike may not be Livepaper's.",
        Cause::CpuDecode => "This video is CPU-decoded; re-encode to H.264 so the GPU decodes it in hardware.",
        Cause::Mixed => "Two different videos shared this GPU; record one monitor only for a clean reading.",
    }
}

fn engine_mean(bins: &[Bin], e: Engine) -> f32 {
    if bins.is_empty() { 0.0 } else { bins.iter().map(|b| b.mean[e as usize]).sum::<f32>() / bins.len() as f32 }
}

/// Whole-file advice, independent of any one spike.
pub fn file_suggestions(profile: &VideoProfile, bins: &[Bin], monitor: (u32, u32), hw: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    let processing = engine_mean(bins, Engine::VideoProcessing);
    if processing > 0.0 && processing >= engine_mean(bins, Engine::VideoDecode) && (profile.width, profile.height) != monitor {
        out.push(format!("Pre-scale the video to the monitor's resolution ({}×{}) to cut scaling work.", monitor.0, monitor.1));
    }
    if profile.fps > 30.5 {
        out.push("Reduce the video to 30 fps.".to_string());
    }
    if profile.codec == "H.264" {
        let better = ["AV1", "HEVC"].into_iter().find(|c| hw.iter().any(|h| h == c));
        if let Some(c) = better {
            out.push(format!("This GPU decodes {c} in hardware; re-encoding to it can lower the bitrate at the same quality."));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fold::Bin;
    use crate::profile::{FrameInfo, VideoProfile};
    use crate::spikes::Segment;
    use livepaper_core::telemetry::Engine;

    fn bins(n: usize, three_d: f32) -> Vec<Bin> {
        (0..n)
            .map(|i| {
                let mut b = Bin { start_us: i as i64 * 250_000, n: 3, presented: 9, ..Default::default() };
                b.mean[0] = three_d;
                b.sys_mean = three_d;
                b
            })
            .collect()
    }

    fn seg(start_us: i64, end_us: i64) -> Segment {
        Segment { start_us, end_us, engines: vec![Engine::ThreeD], peak: 40.0, mean: 40.0 }
    }

    fn video(duration_us: i64, fps: f32) -> VideoProfile {
        let n = (duration_us as f32 / 1e6 * fps) as usize;
        let step = (1e6 / fps) as i64;
        VideoProfile {
            duration_us,
            width: 1920,
            height: 1080,
            fps,
            codec: "H.264".into(),
            frames: (0..n).map(|i| FrameInfo { pts_us: i as i64 * step, bytes: 10_000, keyframe: i == 0 }).collect(),
            scene: vec![],
        }
    }

    #[test]
    fn keyframe_cause() {
        let mut v = video(10_000_000, 30.0);
        // A keyframe just before the segment counts (its decode cost lands in the next bin).
        let k = v.frames.iter_mut().find(|f| f.pts_us >= 4_900_000).unwrap();
        k.keyframe = true;
        let c = attribute(&seg(5_000_000, 5_500_000), &bins(40, 10.0), 250_000, Some(&v), false);
        assert!(c.contains(&Cause::Keyframe), "{c:?}");
        let none = attribute(&seg(7_000_000, 7_500_000), &bins(40, 10.0), 250_000, Some(&v), false);
        assert!(!none.contains(&Cause::Keyframe), "{none:?}");
    }

    #[test]
    fn bitrate_and_scene_causes() {
        let mut v = video(10_000_000, 30.0);
        v.frames.iter_mut().find(|f| f.pts_us >= 6_000_000).unwrap().bytes = 25_000;
        v.scene = vec![(6_100_000, 0.4), (8_000_000, 0.1)];
        let c = attribute(&seg(6_000_000, 6_250_000), &bins(40, 10.0), 250_000, Some(&v), false);
        assert!(c.contains(&Cause::BitrateBurst), "{c:?}");
        assert!(c.contains(&Cause::SceneChange), "{c:?}");
        let calm = attribute(&seg(8_000_000, 8_250_000), &bins(40, 10.0), 250_000, Some(&v), false);
        assert!(!calm.contains(&Cause::BitrateBurst) && !calm.contains(&Cause::SceneChange), "{calm:?}");
    }

    #[test]
    fn seam_cause() {
        let v = video(10_000_000, 30.0);
        assert!(attribute(&seg(0, 250_000), &bins(40, 10.0), 250_000, Some(&v), false).contains(&Cause::LoopSeam));
        assert!(attribute(&seg(9_750_000, 10_000_000), &bins(40, 10.0), 250_000, Some(&v), false).contains(&Cause::LoopSeam));
        assert!(!attribute(&seg(5_000_000, 5_250_000), &bins(40, 10.0), 250_000, Some(&v), false).contains(&Cause::LoopSeam));
    }

    #[test]
    fn external_cause() {
        let mut b = bins(40, 10.0);
        b[20].sys_mean = 75.0; // something else had the GPU busy
        let c = attribute(&seg(5_000_000, 5_250_000), &b, 250_000, None, false);
        assert!(c.contains(&Cause::ExternalLoad), "{c:?}");
        assert!(!attribute(&seg(6_000_000, 6_250_000), &b, 250_000, None, false).contains(&Cause::ExternalLoad));
    }

    #[test]
    fn stall_cpu_and_mixed_causes() {
        let v = video(10_000_000, 30.0);
        let mut b = bins(40, 10.0);
        b[20].presented = 2; // 3 samples x 100 ms x 30 fps = 9 expected
        b[20].cpu_decode = true;
        let c = attribute(&seg(5_000_000, 5_250_000), &b, 250_000, Some(&v), true);
        assert!(c.contains(&Cause::Stall), "{c:?}");
        assert!(c.contains(&Cause::CpuDecode), "{c:?}");
        assert!(c.contains(&Cause::Mixed), "{c:?}");
        assert!(!attribute(&seg(6_000_000, 6_250_000), &b, 250_000, Some(&v), false).contains(&Cause::Stall));
    }

    #[test]
    fn suggestions_exact_copy() {
        assert_eq!(suggestion(Cause::Keyframe), "Re-encode with a longer keyframe interval (GOP), e.g. 5–10 s.");
        assert_eq!(suggestion(Cause::BitrateBurst), "Re-encode with constrained VBR or a lower peak bitrate.");
        assert_eq!(suggestion(Cause::SceneChange), "Scene changes are expensive to decode; a lower bitrate or resolution reduces their cost.");
        assert_eq!(suggestion(Cause::LoopSeam), "Trim the clip so the last frame matches the first, or cut the loop on a keyframe.");
        assert_eq!(suggestion(Cause::Stall), "Frames were dropped here; check the decode path and other GPU load.");
        assert_eq!(suggestion(Cause::ExternalLoad), "Another app was using the GPU heavily here; this spike may not be Livepaper's.");
        assert_eq!(suggestion(Cause::CpuDecode), "This video is CPU-decoded; re-encode to H.264 so the GPU decodes it in hardware.");
        assert_eq!(suggestion(Cause::Mixed), "Two different videos shared this GPU; record one monitor only for a clean reading.");
    }

    #[test]
    fn fps_suggestion() {
        let s = file_suggestions(&video(4_000_000, 60.0), &bins(16, 10.0), (1920, 1080), &[]);
        assert!(s.iter().any(|x| x == "Reduce the video to 30 fps."), "{s:?}");
        let s30 = file_suggestions(&video(4_000_000, 30.0), &bins(16, 10.0), (1920, 1080), &[]);
        assert!(s30.is_empty(), "{s30:?}");
    }

    #[test]
    fn prescale_and_codec_suggestions() {
        let mut b = bins(16, 10.0);
        for x in &mut b {
            x.mean[Engine::VideoProcessing as usize] = 8.0;
            x.mean[Engine::VideoDecode as usize] = 5.0;
        }
        let s = file_suggestions(&video(4_000_000, 30.0), &b, (2560, 1440), &["HEVC".to_string(), "H.264".to_string()]);
        assert!(s.iter().any(|x| x == "Pre-scale the video to the monitor's resolution (2560×1440) to cut scaling work."), "{s:?}");
        assert!(s.iter().any(|x| x == "This GPU decodes HEVC in hardware; re-encoding to it can lower the bitrate at the same quality."), "{s:?}");
        let same_size = file_suggestions(&video(4_000_000, 30.0), &b, (1920, 1080), &[]);
        assert!(same_size.is_empty(), "{same_size:?}");
    }
}
