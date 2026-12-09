//! Persistent user settings (`%APPDATA%\Livepaper\config.toml`).

use crate::history::{self, HistoryView, RecentEntry};
use serde::{Deserialize, Serialize};
use std::io;
use std::path::{Path, PathBuf};

/// How a video is placed on a monitor whose aspect ratio differs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FitMode {
    /// Crop to cover the whole monitor.
    #[default]
    Fill,
    /// Show the whole video, with black bars.
    Fit,
}

/// Settings for one monitor, keyed by its stable device id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorConfig {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<PathBuf>,
    #[serde(default)]
    pub fit: FitMode,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub first_run_done: bool,
    #[serde(default, rename = "monitor")]
    pub monitors: Vec<MonitorConfig>,
    /// Wallpapers chosen before, most recent first.
    #[serde(default, rename = "recent")]
    pub recent: Vec<RecentEntry>,
    /// The history has been seeded from the monitors' files (done once, on upgrade).
    #[serde(default)]
    pub recent_seeded: bool,
    #[serde(default)]
    pub ui: UiPrefs,
}

/// Remembered window choices.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiPrefs {
    #[serde(default)]
    pub history_view: HistoryView,
}

impl Config {
    /// Loads settings. A missing file gives defaults; an unreadable one is
    /// renamed to `config.toml.bad` and defaults are used.
    pub fn load(path: &Path) -> Config {
        let Ok(text) = std::fs::read_to_string(path) else {
            return Config::default();
        };
        match toml::from_str(&text) {
            Ok(c) => c,
            Err(_) => {
                let mut bad = path.as_os_str().to_owned();
                bad.push(".bad");
                let _ = std::fs::rename(path, PathBuf::from(bad));
                Config::default()
            }
        }
    }

    /// Writes atomically: a temp file is written, then renamed over the target.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self).map_err(io::Error::other)?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }

    /// Once: starts the history with each monitor's current file. Files in Livepaper's
    /// cache (converted GIFs, whose original path isn't known) are skipped.
    pub fn seed_recent(&mut self, cache_dir: &Path, now: i64) {
        if self.recent_seeded {
            return;
        }
        let cache = cache_dir.to_string_lossy().to_lowercase();
        let files: Vec<PathBuf> = self.monitors.iter().filter_map(|m| m.file.clone()).collect();
        for f in files.iter().rev() {
            if !f.to_string_lossy().to_lowercase().starts_with(&cache) {
                history::touch(&mut self.recent, f, None, now);
            }
        }
        self.recent_seeded = true;
    }

    pub fn monitor(&self, id: &str) -> Option<&MonitorConfig> {
        self.monitors.iter().find(|m| m.id == id)
    }

    /// Returns the entry for `id`, inserting a default one if absent.
    pub fn monitor_entry(&mut self, id: &str) -> &mut MonitorConfig {
        let i = match self.monitors.iter().position(|m| m.id == id) {
            Some(i) => i,
            None => {
                self.monitors.push(MonitorConfig { id: id.to_owned(), ..Default::default() });
                self.monitors.len() - 1
            }
        };
        &mut self.monitors[i]
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    pub(crate) fn tempdir_in_target() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join("livepaper-test").join(format!(
            "t-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const MON: &str = r"\\?\DISPLAY#ACR1281#x";

    #[test]
    fn roundtrip_preserves_monitors() {
        let dir = tempdir_in_target();
        let p = dir.join("config.toml");
        let mut c = Config::default();
        c.monitor_entry(MON).file = Some(r"C:\vids\café.mp4".into());
        c.monitor_entry(MON).fit = FitMode::Fit;
        c.save(&p).unwrap();
        let back = Config::load(&p);
        assert_eq!(back.monitors.len(), 1);
        assert_eq!(back.monitor(MON).unwrap().fit, FitMode::Fit);
        assert_eq!(back.monitors[0].file.as_deref(), Some(Path::new(r"C:\vids\café.mp4")));
    }

    #[test]
    fn missing_file_gives_default() {
        assert_eq!(Config::load(Path::new(r"Z:\nope\config.toml")), Config::default());
    }

    #[test]
    fn corrupt_file_is_moved_aside() {
        let dir = tempdir_in_target();
        let p = dir.join("config.toml");
        std::fs::write(&p, "this is = = not toml").unwrap();
        assert_eq!(Config::load(&p), Config::default());
        assert!(dir.join("config.toml.bad").exists());
    }

    #[test]
    fn recent_roundtrips_with_view() {
        use crate::history::{HistoryView, RecentEntry};
        let dir = tempdir_in_target();
        let p = dir.join("config.toml");
        let mut c = Config::default();
        c.recent = vec![
            RecentEntry { file: r"C:\g\x.gif".into(), last_used: 5, plays: Some(r"C:\cache\h.mp4".into()), size: Some((800, 450)) },
            RecentEntry { file: r"C:\vids\café.mp4".into(), last_used: 3, plays: None, size: None },
        ];
        c.recent_seeded = true;
        c.ui.history_view = HistoryView::List;
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p), c);
    }

    #[test]
    fn old_config_without_recent_loads() {
        let dir = tempdir_in_target();
        let p = dir.join("config.toml");
        std::fs::write(&p, "paused = true\n").unwrap();
        let c = Config::load(&p);
        assert!(c.paused);
        assert!(c.recent.is_empty());
        assert!(!c.recent_seeded);
        assert_eq!(c.ui.history_view, crate::history::HistoryView::Previews);
    }

    #[test]
    fn seed_recent_skips_cache_files_and_runs_once() {
        let cache = PathBuf::from(r"C:\Users\x\AppData\Local\Livepaper\cache");
        let mut c = Config::default();
        c.monitor_entry("A").file = Some(r"C:\v\a.mp4".into());
        c.monitor_entry("B").file = Some(cache.join("abc.mp4"));
        c.seed_recent(&cache, 10);
        assert_eq!(c.recent.len(), 1);
        assert_eq!(c.recent[0].file, PathBuf::from(r"C:\v\a.mp4"));
        assert!(c.recent_seeded);
        c.recent.clear();
        c.seed_recent(&cache, 11);
        assert!(c.recent.is_empty());
    }

    #[test]
    fn absent_monitor_entry_is_kept() {
        let mut c = Config::default();
        c.monitor_entry("A");
        c.monitor_entry("B");
        assert_eq!(c.monitors.len(), 2);
        c.monitor_entry("A");
        assert_eq!(c.monitors.len(), 2);
    }
}
