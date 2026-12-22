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

fn default_true() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub autostart: bool,
    #[serde(default)]
    pub first_run_done: bool,
    #[serde(default = "default_true")]
    pub auto_update: bool,
    #[serde(default)]
    pub last_update_check: i64,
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

impl Default for Config {
    fn default() -> Self {
        Self {
            paused: false,
            autostart: false,
            first_run_done: false,
            auto_update: true,
            last_update_check: 0,
            monitors: Vec::new(),
            recent: Vec::new(),
            recent_seeded: false,
            ui: UiPrefs::default(),
        }
    }
}

/// Remembered window choices.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UiPrefs {
    #[serde(default)]
    pub history_view: HistoryView,
}

fn move_corrupt_aside(path: &Path) {
    let mut bad = path.as_os_str().to_owned();
    bad.push(".bad");
    let _ = std::fs::rename(path, PathBuf::from(bad));
}

impl Config {
    /// Loads settings and reports whether the config path is safe to overwrite.
    ///
    /// - Missing file (`NotFound`) → `(Config::default(), true)`.
    /// - Transient I/O, permission, or file-sharing error → `(Config::default(), false)`
    ///   without renaming or clobbering the existing file.
    /// - Invalid UTF-8 or malformed TOML → renames the file to `.bad` and returns
    ///   `(Config::default(), true)`.
    pub fn load_checked(path: &Path) -> (Config, bool) {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return (Config::default(), true),
            Err(_) => return (Config::default(), false),
        };
        let Ok(text) = String::from_utf8(bytes) else {
            move_corrupt_aside(path);
            return (Config::default(), true);
        };
        match toml::from_str(&text) {
            Ok(c) => (c, true),
            Err(_) => {
                move_corrupt_aside(path);
                (Config::default(), true)
            }
        }
    }

    /// Loads settings. A missing file gives defaults; a corrupt one is
    /// renamed to `config.toml.bad` and defaults are used.
    pub fn load(path: &Path) -> Config {
        Self::load_checked(path).0
    }

    /// Writes atomically: a PID-unique temp file is written and flushed to disk,
    /// then renamed over the target.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        use std::io::Write;
        if let Some(dir) = path.parent()
            && !dir.as_os_str().is_empty()
        {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self).map_err(io::Error::other)?;
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(format!(".{}.tmp", std::process::id()));
        let tmp = PathBuf::from(tmp);
        let write_res = (|| -> io::Result<()> {
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(text.as_bytes())?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        Ok(())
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
        let c = Config {
            recent: vec![
                RecentEntry { file: r"C:\g\x.gif".into(), last_used: 5, plays: Some(r"C:\cache\h.mp4".into()), size: Some((800, 450)) },
                RecentEntry { file: r"C:\vids\café.mp4".into(), last_used: 3, plays: None, size: None },
            ],
            recent_seeded: true,
            ui: UiPrefs { history_view: HistoryView::List },
            ..Default::default()
        };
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

    #[test]
    fn auto_update_defaults_true_on_default_and_old_config() {
        assert!(Config::default().auto_update);
        assert_eq!(Config::default().last_update_check, 0);

        let dir = tempdir_in_target();
        let p = dir.join("config.toml");
        std::fs::write(&p, "paused = false\nautostart = true\n").unwrap();
        let (c, writable) = Config::load_checked(&p);
        assert!(writable);
        assert!(c.autostart);
        assert!(c.auto_update, "old configs without auto_update must default to true");
        assert_eq!(c.last_update_check, 0);
    }

    #[test]
    fn update_fields_roundtrip() {
        let dir = tempdir_in_target();
        let p = dir.join("config.toml");
        let c = Config {
            auto_update: false,
            last_update_check: 1_765_000_123,
            ..Default::default()
        };
        c.save(&p).unwrap();

        let (back, writable) = Config::load_checked(&p);
        assert!(writable);
        assert!(!back.auto_update);
        assert_eq!(back.last_update_check, 1_765_000_123);
        assert_eq!(back, c);
    }

    #[test]
    fn load_checked_missing_file_is_writable() {
        let dir = tempdir_in_target();
        let p = dir.join("does-not-exist.toml");
        let (c, writable) = Config::load_checked(&p);
        assert_eq!(c, Config::default());
        assert!(writable);
    }

    #[test]
    fn load_checked_invalid_utf8_renames_to_bad_and_is_writable() {
        let dir = tempdir_in_target();
        let p = dir.join("config.toml");
        std::fs::write(&p, [0xFFu8, 0xFE, 0x00, 0x80]).unwrap();
        let (c, writable) = Config::load_checked(&p);
        assert_eq!(c, Config::default());
        assert!(writable);
        assert!(!p.exists());
        assert!(dir.join("config.toml.bad").exists());
    }

    #[test]
    fn load_checked_corrupt_toml_renames_to_bad_and_is_writable() {
        let dir = tempdir_in_target();
        let p = dir.join("config.toml");
        std::fs::write(&p, "[[[not valid").unwrap();
        let (c, writable) = Config::load_checked(&p);
        assert_eq!(c, Config::default());
        assert!(writable);
        assert!(!p.exists());
        assert!(dir.join("config.toml.bad").exists());
    }

    #[cfg(windows)]
    #[test]
    fn load_checked_locked_file_is_not_writable_and_preserved() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempdir_in_target();
        let p = dir.join("config.toml");
        std::fs::write(&p, "paused = true\n").unwrap();

        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&p)
            .unwrap();

        let (c, writable) = Config::load_checked(&p);
        assert_eq!(c, Config::default());
        assert!(!writable, "transient sharing violation must not mark config writable");
        assert!(p.exists(), "locked config must not be renamed away");
        assert!(!dir.join("config.toml.bad").exists());
    }

    #[test]
    fn save_cleans_up_pid_temp_file_on_success_and_rename_error() {
        let dir = tempdir_in_target();
        let p = dir.join("config.toml");
        let c = Config { paused: true, ..Default::default() };
        c.save(&p).unwrap();
        assert_eq!(Config::load(&p), c);
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files after save: {leftovers:?}");

        // Rename over an existing directory fails; temp file must be removed.
        let as_dir = dir.join("not-a-file");
        std::fs::create_dir(&as_dir).unwrap();
        assert!(c.save(&as_dir).is_err());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover tmp files after failed save: {leftovers:?}");
    }
}
