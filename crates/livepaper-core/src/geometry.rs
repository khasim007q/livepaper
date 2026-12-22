//! Rectangles and video-to-monitor placement.

use crate::config::FitMode;

/// Integer rectangle, right/bottom exclusive (Win32 RECT semantics).
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Hash)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Rect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
    /// True if `other` lies entirely inside `self` (edges may touch).
    pub fn contains_rect(&self, other: &Rect) -> bool {
        self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }
}

fn centered(outer: u32, inner: u32) -> (i32, i32) {
    let off = (outer as i64 - inner as i64) / 2;
    (off as i32, (off + inner as i64) as i32)
}

/// Computes the source crop and destination placement for showing a `src`-sized
/// video on a `dst`-sized monitor. `None` if any dimension is zero.
pub fn fit_rects(src: (u32, u32), dst: (u32, u32), mode: FitMode) -> Option<(Rect, Rect)> {
    let (sw, sh) = src;
    let (dw, dh) = dst;
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return None;
    }
    let full_src = Rect { left: 0, top: 0, right: sw as i32, bottom: sh as i32 };
    let full_dst = Rect { left: 0, top: 0, right: dw as i32, bottom: dh as i32 };
    // Compare aspect ratios exactly: sw/sh vs dw/dh.
    let src_wider = (sw as u64) * (dh as u64) > (dw as u64) * (sh as u64);
    let scaled = |a: u32, num: u32, den: u32| -> u32 {
        ((a as f64) * (num as f64) / (den as f64)).round() as u32
    };
    Some(match mode {
        FitMode::Fill => {
            if src_wider {
                let w = scaled(sh, dw, dh).clamp(1, sw);
                let (l, r) = centered(sw, w);
                (Rect { left: l, top: 0, right: r, bottom: sh as i32 }, full_dst)
            } else {
                let h = scaled(sw, dh, dw).clamp(1, sh);
                let (t, b) = centered(sh, h);
                (Rect { left: 0, top: t, right: sw as i32, bottom: b }, full_dst)
            }
        }
        FitMode::Fit => {
            if src_wider {
                let h = scaled(dw, sh, sw).clamp(1, dh);
                let (t, b) = centered(dh, h);
                (full_src, Rect { left: 0, top: t, right: dw as i32, bottom: b })
            } else {
                let w = scaled(dh, sw, sh).clamp(1, dw);
                let (l, r) = centered(dw, w);
                (full_src, Rect { left: l, top: 0, right: r, bottom: dh as i32 })
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::FitMode;

    fn r(left: i32, top: i32, right: i32, bottom: i32) -> Rect {
        Rect { left, top, right, bottom }
    }

    #[test]
    fn fill_same_aspect_is_identity() {
        let (s, d) = fit_rects((1920, 1080), (2560, 1440), FitMode::Fill).unwrap();
        assert_eq!(s, r(0, 0, 1920, 1080));
        assert_eq!(d, r(0, 0, 2560, 1440));
    }

    #[test]
    fn fill_portrait_crops_height() {
        let (s, d) = fit_rects((1080, 1920), (1920, 1080), FitMode::Fill).unwrap();
        assert_eq!(s, r(0, 656, 1080, 1264));
        assert_eq!(d, r(0, 0, 1920, 1080));
    }

    #[test]
    fn fill_ultrawide_crops_width() {
        let (s, _) = fit_rects((2560, 1080), (1920, 1080), FitMode::Fill).unwrap();
        assert_eq!(s, r(320, 0, 2240, 1080));
    }

    #[test]
    fn fit_portrait_letterboxes() {
        let (s, d) = fit_rects((1080, 1920), (1920, 1080), FitMode::Fit).unwrap();
        assert_eq!(s, r(0, 0, 1080, 1920));
        assert_eq!(d, r(656, 0, 1264, 1080));
    }

    #[test]
    fn zero_size_is_none() {
        assert!(fit_rects((0, 1080), (1920, 1080), FitMode::Fill).is_none());
    }

    #[test]
    fn contains_is_inclusive() {
        assert!(r(-8, -8, 2568, 1408).contains_rect(&r(0, 0, 2560, 1392)));
        assert!(r(0, 0, 10, 10).contains_rect(&r(0, 0, 10, 10)));
        assert!(!r(0, 0, 10, 10).contains_rect(&r(0, 0, 11, 10)));
    }

    #[test]
    fn extreme_aspect_ratios_never_produce_zero_rects() {
        for (src, dst) in [((100_000, 1), (100, 100)), ((1, 100_000), (100, 100)), ((100, 100), (100_000, 1)), ((100, 100), (1, 100_000))] {
            for mode in [FitMode::Fill, FitMode::Fit] {
                let (s, d) = fit_rects(src, dst, mode).unwrap();
                assert!(s.width() >= 1 && s.height() >= 1, "zero src rect {s:?} for {src:?} -> {dst:?} ({mode:?})");
                assert!(d.width() >= 1 && d.height() >= 1, "zero dst rect {d:?} for {src:?} -> {dst:?} ({mode:?})");
            }
        }
    }
}
