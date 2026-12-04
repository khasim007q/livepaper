//! The wallpapers chosen before, most recent first, for the Previous wallpapers window.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How many previous wallpapers are remembered.
pub const MAX_RECENT: usize = 12;

/// One wallpaper chosen before.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentEntry {
    /// The file the user chose (the `.gif` for a GIF, so its name reads right).
    pub file: PathBuf,
    /// When it was last chosen, in Unix seconds.
    pub last_used: i64,
    /// For a GIF: the converted MP4 it plays as (what the monitor's config holds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plays: Option<PathBuf>,
    /// The video's own width and height, once its preview has been made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<(u32, u32)>,
}

/// Which view the Previous wallpapers window shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum HistoryView {
    #[default]
    Previews,
    List,
}

/// Windows paths: the same file whatever the letter case.
pub fn same_path(a: &Path, b: &Path) -> bool {
    a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

/// Puts `file` first (adding it if new), keeping at most [`MAX_RECENT`] entries.
/// A known size is kept; `plays` is replaced.
pub fn touch(list: &mut Vec<RecentEntry>, file: &Path, plays: Option<&Path>, now: i64) {
    let size = list.iter().position(|e| same_path(&e.file, file)).and_then(|i| list.remove(i).size);
    list.insert(0, RecentEntry { file: file.to_owned(), last_used: now, plays: plays.map(Path::to_owned), size });
    list.truncate(MAX_RECENT);
}

/// Removes `file`; false if it wasn't there.
pub fn remove(list: &mut Vec<RecentEntry>, file: &Path) -> bool {
    let before = list.len();
    list.retain(|e| !same_path(&e.file, file));
    list.len() != before
}

/// The entry a monitor is playing: its config holds either the file or, for a GIF, `plays`.
pub fn find_playing<'a>(list: &'a [RecentEntry], monitor_file: &Path) -> Option<&'a RecentEntry> {
    list.iter().find(|e| same_path(&e.file, monitor_file) || e.plays.as_deref().is_some_and(|p| same_path(p, monitor_file)))
}

/// The entries whose files still exist. Missing ones stay in the history, so a
/// reconnected drive brings them back.
pub fn visible(list: &[RecentEntry], exists: impl Fn(&Path) -> bool) -> Vec<RecentEntry> {
    list.iter().filter(|e| exists(&e.file)).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn touch_adds_to_front_and_caps_at_12() {
        let mut list = Vec::new();
        for t in 1..=13 {
            touch(&mut list, &p(&format!(r"C:\v\{t}.mp4")), None, t);
        }
        assert_eq!(list.len(), 12);
        assert_eq!(list[0].file, p(r"C:\v\13.mp4"));
        assert!(!list.iter().any(|e| e.file == p(r"C:\v\1.mp4")));
    }

    #[test]
    fn touch_existing_moves_to_front_case_insensitive() {
        let mut list = Vec::new();
        touch(&mut list, &p(r"C:\v\A.mp4"), None, 1);
        touch(&mut list, &p(r"C:\v\b.mp4"), None, 2);
        touch(&mut list, &p(r"c:\V\a.MP4"), None, 9);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].last_used, 9);
        assert_eq!(list[0].file, p(r"c:\V\a.MP4"));
    }

    #[test]
    fn touching_same_gif_keeps_one_entry() {
        let mut list = Vec::new();
        touch(&mut list, &p(r"C:\g\x.gif"), Some(&p(r"C:\cache\h1.mp4")), 1);
        touch(&mut list, &p(r"C:\g\x.gif"), Some(&p(r"C:\cache\h2.mp4")), 2);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].plays.as_deref(), Some(Path::new(r"C:\cache\h2.mp4")));
    }

    #[test]
    fn remove_returns_whether_found() {
        let mut list = Vec::new();
        touch(&mut list, &p(r"C:\v\a.mp4"), None, 1);
        assert!(remove(&mut list, &p(r"C:\V\A.MP4")));
        assert!(list.is_empty());
        assert!(!remove(&mut list, &p(r"C:\v\a.mp4")));
    }

    #[test]
    fn visible_hides_missing_without_deleting() {
        let mut list = Vec::new();
        touch(&mut list, &p(r"C:\v\gone.mp4"), None, 1);
        touch(&mut list, &p(r"C:\v\here.mp4"), None, 2);
        let missing = p(r"C:\v\gone.mp4");
        let shown = visible(&list, |f| f != missing);
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].file, p(r"C:\v\here.mp4"));
        assert_eq!(list.len(), 2);
    }

    #[test]
    fn find_playing_matches_plays_path() {
        let mut list = Vec::new();
        touch(&mut list, &p(r"C:\g\x.gif"), Some(&p(r"C:\cache\h1.mp4")), 1);
        touch(&mut list, &p(r"C:\v\a.mp4"), None, 2);
        assert_eq!(find_playing(&list, &p(r"C:\cache\h1.mp4")).map(|e| e.file.clone()), Some(p(r"C:\g\x.gif")));
        assert_eq!(find_playing(&list, &p(r"C:\v\A.mp4")).map(|e| e.file.clone()), Some(p(r"C:\v\a.mp4")));
        assert!(find_playing(&list, &p(r"C:\v\other.mp4")).is_none());
    }
}
