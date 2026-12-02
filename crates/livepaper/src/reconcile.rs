//! Deciding what plays where, from the current monitors and the config.

use crate::platform::windows::monitors::{AdapterId, MonitorInfo};
use livepaper_core::config::{Config, FitMode};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

/// What each GPU's playback thread should show. Monitors without a file are left
/// out, and so are adapters with nothing to play.
pub fn plan_assignments(monitors: &[MonitorInfo], cfg: &Config) -> BTreeMap<AdapterId, Vec<(MonitorInfo, PathBuf, FitMode)>> {
    let mut plan: BTreeMap<AdapterId, Vec<(MonitorInfo, PathBuf, FitMode)>> = BTreeMap::new();
    for m in monitors {
        let Some(mc) = cfg.monitor(&m.id) else { continue };
        let Some(file) = &mc.file else { continue };
        plan.entry(m.adapter).or_default().push((m.clone(), file.clone(), mc.fit));
    }
    plan
}

/// Whether a display or device change actually needs our windows rebuilt. Windows
/// reports any device plug-in (USB stick, headset) as a possible display change;
/// rebuilding for those would restart every video. Desktop windows are compared as
/// raw handles.
pub fn needs_rebuild(old: &[MonitorInfo], new: &[MonitorInfo], old_worker: Option<isize>, new_worker: Option<isize>, windows_alive: bool) -> bool {
    old_worker.is_none() || old_worker != new_worker || old != new || !windows_alive
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadAction {
    Spawn(AdapterId),
    Assign(AdapterId),
    Quit(AdapterId),
}

/// Turns running playback threads into the planned ones: quit threads whose GPU
/// has nothing to play (first, so an idle GPU is released), spawn the missing
/// ones, then hand every planned thread its assignments.
pub fn diff_threads<T>(running: &BTreeSet<AdapterId>, planned: &BTreeMap<AdapterId, T>) -> Vec<ThreadAction> {
    let quit = running.iter().filter(|a| !planned.contains_key(a)).map(|a| ThreadAction::Quit(*a));
    let spawn = planned.keys().filter(|a| !running.contains(a)).map(|a| ThreadAction::Spawn(*a));
    let assign = planned.keys().map(|a| ThreadAction::Assign(*a));
    quit.chain(spawn).chain(assign).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::windows::monitors::{AdapterId, MonitorInfo};
    use livepaper_core::config::{Config, FitMode, MonitorConfig};
    use livepaper_core::geometry::Rect;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::PathBuf;

    fn mon(id: &str, number: u32, adapter: i64) -> MonitorInfo {
        let rect = Rect { left: 0, top: 0, right: 1920, bottom: 1080 };
        MonitorInfo {
            id: id.into(),
            gdi_name: format!("\\\\.\\DISPLAY{number}"),
            rect,
            work: rect,
            primary: number == 1,
            adapter: AdapterId(adapter),
            adapter_name: "GPU".into(),
            number,
            refresh_hz: 60,
        }
    }

    #[test]
    fn rebuild_only_when_something_changed() {
        let a = vec![mon("A", 1, 1), mon("B", 2, 1)];
        // A USB stick or headset: same monitors, same desktop window, our windows alive.
        assert!(!needs_rebuild(&a, &a, Some(7), Some(7), true));
        // A monitor went away.
        assert!(needs_rebuild(&a, &a[..1], Some(7), Some(7), true));
        // A monitor moved / changed resolution.
        let mut moved = a.clone();
        moved[1].rect.left = 1920;
        assert!(needs_rebuild(&a, &moved, Some(7), Some(7), true));
        // Explorer made a new desktop window, or ours were destroyed with the old one.
        assert!(needs_rebuild(&a, &a, Some(7), Some(8), true));
        assert!(needs_rebuild(&a, &a, Some(7), Some(7), false));
        // Never attached yet.
        assert!(needs_rebuild(&a, &a, None, Some(7), true));
    }

    fn cfg(entries: &[(&str, Option<&str>, FitMode)]) -> Config {
        Config {
            monitors: entries.iter().map(|(id, f, fit)| MonitorConfig { id: id.to_string(), file: f.map(PathBuf::from), fit: *fit }).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn plan_skips_monitors_without_file() {
        let ms = [mon("a", 1, 7), mon("b", 2, 9), mon("c", 3, 9)];
        let c = cfg(&[("a", Some("x.mp4"), FitMode::Fill), ("b", None, FitMode::Fill)]);
        let plan = plan_assignments(&ms, &c);
        assert_eq!(plan.len(), 1, "adapter 9 has nothing to play");
        let a = &plan[&AdapterId(7)];
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].0.id, "a");
        assert_eq!(a[0].1, PathBuf::from("x.mp4"));
    }

    #[test]
    fn plan_groups_same_adapter() {
        let ms = [mon("a", 1, 7), mon("b", 2, 7), mon("c", 3, 9)];
        let c = cfg(&[("a", Some("x.mp4"), FitMode::Fill), ("b", Some("y.mp4"), FitMode::Fit), ("c", Some("x.mp4"), FitMode::Fill), ("gone", Some("z.mp4"), FitMode::Fill)]);
        let plan = plan_assignments(&ms, &c);
        assert_eq!(plan.len(), 2);
        let seven: Vec<(&str, FitMode)> = plan[&AdapterId(7)].iter().map(|(m, _, f)| (m.id.as_str(), *f)).collect();
        assert_eq!(seven, vec![("a", FitMode::Fill), ("b", FitMode::Fit)]);
        assert_eq!(plan[&AdapterId(9)].len(), 1);
    }

    fn planned(ids: &[i64]) -> BTreeMap<AdapterId, Vec<(MonitorInfo, PathBuf, FitMode)>> {
        ids.iter().map(|a| (AdapterId(*a), vec![(mon("m", 1, *a), PathBuf::from("x.mp4"), FitMode::Fill)])).collect()
    }

    fn running(ids: &[i64]) -> BTreeSet<AdapterId> {
        ids.iter().map(|a| AdapterId(*a)).collect()
    }

    #[test]
    fn reconcile_two_to_one_quits_nothing_when_same_adapter() {
        assert_eq!(diff_threads(&running(&[1]), &planned(&[1])), vec![ThreadAction::Assign(AdapterId(1))]);
    }

    #[test]
    fn reconcile_gpu_disappears() {
        assert_eq!(diff_threads(&running(&[1, 2]), &planned(&[1])), vec![ThreadAction::Quit(AdapterId(2)), ThreadAction::Assign(AdapterId(1))]);
    }

    #[test]
    fn reconcile_new_gpu() {
        assert_eq!(diff_threads(&running(&[]), &planned(&[1])), vec![ThreadAction::Spawn(AdapterId(1)), ThreadAction::Assign(AdapterId(1))]);
    }

    #[test]
    fn reconcile_orders_groups_and_adapters() {
        assert_eq!(
            diff_threads(&running(&[5, 3, 1]), &planned(&[4, 2, 1])),
            vec![
                ThreadAction::Quit(AdapterId(3)),
                ThreadAction::Quit(AdapterId(5)),
                ThreadAction::Spawn(AdapterId(2)),
                ThreadAction::Spawn(AdapterId(4)),
                ThreadAction::Assign(AdapterId(1)),
                ThreadAction::Assign(AdapterId(2)),
                ThreadAction::Assign(AdapterId(4)),
            ]
        );
    }

    #[test]
    fn reconcile_returning_monitor_keeps_config() {
        let ms = [mon("a", 1, 7)];
        let c = cfg(&[("a", Some("x.mp4"), FitMode::Fill), ("b", Some("y.mp4"), FitMode::Fit)]);
        let plan = plan_assignments(&ms, &c);
        assert_eq!(plan.values().map(Vec::len).sum::<usize>(), 1);
        assert_eq!(c.monitors.len(), 2, "the absent monitor's entry is kept for when it returns");
        // When it comes back, its saved file and fit resume.
        let back = plan_assignments(&[mon("a", 1, 7), mon("b", 2, 7)], &c);
        let b = back[&AdapterId(7)].iter().find(|(m, _, _)| m.id == "b").unwrap();
        assert_eq!((b.1.clone(), b.2), (PathBuf::from("y.mp4"), FitMode::Fit));
    }
}
