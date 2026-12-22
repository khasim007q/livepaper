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
/// Maximum plausible final-frame tail duration when typical frame spacing is unknown.
pub const MAX_UNBOUNDED_TAIL_US: i64 = 250_000;
/// Maximum hold allowed immediately after resuming from pause before re-anchoring to now.
pub const MAX_RESUME_HOLD_US: i64 = 250_000;

/// Duration to hold the final frame before wrapping to loop N+1.
///
/// MP4 files with a longer audio track or edit-list padding often report a huge
/// sample duration (several seconds) on the last video frame. When `typical_step_us`
/// is known from normal frames in the loop, an outlier tail (> 3x the typical step
/// and > 250 ms) is clamped back to the typical step so looping never stalls.
pub fn seam_duration_us(reported_last_dur_us: i64, typical_step_us: Option<i64>) -> i64 {
    match typical_step_us.filter(|&s| s > 0) {
        Some(step) => {
            let fallback = step.clamp(MIN_LOOP_US / 4, MAX_HOLD_US);
            if reported_last_dur_us <= 0 {
                fallback
            } else {
                let outlier_cap = step.saturating_mul(3).clamp(MAX_UNBOUNDED_TAIL_US, MAX_HOLD_US);
                if reported_last_dur_us > outlier_cap { fallback } else { reported_last_dur_us.max(1) }
            }
        }
        None => {
            if reported_last_dur_us > 0 {
                reported_last_dur_us.min(MAX_UNBOUNDED_TAIL_US)
            } else {
                MIN_LOOP_US
            }
        }
    }
}

/// Length of one loop: from the first frame's timestamp to the end of the last frame.
/// Files saved from web players often start at a non-zero timestamp, so the end
/// time alone would add a pause at every loop seam.
pub fn loop_span(first_pts_us: Option<i64>, last_end_us: i64, container_us: i64) -> i64 {
    let span = last_end_us.saturating_sub(first_pts_us.unwrap_or(0));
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
        self.base_us.saturating_add(pts_us)
    }

    pub fn decide(&self, now_us: i64, pts_us: i64, next_pts_us: Option<i64>) -> FrameDecision {
        let due = self.due_us(pts_us);
        if now_us < due.saturating_sub(EARLY_TOLERANCE_US) {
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
        let early = self.due_us(pts_us).saturating_sub(now_us);
        if !(-MAX_LATE_US..=MAX_HOLD_US).contains(&early) {
            self.base_us = now_us.saturating_sub(pts_us);
            return true;
        }
        false
    }

    pub fn wrap(&mut self, duration_us: i64) {
        self.base_us = self.base_us.saturating_add(duration_us);
    }

    /// Anchors the clock so that `pts_us` is due at exactly `due_us`.
    pub fn anchor(&mut self, due_us: i64, pts_us: i64) {
        self.base_us = due_us.saturating_sub(pts_us);
    }

    /// Wraps seamlessly from the last frame (`prev_pts_us`) held for `seam_dur_us`
    /// onto the next loop's first frame (`next_first_pts_us`), regardless of whether
    /// rewinding shifted the starting timestamp.
    pub fn wrap_to_seam(&mut self, prev_pts_us: i64, seam_dur_us: i64, next_first_pts_us: i64) {
        let next_due = self.due_us(prev_pts_us).saturating_add(seam_dur_us.max(1));
        self.base_us = next_due.saturating_sub(next_first_pts_us);
    }

    pub fn pause(&mut self, now_us: i64) {
        if self.paused_at.is_none() {
            self.paused_at = Some(now_us);
        }
    }

    /// Resumes so playback continues from the position it was paused at.
    pub fn resume(&mut self, now_us: i64) {
        if let Some(at) = self.paused_at.take() {
            self.base_us = self.base_us.saturating_add(now_us.saturating_sub(at));
        }
    }

    /// After resuming from pause, if the current frame would still sit idle far in
    /// the future (e.g. a timestamp gap), re-anchor it to `now_us` so playback moves.
    pub fn resync_after_resume(&mut self, now_us: i64, pts_us: i64) -> bool {
        if self.due_us(pts_us).saturating_sub(now_us) > MAX_RESUME_HOLD_US {
            self.base_us = now_us.saturating_sub(pts_us);
            return true;
        }
        false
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

    #[test]
    fn seam_duration_clamps_padded_audio_tail_but_keeps_slow_slideshows() {
        // 30 fps clip with a 3.5 s audio-padded last frame clamps back to ~33.3 ms.
        assert_eq!(seam_duration_us(3_500_000, Some(33_333)), 33_333);
        // Normal 30 fps last frame is kept intact.
        assert_eq!(seam_duration_us(33_333, Some(33_333)), 33_333);
        // Zero/missing last frame duration falls back to typical step.
        assert_eq!(seam_duration_us(0, Some(16_667)), 16_667);
        // Genuine slow slideshow (1.5 s per frame) keeps its normal 1.5 s hold.
        assert_eq!(seam_duration_us(1_500_000, Some(1_500_000)), 1_500_000);
        // Unknown typical step caps excessive tail to MAX_UNBOUNDED_TAIL_US.
        assert_eq!(seam_duration_us(4_000_000, None), MAX_UNBOUNDED_TAIL_US);
    }

    #[test]
    fn wrap_to_seam_handles_shifted_rewind_first_pts() {
        let mut c = FrameClock::new(1_000_000);
        // Last frame of loop 0 was at pts = 9_966_667 (due at 10_966_667), seam step 33_333.
        // After rewind, loop 1 starts at a shifted pts = 1_500_000 (edit-list offset).
        c.wrap_to_seam(9_966_667, 33_333, 1_500_000);
        // Next frame must be due immediately at 11_000_000, with zero 1.5 s stall.
        assert_eq!(c.due_us(1_500_000), 11_000_000);
    }

    #[test]
    fn anchor_and_resync_after_resume_eliminate_stale_holds() {
        let mut c = FrameClock::new(1_000_000);
        // Video starting at non-zero pts (2 s) anchors cleanly to now.
        c.anchor(1_000_000, 2_000_000);
        assert_eq!(c.due_us(2_000_000), 1_000_000);

        // If a frame was somehow stuck 3 s ahead, pausing and resuming re-anchors it.
        c.pause(1_000_000);
        c.resume(1_500_000);
        assert!(c.resync_after_resume(1_500_000, 5_000_000));
        assert_eq!(c.due_us(5_000_000), 1_500_000);
        // Normal frame due 33 ms ahead is left untouched.
        assert!(!c.resync_after_resume(1_500_000, 5_033_333));
    }

    #[test]
    fn extreme_pts_never_overflow() {
        let mut c = FrameClock::new(1_000_000);
        assert_eq!(c.due_us(i64::MAX), i64::MAX);
        assert_eq!(c.decide(0, i64::MAX, Some(i64::MAX)), FrameDecision::WaitUntil(i64::MAX));
        assert_eq!(c.decide(0, i64::MIN, None), FrameDecision::Present);

        c.anchor(1_000_000, i64::MIN);
        assert_eq!(c.due_us(0), i64::MAX);
        c.wrap(i64::MAX);
        assert_eq!(c.due_us(0), i64::MAX);

        c.anchor(0, i64::MAX);
        c.pause(i64::MIN);
        c.resume(i64::MAX);
        assert_eq!(c.due_us(0), i64::MAX.saturating_add(0i64.saturating_sub(i64::MAX)));

        let mut c2 = FrameClock::new(i64::MIN);
        assert_eq!(c2.decide(i64::MIN, 0, None), FrameDecision::Present);
        c2.wrap(i64::MIN);
        assert_eq!(c2.due_us(i64::MIN), i64::MIN);

        assert_eq!(loop_span(Some(i64::MIN), i64::MAX, 0), i64::MAX);
    }
}
