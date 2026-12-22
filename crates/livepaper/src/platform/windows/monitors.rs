//! Which monitors are active, where they are, and which GPU drives each.
//!
//! Nothing here assumes a vendor or GPU count: everything comes from
//! `QueryDisplayConfig` and DXGI at runtime.

use livepaper_core::geometry::Rect;
use std::collections::BTreeMap;
use windows::Win32::Devices::Display::*;
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, LPARAM, LUID, RECT, WIN32_ERROR};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
use windows::Win32::Graphics::Gdi::*;
use windows::core::BOOL;

/// A GPU, identified by its LUID packed into one integer.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct AdapterId(pub i64);

impl AdapterId {
    pub fn from_parts(high: i32, low: u32) -> Self {
        AdapterId(((high as i64) << 32) | low as i64)
    }
    pub fn from_luid(l: LUID) -> Self {
        Self::from_parts(l.HighPart, l.LowPart)
    }
    pub fn luid(self) -> LUID {
        LUID { LowPart: self.0 as u32, HighPart: (self.0 >> 32) as i32 }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    /// Stable id: the monitor's device interface path.
    pub id: String,
    /// GDI name such as `\\.\DISPLAY1`.
    pub gdi_name: String,
    /// Position in virtual-screen physical pixels.
    pub rect: Rect,
    /// Work area (excludes the taskbar).
    pub work: Rect,
    pub primary: bool,
    /// The GPU that renders this monitor's desktop.
    pub adapter: AdapterId,
    pub adapter_name: String,
    /// 1 = primary, then left-to-right, top-to-bottom.
    pub number: u32,
    pub refresh_hz: u32,
}

impl MonitorInfo {
    pub fn size(&self) -> (u32, u32) {
        (self.rect.width().max(0) as u32, self.rect.height().max(0) as u32)
    }
}

/// One active display path, before duplicate-mode grouping.
#[derive(Clone, Debug)]
pub struct RawPath {
    pub source_gdi: String,
    pub target_path: String,
    pub adapter: AdapterId,
    pub rect: Rect,
    pub work: Rect,
    pub primary: bool,
    pub refresh_hz: u32,
}

/// Groups clone (duplicate-mode) paths into one monitor and numbers them.
pub fn group_and_number(paths: Vec<RawPath>) -> Vec<MonitorInfo> {
    let mut by_source: BTreeMap<String, Vec<RawPath>> = BTreeMap::new();
    for p in paths {
        by_source.entry(p.source_gdi.clone()).or_default().push(p);
    }
    let mut out: Vec<MonitorInfo> = by_source
        .into_values()
        .map(|mut group| {
            group.sort_by(|a, b| a.target_path.cmp(&b.target_path));
            let first = &group[0];
            MonitorInfo {
                id: first.target_path.clone(),
                gdi_name: first.source_gdi.clone(),
                rect: first.rect,
                work: first.work,
                primary: group.iter().any(|p| p.primary),
                adapter: first.adapter,
                adapter_name: String::new(),
                number: 0,
                refresh_hz: group.iter().map(|p| p.refresh_hz).max().unwrap_or(0),
            }
        })
        .collect();
    out.sort_by_key(|m| (!m.primary, m.rect.left, m.rect.top));
    for (i, m) in out.iter_mut().enumerate() {
        m.number = i as u32 + 1;
    }
    out
}

fn wide_to_string(w: &[u16]) -> String {
    let end = w.iter().position(|&c| c == 0).unwrap_or(w.len());
    String::from_utf16_lossy(&w[..end])
}

fn rect(r: RECT) -> Rect {
    Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

struct GdiMonitor {
    rect: Rect,
    work: Rect,
    primary: bool,
}

fn gdi_monitors() -> BTreeMap<String, GdiMonitor> {
    unsafe extern "system" fn cb(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        let map = unsafe { &mut *(data.0 as *mut BTreeMap<String, GdiMonitor>) };
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(h, &mut mi.monitorInfo) }.as_bool() {
            map.insert(
                wide_to_string(&mi.szDevice),
                GdiMonitor {
                    rect: rect(mi.monitorInfo.rcMonitor),
                    work: rect(mi.monitorInfo.rcWork),
                    primary: mi.monitorInfo.dwFlags & 1 != 0 /* MONITORINFOF_PRIMARY */,
                },
            );
        }
        BOOL(1)
    }
    let mut map = BTreeMap::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(cb), LPARAM(&mut map as *mut _ as isize));
    }
    map
}

fn check(e: WIN32_ERROR) -> windows::core::Result<()> {
    e.ok()
}

fn active_paths() -> windows::core::Result<Vec<DISPLAYCONFIG_PATH_INFO>> {
    loop {
        let (mut np, mut nm) = (0u32, 0u32);
        unsafe { check(GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut np, &mut nm))? };
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); np as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); nm as usize];
        let r = unsafe {
            QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS, &mut np, paths.as_mut_ptr(), &mut nm, modes.as_mut_ptr(), None)
        };
        if r == ERROR_INSUFFICIENT_BUFFER {
            continue; // topology changed between the two calls
        }
        check(r)?;
        paths.truncate(np as usize);
        return Ok(paths);
    }
}

fn source_name(p: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut n = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
    n.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
    n.header.adapterId = p.sourceInfo.adapterId;
    n.header.id = p.sourceInfo.id;
    (unsafe { DisplayConfigGetDeviceInfo(&mut n.header) } == 0).then(|| wide_to_string(&n.viewGdiDeviceName))
}

fn target_path(p: &DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    let mut n = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
    n.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
    n.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
    n.header.adapterId = p.targetInfo.adapterId;
    n.header.id = p.targetInfo.id;
    (unsafe { DisplayConfigGetDeviceInfo(&mut n.header) } == 0).then(|| wide_to_string(&n.monitorDevicePath))
}

/// The DXGI description of an adapter, or a placeholder if it can't be read.
pub fn adapter_name(id: AdapterId) -> String {
    let name = || -> windows::core::Result<String> {
        let f: IDXGIFactory4 = unsafe { CreateDXGIFactory1()? };
        let a: IDXGIAdapter1 = unsafe { f.EnumAdapterByLuid(id.luid())? };
        Ok(wide_to_string(&unsafe { a.GetDesc1()? }.Description))
    };
    name().unwrap_or_else(|_| format!("GPU {:#x}", id.0))
}

/// Lists the active monitors right now.
pub fn enumerate() -> windows::core::Result<Vec<MonitorInfo>> {
    let gdi = gdi_monitors();
    let mut raws = Vec::new();
    for p in active_paths()? {
        let Some(src) = source_name(&p) else { continue };
        let target = target_path(&p).unwrap_or_default();
        let Some(g) = gdi.get(&src) else { continue };
        let rr = p.targetInfo.refreshRate;
        let refresh_hz = if rr.Denominator == 0 {
            0
        } else {
            (rr.Numerator as f64 / rr.Denominator as f64).round() as u32
        };
        // Some virtual displays report an empty device path; fall back to the GDI name.
        let target_path = if target.is_empty() { src.clone() } else { target };
        raws.push(RawPath {
            source_gdi: src,
            target_path,
            adapter: AdapterId::from_luid(p.sourceInfo.adapterId),
            rect: g.rect,
            work: g.work,
            primary: g.primary,
            refresh_hz,
        });
    }
    let mut ms = group_and_number(raws);
    let mut names = BTreeMap::new();
    for m in &mut ms {
        m.adapter_name = names.entry(m.adapter).or_insert_with(|| adapter_name(m.adapter)).clone();
    }
    Ok(ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use livepaper_core::geometry::Rect;

    fn raw(src: &str, target: &str, left: i32, w: i32, primary: bool) -> RawPath {
        let rect = Rect { left, top: 0, right: left + w, bottom: 1080 };
        RawPath {
            source_gdi: src.into(),
            target_path: target.into(),
            adapter: AdapterId(7),
            rect,
            work: rect,
            primary,
            refresh_hz: 60,
        }
    }

    #[test]
    fn extended_two_monitors() {
        let ms = group_and_number(vec![
            raw(r"\\.\DISPLAY2", "T2", -1920, 1920, false),
            raw(r"\\.\DISPLAY1", "T1", 0, 2560, true),
        ]);
        assert_eq!(ms.len(), 2);
        assert_eq!(ms[0].number, 1);
        assert!(ms[0].primary);
        assert_eq!(ms[0].id, "T1");
        assert_eq!(ms[1].number, 2);
        assert_eq!(ms[1].id, "T2");
    }

    #[test]
    fn duplicate_mode_is_one_monitor() {
        let ms = group_and_number(vec![
            raw(r"\\.\DISPLAY1", "B", 0, 1920, true),
            raw(r"\\.\DISPLAY1", "A", 0, 1920, true),
        ]);
        assert_eq!(ms.len(), 1);
        assert_eq!(ms[0].id, "A");
        assert_eq!(ms[0].number, 1);
    }

    #[test]
    fn single_monitor() {
        let ms = group_and_number(vec![raw(r"\\.\DISPLAY1", "A", 0, 1920, true)]);
        assert_eq!(ms.len(), 1);
        assert_eq!(ms[0].number, 1);
    }

    #[test]
    fn luid_packing() {
        assert_eq!(AdapterId::from_parts(0, 0xD1F3), AdapterId(0xD1F3));
        assert_eq!(AdapterId::from_parts(1, 2), AdapterId((1 << 32) | 2));
        assert_eq!(AdapterId::from_parts(0, 0xFFFF_FFFF), AdapterId(0xFFFF_FFFF));
    }

    #[test]
    fn enumerate_finds_active_monitors() {
        let ms = enumerate().expect("enumerate");
        for m in &ms {
            println!("{} #{} {:?} {}Hz on {} ({:?})", m.id, m.number, m.rect, m.refresh_hz, m.adapter_name, m.adapter);
        }
        assert!(!ms.is_empty());
        assert!(ms.iter().all(|m| !m.id.is_empty() && !m.adapter_name.is_empty()));
        assert_eq!(ms.iter().filter(|m| m.primary).count(), 1);
    }
}
