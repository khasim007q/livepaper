//! Decides when each video frame is due, independent of monitor refresh rate.
//!
//! All times are microseconds on one monotonic clock. A frame with timestamp
//! `pts` is due at `base + pts`.

/// Frames this close to their due time (or later) are shown rather than waited for.
const EARLY_TOLERANCE_US: i64 = 1_000;
/// A frame due further ahead than this is a timestamp jump, not a hold.
pub const MAX_HOLD_US: i64 = 5_000_000;
/// Further behind than this, re-anchor instead of dropping frames to catch up.
pub const MAX_LATE_US: i64 = 1_000_000;
/// Shortest loop: one frame at 30 fps.
pub const MIN_LOOP_US: i64 = 33_333;

/// Length of one loop: from the first frame's timestamp to the end of the last frame.
/// Files saved from web players often start at a non-zero timestamp, so the end
/// time alone would add a pause at every loop seam.
pub fn loop_span(first_pts_us: Option<i64>, last_end_us: i64, container_us: i64) -> i64 {
    let span = last_end_us - first_pts_us.unwrap_or(0);
    if first_pts_us.is_some() && last_end_us > 0 && span > 0 {
        span.max(MIN_LOOP_US)
    } else {
        container_us.max(MIN_LOOP_US)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameDecision {
    /// Sleep until this absolute time, then decide again.
    WaitUntil(i64),
    /// Show this frame now.
    Present,
    /// Skip this frame: the next one is already due.
    Drop,
}

#[derive(Clone, Debug)]
pub struct FrameClock {
    base_us: i64,
    paused_at: Option<i64>,
}

impl FrameClock {
    /// Starts a clock on which pts 0 is due at `now_us`.
    pub fn new(now_us: i64) -> Self {
        FrameClock { base_us: now_us, paused_at: None }
    }

    pub fn due_us(&self, pts_us: i64) -> i64 {
        self.base_us + pts_us
    }

    pub fn decide(&self, now_us: i64, pts_us: i64, next_pts_us: Option<i64>) -> FrameDecision {
        let due = self.due_us(pts_us);
        if now_us < due - EARLY_TOLERANCE_US {
            FrameDecision::WaitUntil(due)
        } else if next_pts_us.is_some_and(|n| now_us >= self.due_us(n)) {
            FrameDecision::Drop
        } else {
            FrameDecision::Present
        }
    }

    /// Call after looping back to the start of a video of this duration.
    /// Re-anchors the clock so the frame at `pts_us` is due now, when its timestamp is
    /// far from where playback is (a jump in the file's timestamps). Otherwise a jump
    /// back means dropping frames without showing any, and a jump forward means a
    /// frozen picture until the far-off time. Returns true if it re-anchored.
    pub fn resync(&mut self, now_us: i64, pts_us: i64) -> bool {
        let early = self.due_us(pts_us) - now_us;
        if early > MAX_HOLD_US || -early > MAX_LATE_US {
            self.base_us = now_us - pts_us;
            return true;
        }
        false
    }

    pub fn wrap(&mut self, duration_us: i64) {
        self.base_us += duration_us;
    }

    pub fn pause(&mut self, now_us: i64) {
        if self.paused_at.is_none() {
            self.paused_at = Some(now_us);
        }
    }

    /// Resumes so playback continues from the position it was paused at.
    pub fn resume(&mut self, now_us: i64) {
        if let Some(at) = self.paused_at.take() {
            self.base_us += now_us - at;
        }
    }

    pub fn is_paused(&self) -> bool {
        self.paused_at.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_waits_presents_drops() {
        let c = FrameClock::new(1_000_000);
        assert_eq!(c.due_us(33_333), 1_033_333);
        assert_eq!(c.decide(995_000, 0, Some(33_333)), FrameDecision::WaitUntil(1_000_000));
        assert_eq!(c.decide(1_000_500, 0, Some(33_333)), FrameDecision::Present);
        assert_eq!(c.decide(1_040_000, 0, Some(33_333)), FrameDecision::Drop);
        assert_eq!(c.decide(1_040_000, 0, None), FrameDecision::Present);
    }

    #[test]
    fn clock_wrap_and_pause() {
        let mut c = FrameClock::new(1_000_000);
        c.wrap(2_000_000);
        assert_eq!(c.due_us(0), 3_000_000);
        let mut c = FrameClock::new(1_000_000);
        c.pause(1_100_000);
        c.resume(1_600_000);
        assert_eq!(c.due_us(0), 1_500_000);
    }

    #[test]
    fn resync_reanchors_far_behind_frames() {
        let mut c = FrameClock::new(0);
        // Due 5 s ago (a timestamp jump backwards): show it now instead of dropping forever.
        assert!(c.resync(10_000_000, 5_000_000));
        assert_eq!(c.decide(10_000_000, 5_000_000, Some(5_033_333)), FrameDecision::Present);
        assert_eq!(c.due_us(5_033_333), 10_033_333);
    }

    #[test]
    fn resync_reanchors_far_ahead_frames() {
        let mut c = FrameClock::new(0);
        // A frame an hour away (a timestamp jump forwards) would freeze the picture.
        assert!(c.resync(1_000_000, 3_600_000_000));
        assert_eq!(c.due_us(3_600_000_000), 1_000_000);
    }

    #[test]
    fn resync_leaves_normal_timing_alone() {
        let mut c = FrameClock::new(1_000_000);
        assert!(!c.resync(1_000_000, 33_333)); // due in 33 ms
        assert!(!c.resync(1_300_000, 0)); // 300 ms late: dropping catches up
        assert!(!c.resync(1_000_000, 2_000_000)); // a 2 s hold
        assert_eq!(c.due_us(0), 1_000_000);
    }

    #[test]
    fn loop_span_is_measured_from_the_first_frame() {
        assert_eq!(loop_span(Some(500_000), 2_500_000, 0), 2_000_000);
        assert_eq!(loop_span(Some(0), 2_000_000, 0), 2_000_000);
        // Nothing usable: fall back to the container's duration, then one frame.
        assert_eq!(loop_span(None, 0, 3_000_000), 3_000_000);
        assert_eq!(loop_span(Some(100), 100, 0), MIN_LOOP_US);
    }

    #[test]
    fn double_pause_and_resume_without_pause_are_harmless() {
        let mut c = FrameClock::new(0);
        c.resume(500);
        assert_eq!(c.due_us(0), 0);
        c.pause(100);
        c.pause(300);
        c.resume(1_100);
        assert_eq!(c.due_us(0), 1_000);
    }
}
