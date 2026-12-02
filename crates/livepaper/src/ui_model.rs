//! Pure presentation logic for the tray: menu contents, tooltip text, pause reasons.

/// Why a monitor is paused. Empty = playing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct PauseReasons(pub u16);

impl PauseReasons {
    pub const USER: PauseReasons = PauseReasons(1);
    pub const COVERED: PauseReasons = PauseReasons(2);
    pub const FULLSCREEN_APP: PauseReasons = PauseReasons(4);
    pub const OCCLUDED: PauseReasons = PauseReasons(8);
    pub const LOCKED: PauseReasons = PauseReasons(16);
    pub const DISPLAY_OFF: PauseReasons = PauseReasons(32);
    pub const BATTERY_SAVER: PauseReasons = PauseReasons(64);
    pub const TELEMETRY_ISOLATION: PauseReasons = PauseReasons(128);

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
    pub fn contains(self, r: PauseReasons) -> bool {
        self.0 & r.0 == r.0 && r.0 != 0
    }
    pub fn insert(&mut self, r: PauseReasons) {
        self.0 |= r.0;
    }
    pub fn remove(&mut self, r: PauseReasons) {
        self.0 &= !r.0;
    }
    pub fn set(&mut self, r: PauseReasons, on: bool) {
        if on { self.insert(r) } else { self.remove(r) }
    }
}
