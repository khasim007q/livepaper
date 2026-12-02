//! One Direct3D 11 device per GPU, with WARP (CPU rendering) as the fallback.

use super::forced;
use super::monitors::{AdapterId, adapter_name};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Media::MediaFoundation::{IMFDXGIDeviceManager, MFCreateDXGIDeviceManager};
use windows::core::Interface;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GpuKind {
    Hardware,
    /// Windows' CPU renderer: used when no usable GPU drives the monitor.
    Warp,
}

pub struct Gpu {
    pub adapter: AdapterId,
    pub name: String,
    pub kind: GpuKind,
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    /// Lets Media Foundation decode straight into this device's textures.
    /// `None` when the device has no video support (e.g. some WARP builds).
    pub dxgi_manager: Option<IMFDXGIDeviceManager>,
}

const LEVELS: [D3D_FEATURE_LEVEL; 4] =
    [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];

fn make_device(adapter: Option<&IDXGIAdapter>, driver: D3D_DRIVER_TYPE) -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
    let try_flags = |flags: D3D11_CREATE_DEVICE_FLAG| {
        let (mut dev, mut ctx) = (None, None);
        unsafe {
            D3D11CreateDevice(adapter, driver, HMODULE::default(), flags, Some(&LEVELS), D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))
        }
        .map(|()| (dev.expect("device"), ctx.expect("context")))
    };
    // Video support lets the GPU decode and scale video; some drivers refuse it.
    try_flags(D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT)
        .or_else(|_| try_flags(D3D11_CREATE_DEVICE_BGRA_SUPPORT))
}

fn finish(adapter: AdapterId, name: String, kind: GpuKind, device: ID3D11Device, context: ID3D11DeviceContext) -> windows::core::Result<Gpu> {
    // Media Foundation's decoder threads share the device with ours.
    if let Ok(mt) = device.cast::<ID3D11Multithread>() {
        unsafe {
            let _ = mt.SetMultithreadProtected(true);
        }
    }
    let dxgi_manager = (|| -> windows::core::Result<IMFDXGIDeviceManager> {
        let (mut token, mut mgr) = (0u32, None);
        unsafe { MFCreateDXGIDeviceManager(&mut token, &mut mgr)? };
        let mgr = mgr.expect("device manager");
        unsafe { mgr.ResetDevice(&device, token)? };
        Ok(mgr)
    })()
    .ok();
    Ok(Gpu { adapter, name, kind, device, context, dxgi_manager })
}

/// A device on the given GPU, or WARP if that GPU is a software adapter, can't be
/// found, can't create a device, or `LIVEPAPER_FORCE=warp` is set.
pub fn create_gpu(adapter: AdapterId) -> windows::core::Result<Gpu> {
    if forced("warp") {
        return create_warp();
    }
    let hw = || -> windows::core::Result<Gpu> {
        let f: IDXGIFactory4 = unsafe { CreateDXGIFactory1()? };
        let a: IDXGIAdapter1 = unsafe { f.EnumAdapterByLuid(adapter.luid())? };
        let desc = unsafe { a.GetDesc1()? };
        let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 || desc.VendorId == 0x1414;
        if software {
            return Err(windows::core::Error::from_hresult(DXGI_ERROR_UNSUPPORTED));
        }
        let (device, context) = make_device(Some(&a.cast()?), D3D_DRIVER_TYPE_UNKNOWN)?;
        finish(adapter, adapter_name(adapter), GpuKind::Hardware, device, context)
    };
    hw().or_else(|_| create_warp())
}

/// A WARP (CPU) device. Slow, but works on any machine.
pub fn create_warp() -> windows::core::Result<Gpu> {
    let (device, context) = make_device(None, D3D_DRIVER_TYPE_WARP)?;
    finish(AdapterId(0), "Microsoft Basic Render (WARP)".into(), GpuKind::Warp, device, context)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warp_device_is_created() {
        let g = create_warp().unwrap();
        assert_eq!(g.kind, GpuKind::Warp);
    }

    #[test]
    fn unknown_adapter_falls_back_to_warp() {
        let g = create_gpu(crate::platform::windows::monitors::AdapterId(0x7FFF_FFFF_0000_0001)).unwrap();
        assert_eq!(g.kind, GpuKind::Warp);
    }
}
