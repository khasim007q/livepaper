//! Decides when each video frame is due, independent of monitor refresh rate.
//!
//! All times are microseconds on one monotonic clock. A frame with timestamp
//! `pts` is due at `base + pts`.

/// Frames this close to their due time (or later) are shown rather than waited for.
const EARLY_TOLERANCE_US: i64 = 1_000;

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
