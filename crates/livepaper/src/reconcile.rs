//! Deciding what plays where, from the current monitors and the config.

use crate::platform::windows::monitors::{AdapterId, MonitorInfo};
use livepaper_core::config::{Config, FitMode};
use std::collections::BTreeMap;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::windows::monitors::{AdapterId, MonitorInfo};
    use livepaper_core::config::{Config, FitMode, MonitorConfig};
    use livepaper_core::geometry::Rect;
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
}
