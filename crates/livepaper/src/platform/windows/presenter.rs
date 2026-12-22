//! Converts and scales decoded frames onto a monitor's swap chain.
//!
//! Normal path: the GPU's video processor converts NV12/BGRA → BGRA and scales in
//! one pass. Fallback (no video processor, WARP, or `LIVEPAPER_FORCE=shader`): a
//! small pixel shader does the same.

use super::decoder::DecodedFrame;
use super::forced;
use super::gpu::Gpu;
use livepaper_core::config::FitMode;
use livepaper_core::geometry::{Rect, fit_rects};
use std::collections::HashMap;
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::{DXGI_STATUS_OCCLUDED, HWND, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{D3D_SRV_DIMENSION_TEXTURE2DARRAY, D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, PCSTR, s};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresentResult {
    Shown,
    Occluded,
}

enum Target {
    Swap(IDXGISwapChain1),
    Offscreen(ID3D11Texture2D),
}

type VideoProcessorFor = ((u32, u32), (u32, u32), ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor);

struct VideoPath {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    /// Processor for the current (input size, output size).
    proc_for: Option<VideoProcessorFor>,
    inputs: HashMap<(usize, u32), ID3D11VideoProcessorInputView>,
    output: Option<(usize, ID3D11VideoProcessorOutputView)>,
}

struct ShaderPath {
    vs: ID3D11VertexShader,
    ps_nv12: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    crop: ID3D11Buffer,
    /// Copy target for decoder surfaces that can't be bound as shader inputs.
    nv12_copy: Option<((u32, u32), ID3D11Texture2D)>,
}

pub struct Presenter {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    target: Target,
    size: (u32, u32),
    video: Option<VideoPath>,
    shader: Option<ShaderPath>,
    use_shader: bool,
    rtv: Option<(usize, ID3D11RenderTargetView)>,
}

const SHADER_SRC: &str = include_str!("convert.hlsl");

fn compile(entry: PCSTR, target: PCSTR) -> windows::core::Result<ID3DBlob> {
    let mut code = None;
    let mut errors = None;
    let r = unsafe {
        D3DCompile(SHADER_SRC.as_ptr() as _, SHADER_SRC.len(), s!("convert.hlsl"), None, None, entry, target, 0, 0, &mut code, Some(&mut errors))
    };
    r.map(|()| code.expect("shader blob"))
}

fn blob(b: &ID3DBlob) -> &[u8] {
    unsafe { std::slice::from_raw_parts(b.GetBufferPointer() as *const u8, b.GetBufferSize()) }
}

fn ptr<T: Interface>(t: &T) -> usize {
    t.as_raw() as usize
}

fn rect(r: Rect) -> RECT {
    RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }
}

fn tex_desc(t: &ID3D11Texture2D) -> D3D11_TEXTURE2D_DESC {
    let mut d = D3D11_TEXTURE2D_DESC::default();
    unsafe { t.GetDesc(&mut d) };
    d
}

impl ShaderPath {
    fn new(device: &ID3D11Device) -> windows::core::Result<ShaderPath> {
        unsafe {
            let (mut vs, mut p1) = (None, None);
            device.CreateVertexShader(blob(&compile(s!("vs_main"), s!("vs_4_0"))?), None, Some(&mut vs))?;
            device.CreatePixelShader(blob(&compile(s!("ps_nv12"), s!("ps_4_0"))?), None, Some(&mut p1))?;
            let sd = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                MaxLOD: f32::MAX,
                ..Default::default()
            };
            let mut sampler = None;
            device.CreateSamplerState(&sd, Some(&mut sampler))?;
            let bd = D3D11_BUFFER_DESC {
                ByteWidth: 32,
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let mut crop = None;
            device.CreateBuffer(&bd, None, Some(&mut crop))?;
            Ok(ShaderPath {
                vs: vs.expect("vs"),
                ps_nv12: p1.expect("ps"),
                sampler: sampler.expect("sampler"),
                crop: crop.expect("cbuffer"),
                nv12_copy: None,
            })
        }
    }
}

impl Presenter {
    fn new(gpu: &Gpu, target: Target, size: (u32, u32), force_shader: bool) -> windows::core::Result<Presenter> {
        let use_shader = force_shader || forced("shader");
        let video = if use_shader {
            None
        } else {
            match (gpu.device.cast::<ID3D11VideoDevice>(), gpu.context.cast::<ID3D11VideoContext>()) {
                (Ok(vdev), Ok(vctx)) => Some(VideoPath { vdev, vctx, proc_for: None, inputs: HashMap::new(), output: None }),
                _ => None,
            }
        };
        let mut p = Presenter {
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            target,
            size,
            use_shader: video.is_none(),
            video,
            shader: None,
            rtv: None,
        };
        if p.use_shader {
            p.shader = Some(ShaderPath::new(&p.device)?);
        }
        Ok(p)
    }

    /// A flip-model swap chain on `hwnd`.
    pub fn for_hwnd(gpu: &Gpu, hwnd: HWND, size: (u32, u32), force_shader: bool) -> windows::core::Result<Presenter> {
        let factory: IDXGIFactory2 = unsafe { gpu.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()? };
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.0.max(1),
            Height: size.1.max(1),
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let swap = unsafe { factory.CreateSwapChainForHwnd(&gpu.device, hwnd, &desc, None, None)? };
        unsafe {
            let _ = factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES);
        }
        Self::new(gpu, Target::Swap(swap), size, force_shader)
    }

    /// Renders into a texture instead of a window (for tests).
    pub fn offscreen(gpu: &Gpu, size: (u32, u32), force_shader: bool) -> windows::core::Result<Presenter> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let mut t = None;
        unsafe { gpu.device.CreateTexture2D(&desc, None, Some(&mut t))? };
        Self::new(gpu, Target::Offscreen(t.expect("texture")), size, force_shader)
    }

    pub fn uses_shader(&self) -> bool {
        self.use_shader
    }

    /// Drops cached video-processor input views so old decoder surfaces aren't retained.
    pub fn clear_input_cache(&mut self) {
        if let Some(v) = &mut self.video {
            v.inputs.clear();
        }
    }

    fn back_buffer(&self) -> windows::core::Result<ID3D11Texture2D> {
        match &self.target {
            Target::Swap(s) => unsafe { s.GetBuffer(0) },
            Target::Offscreen(t) => Ok(t.clone()),
        }
    }

    fn clear(&mut self, bb: &ID3D11Texture2D) -> windows::core::Result<ID3D11RenderTargetView> {
        let key = ptr(bb);
        if self.rtv.as_ref().is_none_or(|(k, _)| *k != key) {
            let mut v = None;
            unsafe { self.device.CreateRenderTargetView(bb, None, Some(&mut v))? };
            self.rtv = Some((key, v.expect("rtv")));
        }
        let rtv = self.rtv.as_ref().unwrap().1.clone();
        unsafe { self.context.ClearRenderTargetView(&rtv, &[0.0, 0.0, 0.0, 1.0]) };
        Ok(rtv)
    }

    /// Fills the whole target with one colour (RGBA, 0–1).
    pub fn fill(&mut self, rgba: [f32; 4]) -> windows::core::Result<()> {
        let bb = self.back_buffer()?;
        let rtv = self.clear(&bb)?;
        unsafe { self.context.ClearRenderTargetView(&rtv, &rgba) };
        Ok(())
    }

    fn fallback_to_shader_with<F>(&mut self, build_shader: F) -> windows::core::Result<()>
    where
        F: FnOnce(&ID3D11Device) -> windows::core::Result<ShaderPath>,
    {
        let shader = build_shader(&self.device)?;
        self.video = None;
        self.use_shader = true;
        self.shader = Some(shader);
        Ok(())
    }

    /// Clears to black, then draws `frame` (whose visible size is `src_size`) placed by `fit`.
    pub fn draw(&mut self, frame: &DecodedFrame, src_size: (u32, u32), fit: FitMode) -> windows::core::Result<()> {
        let bb = self.back_buffer()?;
        let rtv = self.clear(&bb)?;
        let Some((src, dst)) = fit_rects(src_size, self.size, fit) else { return Ok(()) };
        if !self.use_shader {
            match self.draw_video(frame, &bb, src, dst) {
                Ok(()) => return Ok(()),
                Err(_) => {
                    // This GPU/driver can't process this format: switch to the shader for good.
                    self.fallback_to_shader_with(ShaderPath::new)?;
                }
            }
        }
        self.draw_shader(frame, &rtv, src, dst)
    }

    fn draw_video(&mut self, frame: &DecodedFrame, bb: &ID3D11Texture2D, src: Rect, dst: Rect) -> windows::core::Result<()> {
        let v = self.video.as_mut().expect("video path");
        let (tex, index) = frame.tex.nv12();
        let td = tex_desc(tex);
        let in_size = (td.Width, td.Height);
        if v.proc_for.as_ref().is_none_or(|(i, o, ..)| *i != in_size || *o != self.size) {
            let cd = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: DXGI_RATIONAL { Numerator: 30, Denominator: 1 },
                InputWidth: in_size.0,
                InputHeight: in_size.1,
                OutputFrameRate: DXGI_RATIONAL { Numerator: 30, Denominator: 1 },
                OutputWidth: self.size.0,
                OutputHeight: self.size.1,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let en = unsafe { v.vdev.CreateVideoProcessorEnumerator(&cd)? };
            let vp = unsafe { v.vdev.CreateVideoProcessor(&en, 0)? };
            v.inputs.clear();
            v.output = None;
            v.proc_for = Some((in_size, self.size, en, vp));
        }
        let (_, _, en, vp) = v.proc_for.as_ref().unwrap();
        let key = (ptr(tex), index);
        if !v.inputs.contains_key(&key) {
            if v.inputs.len() > 64 {
                v.inputs.clear();
            }
            let d = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                FourCC: 0,
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: index } },
            };
            let mut view = None;
            unsafe { v.vdev.CreateVideoProcessorInputView(tex, en, &d, Some(&mut view))? };
            v.inputs.insert(key, view.expect("input view"));
        }
        let bkey = ptr(bb);
        if v.output.as_ref().is_none_or(|(k, _)| *k != bkey) {
            let d = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut view = None;
            unsafe { v.vdev.CreateVideoProcessorOutputView(bb, en, &d, Some(&mut view))? };
            v.output = Some((bkey, view.expect("output view")));
        }
        let input = v.inputs[&key].clone();
        let output = v.output.as_ref().unwrap().1.clone();
        // Bitfield: Usage:1 RGB_Range:1 YCbCr_Matrix:1 xvYCC:1 Nominal_Range:2.
        let in_cs = 0b01_0100; // BT.709, 16-235
        unsafe {
            let vc = &v.vctx;
            vc.VideoProcessorSetStreamFrameFormat(vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vc.VideoProcessorSetStreamColorSpace(vp, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: in_cs });
            vc.VideoProcessorSetOutputColorSpace(vp, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
            vc.VideoProcessorSetStreamAutoProcessingMode(vp, 0, false);
            vc.VideoProcessorSetStreamSourceRect(vp, 0, true, Some(&rect(src)));
            vc.VideoProcessorSetStreamDestRect(vp, 0, true, Some(&rect(dst)));
            vc.VideoProcessorSetOutputTargetRect(vp, false, None);
            let black = D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
            vc.VideoProcessorSetOutputBackgroundColor(vp, false, &black);
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(input)),
                ..Default::default()
            };
            let r = vc.VideoProcessorBlt(vp, &output, 0, std::slice::from_ref(&stream));
            ManuallyDrop::drop(&mut stream.pInputSurface);
            r
        }
    }

    fn draw_shader(&mut self, frame: &DecodedFrame, rtv: &ID3D11RenderTargetView, src: Rect, dst: Rect) -> windows::core::Result<()> {
        let device = self.device.clone();
        let ctx = self.context.clone();
        let sp = self.shader.as_mut().expect("shader path");
        let srv = |res: &ID3D11Texture2D, format: DXGI_FORMAT, slice: u32| -> windows::core::Result<ID3D11ShaderResourceView> {
            let d = D3D11_SHADER_RESOURCE_VIEW_DESC {
                Format: format,
                ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2DArray: D3D11_TEX2D_ARRAY_SRV { MostDetailedMip: 0, MipLevels: 1, FirstArraySlice: slice, ArraySize: 1 },
                },
            };
            let mut v = None;
            unsafe { device.CreateShaderResourceView(res, Some(&d), Some(&mut v))? };
            Ok(v.expect("srv"))
        };
        let (tex, index) = frame.tex.nv12();
        let td = tex_desc(tex);
        let (src_tex, slice) = if td.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0 {
            (tex.clone(), index)
        } else {
            // Decoder surfaces are often decode-only: copy into a shader-readable NV12 texture.
            let size = (td.Width, td.Height);
            if sp.nv12_copy.as_ref().is_none_or(|(s, _)| *s != size) {
                let d = D3D11_TEXTURE2D_DESC {
                    Width: size.0,
                    Height: size.1,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_NV12,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    ..Default::default()
                };
                let mut t = None;
                unsafe { device.CreateTexture2D(&d, None, Some(&mut t))? };
                sp.nv12_copy = Some((size, t.expect("nv12 copy")));
            }
            let copy = sp.nv12_copy.as_ref().unwrap().1.clone();
            unsafe { ctx.CopySubresourceRegion(&copy, 0, 0, 0, 0, tex, index, None) };
            (copy, 0)
        };
        let views = vec![Some(srv(&src_tex, DXGI_FORMAT_R8_UNORM, slice)?), Some(srv(&src_tex, DXGI_FORMAT_R8G8_UNORM, slice)?)];
        let tw = td.Width.max(1) as f32;
        let th = td.Height.max(1) as f32;
        // Inset UV clamp by 1 luma texel (= 0.5 chroma texel) inside `src` so linear
        // filtering at the right/bottom edge of padded NV12 surfaces never samples padding.
        let inset_u = 1.0f32.min(src.width() as f32 * 0.5);
        let inset_v = 1.0f32.min(src.height() as f32 * 0.5);
        let crop: [f32; 8] = [
            src.left as f32 / tw,
            src.top as f32 / th,
            src.width() as f32 / tw,
            src.height() as f32 / th,
            (src.left as f32 + inset_u) / tw,
            (src.top as f32 + inset_v) / th,
            (src.right as f32 - inset_u) / tw,
            (src.bottom as f32 - inset_v) / th,
        ];
        unsafe {
            ctx.UpdateSubresource(&sp.crop, 0, None, crop.as_ptr() as _, 0, 0);
            ctx.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.IASetInputLayout(None);
            ctx.VSSetShader(&sp.vs, None);
            ctx.VSSetConstantBuffers(0, Some(&[Some(sp.crop.clone())]));
            ctx.PSSetShader(&sp.ps_nv12, None);
            ctx.PSSetConstantBuffers(0, Some(&[Some(sp.crop.clone())]));
            ctx.PSSetShaderResources(0, Some(&views));
            ctx.PSSetSamplers(0, Some(&[Some(sp.sampler.clone())]));
            ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: dst.left as f32,
                TopLeftY: dst.top as f32,
                Width: dst.width() as f32,
                Height: dst.height() as f32,
                MinDepth: 0.0,
                MaxDepth: 1.0,
            }]));
            ctx.Draw(3, 0);
            ctx.PSSetShaderResources(0, Some(&[None, None]));
            ctx.OMSetRenderTargets(None, None);
        }
        Ok(())
    }

    /// Shows the drawn frame. A no-op for offscreen targets.
    pub fn present(&mut self) -> windows::core::Result<PresentResult> {
        match &self.target {
            Target::Swap(s) => {
                let hr = unsafe { s.Present(0, DXGI_PRESENT(0)) };
                if hr == DXGI_STATUS_OCCLUDED {
                    Ok(PresentResult::Occluded)
                } else {
                    hr.ok().map(|()| PresentResult::Shown)
                }
            }
            Target::Offscreen(_) => Ok(PresentResult::Shown),
        }
    }

    /// Probes whether the swap chain is currently occluded without presenting a frame.
    pub fn test_present(&self) -> PresentResult {
        match &self.target {
            Target::Swap(s) => {
                let hr = unsafe { s.Present(0, DXGI_PRESENT_TEST) };
                if hr == DXGI_STATUS_OCCLUDED { PresentResult::Occluded } else { PresentResult::Shown }
            }
            Target::Offscreen(_) => PresentResult::Shown,
        }
    }

    pub fn resize(&mut self, size: (u32, u32)) -> windows::core::Result<()> {
        if size == self.size {
            return Ok(());
        }
        self.rtv = None;
        if let Some(v) = &mut self.video {
            v.output = None;
            v.proc_for = None;
            v.inputs.clear();
        }
        if let Target::Swap(s) = &self.target {
            unsafe { s.ResizeBuffers(2, size.0.max(1), size.1.max(1), DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))? };
        }
        self.size = size;
        Ok(())
    }

    /// Reads one BGRA pixel back from an offscreen target (tests only).
    pub fn read_pixel(&self, x: u32, y: u32) -> windows::core::Result<[u8; 4]> {
        let Target::Offscreen(t) = &self.target else {
            return Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_NOTIMPL));
        };
        let mut d = tex_desc(t);
        d.Usage = D3D11_USAGE_STAGING;
        d.BindFlags = 0;
        d.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
        let mut st = None;
        unsafe {
            self.device.CreateTexture2D(&d, None, Some(&mut st))?;
            let st = st.expect("staging");
            self.context.CopyResource(&st, t);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.context.Map(&st, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let p = (m.pData as *const u8).add(y as usize * m.RowPitch as usize + x as usize * 4);
            let px = [*p, *p.add(1), *p.add(2), *p.add(3)];
            self.context.Unmap(&st, 0);
            Ok(px)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::windows::decoder::Decoder;
    use crate::platform::windows::decoder::tests::{fixture, primary_gpu};
    use crate::platform::windows::gpu::create_warp;
    use livepaper_core::config::FitMode;
    use livepaper_core::media::MfRuntime;

    fn is_red(p: [u8; 4]) -> bool {
        p[2] > 200 && p[1] < 60 && p[0] < 60
    }
    fn is_black(p: [u8; 4]) -> bool {
        p[0] < 10 && p[1] < 10 && p[2] < 10
    }

    fn draw_first_frame(gpu: &crate::platform::windows::gpu::Gpu, force_sw: bool, force_shader: bool, fit: FitMode) -> Presenter {
        let file = fixture(5);
        let mut d = Decoder::open(&file, gpu, (1920, 1080), force_sw).unwrap();
        let f = d.next().unwrap().unwrap();
        let mut p = Presenter::offscreen(gpu, (200, 200), force_shader).unwrap();
        p.draw(&f, d.size(), fit).unwrap();
        p
    }

    #[test]
    fn fit_letterboxes_with_video_processor() {
        let _mf = MfRuntime::start().unwrap();
        let gpu = primary_gpu();
        let p = draw_first_frame(&gpu, false, false, FitMode::Fit);
        if gpu.kind == crate::platform::windows::gpu::GpuKind::Hardware {
            assert!(!p.uses_shader(), "hardware GPU fell back to the shader path");
        }
        assert!(is_red(p.read_pixel(100, 100).unwrap()), "{:?}", p.read_pixel(100, 100));
        assert!(is_black(p.read_pixel(100, 5).unwrap()), "{:?}", p.read_pixel(100, 5));
    }

    #[test]
    fn fill_covers_whole_target() {
        let _mf = MfRuntime::start().unwrap();
        let gpu = primary_gpu();
        let p = draw_first_frame(&gpu, false, false, FitMode::Fill);
        assert!(is_red(p.read_pixel(100, 5).unwrap()), "{:?}", p.read_pixel(100, 5));
    }

    #[test]
    fn shader_path_matches() {
        let _mf = MfRuntime::start().unwrap();
        let gpu = primary_gpu();
        let p = draw_first_frame(&gpu, false, true, FitMode::Fit);
        assert!(p.uses_shader());
        assert!(is_red(p.read_pixel(100, 100).unwrap()), "{:?}", p.read_pixel(100, 100));
        assert!(is_black(p.read_pixel(100, 5).unwrap()), "{:?}", p.read_pixel(100, 5));
        let p = draw_first_frame(&gpu, false, true, FitMode::Fill);
        assert!(is_red(p.read_pixel(100, 5).unwrap()), "{:?}", p.read_pixel(100, 5));
    }

    #[test]
    fn software_frame_draws() {
        let _mf = MfRuntime::start().unwrap();
        let gpu = primary_gpu();
        let p = draw_first_frame(&gpu, true, false, FitMode::Fit);
        assert!(is_red(p.read_pixel(100, 100).unwrap()), "{:?}", p.read_pixel(100, 100));
        assert!(is_black(p.read_pixel(100, 5).unwrap()));
    }

    #[test]
    fn software_frame_draws_with_shader() {
        let _mf = MfRuntime::start().unwrap();
        let gpu = primary_gpu();
        let p = draw_first_frame(&gpu, true, true, FitMode::Fit);
        assert!(p.uses_shader());
        assert!(is_red(p.read_pixel(100, 100).unwrap()), "{:?}", p.read_pixel(100, 100));
        assert!(is_black(p.read_pixel(100, 5).unwrap()));
    }

    #[test]
    fn warp_draws() {
        let _mf = MfRuntime::start().unwrap();
        let gpu = create_warp().unwrap();
        let p = draw_first_frame(&gpu, false, false, FitMode::Fit);
        assert!(is_red(p.read_pixel(100, 100).unwrap()), "{:?}", p.read_pixel(100, 100));
        assert!(is_black(p.read_pixel(100, 5).unwrap()));
    }

    #[test]
    fn failed_shader_fallback_keeps_state_consistent() {
        let gpu = primary_gpu();
        let mut p = Presenter::offscreen(&gpu, (64, 64), false).unwrap();
        if p.uses_shader() {
            assert!(p.shader.is_some());
            return;
        }
        assert!(p.video.is_some());
        assert!(p.shader.is_none());

        let err = p.fallback_to_shader_with(|_| Err(windows::core::Error::from_hresult(windows::Win32::Foundation::E_FAIL)));
        assert!(err.is_err());
        assert!(!p.uses_shader(), "failed shader creation must not set use_shader = true");
        assert!(p.video.is_some(), "failed shader creation must preserve video path");
        assert!(p.shader.is_none(), "failed shader creation must leave shader = None");

        p.fallback_to_shader_with(ShaderPath::new).unwrap();
        assert!(p.uses_shader());
        assert!(p.video.is_none());
        assert!(p.shader.is_some());
    }

    #[test]
    fn shader_path_clamps_bottom_edge_of_padded_nv12() {
        let _mf = MfRuntime::start().unwrap();
        let gpu = primary_gpu();
        let file = fixture(5); // 320x180 visible inside a 320x192 padded NV12 surface
        let mut d = Decoder::open(&file, &gpu, (1920, 1080), true).unwrap();
        let f = d.next().unwrap().unwrap();
        let mut p = Presenter::offscreen(&gpu, (320, 180), true).unwrap();
        p.draw(&f, f.size, FitMode::Fill).unwrap();
        assert!(is_red(p.read_pixel(160, 179).unwrap()), "bottom edge bled padding: {:?}", p.read_pixel(160, 179));
        assert!(is_red(p.read_pixel(319, 90).unwrap()), "right edge bled padding: {:?}", p.read_pixel(319, 90));
        assert_eq!(p.test_present(), PresentResult::Shown);
    }
}
