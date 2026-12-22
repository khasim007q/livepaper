//! Video decoding with the best available path: GPU hardware, then CPU, then WARP.

use super::forced;
use super::gpu::{Gpu, GpuKind};
use std::path::Path;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_I8};
use windows::core::{GUID, HSTRING, Interface, PCWSTR};

pub use crate::ui_model::DecodePath;


/// An NV12 frame on the GPU.
pub enum FrameTexture {
    /// Hardware-decoded: one slice of the decoder's own texture array.
    Decoder { tex: ID3D11Texture2D, index: u32 },
    /// CPU-decoded and uploaded to one of our textures (shader-readable).
    Uploaded(ID3D11Texture2D),
}

impl FrameTexture {
    /// The texture and the array slice that holds the picture.
    pub fn nv12(&self) -> (&ID3D11Texture2D, u32) {
        match self {
            FrameTexture::Decoder { tex, index } => (tex, *index),
            FrameTexture::Uploaded(tex) => (tex, 0),
        }
    }
}

pub struct DecodedFrame {
    pub pts_us: i64,
    pub duration_us: i64,
    pub size: (u32, u32),
    pub tex: FrameTexture,
    /// Keeps the decoder's pooled surface from being reused while we hold the frame.
    _sample: Option<IMFSample>,
}

#[derive(Debug)]
pub enum DecodeError {
    NotFound,
    Unsupported(String),
    Other(windows::core::Error),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::NotFound => write!(f, "file not found"),
            DecodeError::Unsupported(m) => write!(f, "unsupported or damaged file ({m})"),
            DecodeError::Other(e) => write!(f, "{}", e.message()),
        }
    }
}
impl std::error::Error for DecodeError {}

impl From<windows::core::Error> for DecodeError {
    fn from(e: windows::core::Error) -> Self {
        DecodeError::Other(e)
    }
}

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
/// CPU-decoded frames rotate through this many textures, so uploading the
/// look-ahead frame never overwrites the frame being shown.
const UPLOAD_RING: usize = 3;

pub struct Decoder {
    reader: IMFSourceReader,
    path: DecodePath,
    size: (u32, u32),
    duration_us: i64,
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    ring: Vec<ID3D11Texture2D>,
    ring_next: usize,
    pending: Option<DecodedFrame>,
    /// Full size of the decoder's output surface, padding included.
    surface: (u32, u32),
    /// Default row stride from `MF_MT_DEFAULT_STRIDE`, used for 1D buffer fallback.
    default_stride: Option<u32>,
}

fn media_stride(t: &IMFMediaType) -> Option<u32> {
    let raw = unsafe { t.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.ok()? as i32;
    (raw > 0).then_some(raw as u32)
}

fn split(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

fn open_reader(path: &Path, manager: Option<&IMFDXGIDeviceManager>) -> windows::core::Result<IMFSourceReader> {
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 3)?;
        let attrs = attrs.expect("attributes");
        if let Some(m) = manager {
            attrs.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, m)?;
            attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)?;
        }
        // Lets MF insert a converter/scaler when the decoder's output differs from what we ask.
        attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
        if manager.is_some() {
            // Hardware decoders queue fewer frames in low-latency mode (about 15 MB less
            // at 1080p) and still output B-frame content in display order. Not on the CPU
            // path: Windows' software decoder then loses the last frames of each loop.
            attrs.SetUINT32(&MF_LOW_LATENCY, 1)?;
        }
        let url = HSTRING::from(path.as_os_str());
        let r = MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), &attrs)?;
        r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
        r.SetStreamSelection(VIDEO, true)?;
        Ok(r)
    }
}

fn set_output(reader: &IMFSourceReader, subtype: &GUID, size: Option<(u32, u32)>) -> windows::core::Result<(u32, u32)> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        if let Some((w, h)) = size {
            t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64)?;
        }
        reader.SetCurrentMediaType(VIDEO, None, &t)?;
        visible_size(&reader.GetCurrentMediaType(VIDEO)?)
    }
}

/// The picture's visible size. Hardware decoders pad surfaces (e.g. 180 → 192 rows);
/// the display aperture says how much of the surface is the actual picture.
fn visible_size(t: &IMFMediaType) -> windows::core::Result<(u32, u32)> {
    let full = split(unsafe { t.GetUINT64(&MF_MT_FRAME_SIZE)? });
    for key in [&MF_MT_MINIMUM_DISPLAY_APERTURE, &MF_MT_GEOMETRIC_APERTURE] {
        let mut area = MFVideoArea::default();
        let buf = unsafe { std::slice::from_raw_parts_mut(&mut area as *mut _ as *mut u8, size_of::<MFVideoArea>()) };
        if unsafe { t.GetBlob(key, buf, None) }.is_ok() && area.Area.cx > 0 && area.Area.cy > 0 {
            return Ok(((area.Area.cx as u32).min(full.0), (area.Area.cy as u32).min(full.1)));
        }
    }
    Ok(full)
}

/// Largest even size that fits in `max` while keeping the aspect ratio; never upscales
/// (except rounding odd dimensions up by 1 so NV12 textures always have even dimensions).
fn capped(native: (u32, u32), max: (u32, u32)) -> (u32, u32) {
    let even_u32 = |v: u32| v.max(2).saturating_add(1) & !1;
    let (w, h) = native;
    if w == 0 || h == 0 {
        return (2, 2);
    }
    if w <= max.0 && h <= max.1 {
        return (even_u32(w), even_u32(h));
    }
    let s = (max.0 as f64 / w as f64).min(max.1 as f64 / h as f64);
    let even = |v: f64| even_u32(v.round() as u32);
    (even(w as f64 * s), even(h as f64 * s))
}

/// Worker threads for Windows' software decoder: one per 1080p60 of pixels per second,
/// 1 to 4. Its default is one per CPU thread, and every thread keeps its own set of
/// frame buffers (about 6 MB each at 1080p), while one thread decodes 1080p30 in about
/// a sixth of a core here.
fn cpu_decoder_threads(size: (u32, u32), fps: f64) -> u32 {
    let fps = if fps > 0.0 { fps } else { 30.0 };
    let per_thread = 1920.0 * 1080.0 * 60.0;
    let rate = size.0 as f64 * size.1 as f64 * fps;
    ((rate / per_thread).ceil() as u32).clamp(1, 4)
}

/// The codec settings of the decoder the reader built for the video stream, if it has them.
pub(crate) fn decoder_codec_api(reader: &IMFSourceReader) -> Option<ICodecAPI> {
    let ex: IMFSourceReaderEx = reader.cast().ok()?;
    for i in 0.. {
        let (mut category, mut t) = (GUID::zeroed(), None);
        unsafe { ex.GetTransformForStream(VIDEO, i, Some(&mut category), &mut t) }.ok()?;
        if category == MFT_CATEGORY_VIDEO_DECODER {
            return t?.cast().ok();
        }
    }
    None
}

/// Best effort: a decoder that doesn't take the setting keeps its default.
pub(crate) fn limit_worker_threads(reader: &IMFSourceReader, threads: u32) {
    let Some(api) = decoder_codec_api(reader) else { return };
    let mut v = VARIANT::default();
    unsafe {
        // The documentation says VT_UI4, but Windows' H.264 decoder only accepts VT_I4.
        (*v.Anonymous.Anonymous).vt = VT_I4;
        (*v.Anonymous.Anonymous).Anonymous.lVal = threads as i32;
        let _ = api.SetValue(&CODECAPI_AVDecNumWorkerThreads, &v);
    }
}

impl Decoder {
    /// Opens `path` for playback on `gpu`. Tries hardware decoding first unless
    /// `force_software` (or `LIVEPAPER_FORCE=software`); CPU-decoded output is capped to `max_out`.
    pub fn open(path: &Path, gpu: &Gpu, max_out: (u32, u32), force_software: bool) -> Result<Decoder, DecodeError> {
        if !path.is_file() {
            return Err(DecodeError::NotFound);
        }
        let force_software = force_software || forced("software");
        if gpu.kind == GpuKind::Hardware && !force_software {
            if let Some(m) = &gpu.dxgi_manager {
                if let Ok(d) = Self::open_hardware(path, gpu, m) {
                    return Ok(d);
                }
            }
        }
        Self::open_software(path, gpu, max_out)
    }

    fn base(reader: IMFSourceReader, path: DecodePath, size: (u32, u32), gpu: &Gpu) -> windows::core::Result<Decoder> {
        let pv = unsafe { reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION) };
        let duration_us = pv.map(|p| unsafe { p.Anonymous.Anonymous.Anonymous.uhVal } as i64 / 10).unwrap_or(0);
        let cur = unsafe { reader.GetCurrentMediaType(VIDEO)? };
        let surface = split(unsafe { cur.GetUINT64(&MF_MT_FRAME_SIZE)? });
        let default_stride = media_stride(&cur);
        Ok(Decoder {
            reader,
            path,
            size,
            duration_us,
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            ring: Vec::new(),
            ring_next: 0,
            pending: None,
            surface,
            default_stride,
        })
    }

    fn open_hardware(path: &Path, gpu: &Gpu, m: &IMFDXGIDeviceManager) -> windows::core::Result<Decoder> {
        let reader = open_reader(path, Some(m))?;
        let size = set_output(&reader, &MFVideoFormat_NV12, None)?;
        let mut d = Self::base(reader, DecodePath::Hardware, size, gpu)?;
        // Probe: the first frame must arrive as a GPU texture, or this isn't really hardware decoding.
        match d.read_frame()? {
            Some(f) if matches!(f.tex, FrameTexture::Decoder { .. }) => d.pending = Some(f),
            _ => return Err(windows::core::Error::from_hresult(MF_E_UNSUPPORTED_D3D_TYPE)),
        }
        Ok(d)
    }

    fn open_software(path: &Path, gpu: &Gpu, max_out: (u32, u32)) -> Result<Decoder, DecodeError> {
        let unsupported = |e: windows::core::Error| DecodeError::Unsupported(e.message());
        let reader = open_reader(path, None).map_err(unsupported)?;
        let native_type = unsafe { reader.GetNativeMediaType(VIDEO, 0) }.map_err(unsupported)?;
        let native = visible_size(&native_type).map_err(unsupported)?;
        let fps = unsafe { native_type.GetUINT64(&MF_MT_FRAME_RATE) }
            .map(split)
            .map(|(n, d)| if d > 0 { n as f64 / d as f64 } else { 0.0 })
            .unwrap_or(0.0);
        // NV12 straight from the decoder: no RGB conversion stage, and the frame is uploaded
        // from the decoder's own buffer. MF adds a scaler only when the video is larger than max_out.
        let size = set_output(&reader, &MFVideoFormat_NV12, Some(capped(native, max_out))).map_err(unsupported)?;
        limit_worker_threads(&reader, cpu_decoder_threads(native, fps));
        let path_kind = if gpu.kind == GpuKind::Warp { DecodePath::Warp } else { DecodePath::Software };
        Ok(Self::base(reader, path_kind, size, gpu)?)
    }

    #[cfg(test)]
    fn decoder_worker_threads(&self) -> Option<i32> {
        let v = unsafe { decoder_codec_api(&self.reader)?.GetValue(&CODECAPI_AVDecNumWorkerThreads) }.ok()?;
        Some(unsafe { v.Anonymous.Anonymous.Anonymous.lVal })
    }

    #[cfg(test)]
    fn has_video_processor(&self) -> bool {
        let ex: IMFSourceReaderEx = self.reader.cast().unwrap();
        (0..).map_while(|i| {
            let (mut category, mut t) = (GUID::zeroed(), None);
            unsafe { ex.GetTransformForStream(VIDEO, i, Some(&mut category), &mut t) }.ok().map(|_| category)
        })
        .any(|c| c == MFT_CATEGORY_VIDEO_PROCESSOR)
    }

    pub fn path(&self) -> DecodePath {
        self.path
    }
    /// Size of the frames this decoder outputs.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }
    pub fn duration_us(&self) -> i64 {
        self.duration_us
    }

    /// The next frame, or `None` at the end of the video.
    pub fn next(&mut self) -> windows::core::Result<Option<DecodedFrame>> {
        if let Some(f) = self.pending.take() {
            return Ok(Some(f));
        }
        self.read_frame()
    }

    /// Seeks back to the start.
    pub fn rewind(&mut self) -> windows::core::Result<()> {
        self.pending = None;
        let mut pv = PROPVARIANT::default();
        unsafe {
            (*pv.Anonymous.Anonymous).vt = VT_I8;
            (*pv.Anonymous.Anonymous).Anonymous.hVal = 0;
            self.reader.SetCurrentPosition(&GUID::zeroed(), &pv)
        }
    }

    fn read_frame(&mut self) -> windows::core::Result<Option<DecodedFrame>> {
        loop {
            let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
            unsafe { self.reader.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))? };
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                // The reader has stopped for good; asking again would spin here forever.
                return Err(windows::core::Error::from_hresult(MF_E_INVALIDREQUEST));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                let cur = unsafe { self.reader.GetCurrentMediaType(VIDEO)? };
                self.size = visible_size(&cur)?;
                self.surface = split(unsafe { cur.GetUINT64(&MF_MT_FRAME_SIZE)? });
                self.default_stride = media_stride(&cur);
                self.ring.clear();
            }
            let Some(sample) = sample else { continue }; // stream tick or gap
            let duration_us = unsafe { sample.GetSampleDuration() }.unwrap_or(0) / 10;
            let buffer = unsafe { sample.GetBufferByIndex(0)? };
            let tex = if let Ok(dx) = buffer.cast::<IMFDXGIBuffer>() {
                let mut raw = std::ptr::null_mut();
                unsafe { dx.GetResource(&ID3D11Texture2D::IID, &mut raw)? };
                let tex = unsafe { ID3D11Texture2D::from_raw(raw) };
                FrameTexture::Decoder { tex, index: unsafe { dx.GetSubresourceIndex()? } }
            } else {
                let contiguous = if unsafe { sample.GetBufferCount()? } > 1 {
                    unsafe { sample.ConvertToContiguousBuffer()? }
                } else {
                    buffer
                };
                FrameTexture::Uploaded(self.upload(&contiguous)?)
            };
            // A hardware frame is a slice of the decoder's texture pool: hold it until it is shown.
            let keep = matches!(tex, FrameTexture::Decoder { .. }).then_some(sample);
            return Ok(Some(DecodedFrame { pts_us: ts / 10, duration_us, size: self.size, tex, _sample: keep }));
        }
    }

    /// Copies a CPU-decoded NV12 frame from the decoder's buffer into the next texture of
    /// the upload ring. The texture has the decoder's full (padded) surface size; `size`
    /// says how much of it is picture, as on the hardware path.
    fn upload(&mut self, buffer: &IMFMediaBuffer) -> windows::core::Result<ID3D11Texture2D> {
        let (w, h) = self.surface;
        if self.ring.is_empty() {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: w,
                Height: h,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_NV12,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            for _ in 0..UPLOAD_RING {
                let mut t = None;
                unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut t))? };
                self.ring.push(t.expect("texture"));
            }
        }
        let tex = self.ring[self.ring_next].clone();
        self.ring_next = (self.ring_next + 1) % UPLOAD_RING;
        // NV12 is the luma rows followed by half as many interleaved chroma rows, at one pitch;
        // D3D11 reads the chroma plane right after the luma plane, so the buffer goes in as is.
        let needed = |pitch: usize| -> Option<usize> {
            let rows = (h as usize).checked_add((h as usize).div_ceil(2))?;
            pitch.checked_mul(rows)
        };
        let too_small = || windows::core::Error::from_hresult(MF_E_BUFFERTOOSMALL);
        unsafe {
            if let Ok(b2) = buffer.cast::<IMF2DBuffer2>() {
                let (mut scan0, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
                b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut start, &mut len)?;
                let fits = pitch > 0
                    && (pitch as u32) >= w
                    && !scan0.is_null()
                    && !start.is_null()
                    && (scan0 as usize) >= (start as usize)
                    && needed(pitch as usize).is_some_and(|need| {
                        let offset = (scan0 as usize) - (start as usize);
                        offset.checked_add(need).is_some_and(|end| end <= len as usize)
                    });
                if fits {
                    self.context.UpdateSubresource(&tex, 0, None, scan0 as _, pitch as u32, 0);
                }
                b2.Unlock2D()?;
                fits.then_some(tex).ok_or_else(too_small)
            } else if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                let (mut scan0, mut pitch) = (std::ptr::null_mut(), 0i32);
                b2.Lock2D(&mut scan0, &mut pitch)?;
                let fits = pitch > 0 && (pitch as u32) >= w && !scan0.is_null();
                if fits {
                    self.context.UpdateSubresource(&tex, 0, None, scan0 as _, pitch as u32, 0);
                }
                b2.Unlock2D()?;
                fits.then_some(tex).ok_or_else(too_small)
            } else {
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                buffer.Lock(&mut p, None, Some(&mut len))?;
                let stride = self.default_stride.filter(|&s| s >= w).unwrap_or(w);
                let fits = !p.is_null() && needed(stride as usize).is_some_and(|need| need <= len as usize);
                if fits {
                    self.context.UpdateSubresource(&tex, 0, None, p as _, stride, 0);
                }
                buffer.Unlock()?;
                fits.then_some(tex).ok_or_else(too_small)
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::platform::windows::gif::tests::test_dir;
    use crate::platform::windows::gpu::{GpuKind, create_gpu, create_warp};
    use crate::platform::windows::monitors::enumerate;
    use livepaper_core::media::{MfRuntime, testutil::make_test_video};
    use std::path::PathBuf;

    pub(crate) fn fixture(frames: u32) -> PathBuf {
        let p = test_dir().join("fixture.mp4");
        make_test_video(&p, 320, 180, frames, 30).unwrap();
        p
    }

    pub(crate) fn primary_gpu() -> crate::platform::windows::gpu::Gpu {
        let ms = enumerate().unwrap();
        let m = ms.iter().find(|m| m.primary).unwrap();
        create_gpu(m.adapter).unwrap()
    }

    fn read_all(d: &mut Decoder) -> Vec<i64> {
        let mut pts = Vec::new();
        while let Some(f) = d.next().unwrap() {
            pts.push(f.pts_us);
        }
        pts
    }

    /// A clip with B-frames (stored out of display order), written by Windows'
    /// software H.264 encoder in Main profile.
    fn bframe_fixture() -> PathBuf {
        let path = test_dir().join("bframes.mp4");
        let (w, h) = (320u32, 180u32);
        let vt = |sub: &GUID| unsafe {
            let t = MFCreateMediaType().unwrap();
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
            t.SetGUID(&MF_MT_SUBTYPE, sub).unwrap();
            t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).unwrap();
            t.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64).unwrap();
            t.SetUINT64(&MF_MT_FRAME_RATE, (30u64 << 32) | 1).unwrap();
            t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1).unwrap();
            t
        };
        unsafe {
            let mut a = None;
            MFCreateAttributes(&mut a, 2).unwrap();
            let a = a.unwrap();
            a.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 0).unwrap();
            a.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4).unwrap();
            let url = HSTRING::from(path.as_os_str());
            let wr = MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, &a).unwrap();
            let out = vt(&MFVideoFormat_H264);
            out.SetUINT32(&MF_MT_AVG_BITRATE, 1_000_000).unwrap();
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32).unwrap();
            let s = wr.AddStream(&out).unwrap();
            let inp = vt(&MFVideoFormat_RGB32);
            inp.SetUINT32(&MF_MT_DEFAULT_STRIDE, w * 4).unwrap();
            let mut p = None;
            MFCreateAttributes(&mut p, 1).unwrap();
            let p = p.unwrap();
            p.SetUINT32(&CODECAPI_AVEncMPVDefaultBPictureCount, 2).unwrap();
            wr.SetInputMediaType(s, &inp, &p).unwrap();
            wr.BeginWriting().unwrap();
            let len = (w * h * 4) as usize;
            for i in 0..60u32 {
                let buf = MFCreateMemoryBuffer(len as u32).unwrap();
                let mut q = std::ptr::null_mut();
                buf.Lock(&mut q, None, None).unwrap();
                for (k, px) in std::slice::from_raw_parts_mut(q, len).chunks_mut(4).enumerate() {
                    let (x, y) = (k as u32 % w, k as u32 / w);
                    px.copy_from_slice(&[((x + i * 7) & 255) as u8, ((y + i * 3) & 255) as u8, ((x ^ y) & 255) as u8, 255]);
                }
                buf.Unlock().unwrap();
                buf.SetCurrentLength(len as u32).unwrap();
                let smp = MFCreateSample().unwrap();
                smp.AddBuffer(&buf).unwrap();
                smp.SetSampleTime(i as i64 * 333_333).unwrap();
                smp.SetSampleDuration(333_333).unwrap();
                wr.WriteSample(s, &smp).unwrap();
            }
            wr.Finalize().unwrap();
        }
        path
    }

    #[test]
    fn b_frames_decode_in_display_order() {
        let _mf = MfRuntime::start().unwrap();
        let file = bframe_fixture();
        // The file really is out of order (otherwise this test proves nothing).
        let reader = open_reader(&file, None).unwrap();
        unsafe { reader.SetCurrentMediaType(VIDEO, None, &reader.GetNativeMediaType(VIDEO, 0).unwrap()).unwrap() };
        let (mut back, mut last) = (0, -1i64);
        loop {
            let (mut f, mut ts, mut s) = (0u32, 0i64, None);
            unsafe { reader.ReadSample(VIDEO, 0, None, Some(&mut f), Some(&mut ts), Some(&mut s)).unwrap() };
            if f & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                break;
            }
            if s.is_some() {
                back += (ts < last) as u32;
                last = ts;
            }
        }
        assert!(back > 0, "fixture has no B-frames");
        let gpu = primary_gpu();
        for force_software in [false, true] {
            let mut d = Decoder::open(&file, &gpu, (1920, 1080), force_software).unwrap();
            let pts = read_all(&mut d);
            assert_eq!(pts.len(), 60, "{:?}", d.path());
            assert!(pts.windows(2).all(|p| p[0] < p[1]), "{:?} out of order: {pts:?}", d.path());
        }
    }

    #[test]
    fn hardware_decode_reads_all_frames() {
        let _mf = MfRuntime::start().unwrap();
        let file = fixture(60);
        let gpu = primary_gpu();
        let mut d = Decoder::open(&file, &gpu, (1920, 1080), false).unwrap();
        if gpu.kind == GpuKind::Hardware {
            assert_eq!(d.path(), DecodePath::Hardware);
        }
        assert_eq!(d.size(), (320, 180));
        assert!((d.duration_us() - 2_000_000).abs() <= 34_000);
        let pts = read_all(&mut d);
        assert_eq!(pts.len(), 60);
        assert!(pts.windows(2).all(|w| w[0] <= w[1]));
        assert!((pts[59] - 1_966_667).abs() <= 1_000, "last pts {}", pts[59]);
    }

    /// A file damaged partway through must end in frames, an end or an error, never a hang.
    #[test]
    fn damaged_middle_never_hangs() {
        let _mf = MfRuntime::start().unwrap();
        let src = fixture(60);
        let mut bytes = std::fs::read(&src).unwrap();
        let mdat = bytes.windows(4).position(|w| w == b"mdat").unwrap();
        let (from, to) = (mdat + (bytes.len() - mdat) / 3, mdat + (bytes.len() - mdat) * 2 / 3);
        for (i, b) in bytes[from..to].iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(151) ^ 0x5a;
        }
        let file = std::env::temp_dir().join(format!("livepaper-damaged-{}.mp4", std::process::id()));
        std::fs::write(&file, bytes).unwrap();
        for force_software in [false, true] {
            let (tx, rx) = std::sync::mpsc::channel();
            let f = file.clone();
            std::thread::spawn(move || {
                let _mf = MfRuntime::start().unwrap();
                let gpu = primary_gpu();
                let r = Decoder::open(&f, &gpu, (1920, 1080), force_software).map_err(|e| e.to_string()).and_then(|mut d| {
                    let mut n = 0;
                    loop {
                        match d.next() {
                            Ok(Some(_)) => n += 1,
                            Ok(None) => return Ok(n),
                            Err(e) => return Err(e.message()),
                        }
                    }
                });
                let _ = tx.send(r);
            });
            let r = rx.recv_timeout(std::time::Duration::from_secs(15));
            assert!(r.is_ok(), "decoder hung (software: {force_software})");
        }
    }

    #[test]
    fn rewind_restarts_at_zero() {
        let _mf = MfRuntime::start().unwrap();
        let file = fixture(30);
        let gpu = primary_gpu();
        let mut d = Decoder::open(&file, &gpu, (1920, 1080), false).unwrap();
        while d.next().unwrap().is_some() {}
        d.rewind().unwrap();
        let f = d.next().unwrap().expect("frame after rewind");
        assert!(f.pts_us < 1_000, "pts {}", f.pts_us);
    }

    #[test]
    fn software_path_when_forced() {
        let _mf = MfRuntime::start().unwrap();
        let file = fixture(60);
        let gpu = primary_gpu();
        let mut d = Decoder::open(&file, &gpu, (1920, 1080), true).unwrap();
        let expected = if gpu.kind == GpuKind::Warp { DecodePath::Warp } else { DecodePath::Software };
        assert_eq!(d.path(), expected);
        assert_eq!(read_all(&mut d).len(), 60);
    }

    #[test]
    fn cpu_decoder_threads_scale_with_pixels_per_second() {
        assert_eq!(cpu_decoder_threads((1920, 1080), 30.0), 1);
        assert_eq!(cpu_decoder_threads((1920, 1080), 60.0), 1);
        assert_eq!(cpu_decoder_threads((2560, 1440), 60.0), 2);
        assert_eq!(cpu_decoder_threads((3840, 2160), 30.0), 2);
        assert_eq!(cpu_decoder_threads((3840, 2160), 60.0), 4);
        assert_eq!(cpu_decoder_threads((7680, 4320), 60.0), 4, "capped");
        assert_eq!(cpu_decoder_threads((320, 180), 0.0), 1, "unknown frame rate");
    }

    #[test]
    fn software_decoder_runs_few_worker_threads() {
        let _mf = MfRuntime::start().unwrap();
        let file = fixture(5);
        let gpu = primary_gpu();
        let d = Decoder::open(&file, &gpu, (1920, 1080), true).unwrap();
        // Windows' default is one thread per CPU thread, each with its own frame buffers.
        assert_eq!(d.decoder_worker_threads(), Some(1));
    }

    #[test]
    fn software_decoder_adds_a_scaler_only_for_oversized_video() {
        let _mf = MfRuntime::start().unwrap();
        let file = fixture(5);
        let gpu = primary_gpu();
        let fits = Decoder::open(&file, &gpu, (1920, 1080), true).unwrap();
        assert!(!fits.has_video_processor(), "a video that fits needs no extra stage");
        let big = Decoder::open(&file, &gpu, (160, 160), true).unwrap();
        assert!(big.has_video_processor());
    }

    #[test]
    fn worker_threads_follow_the_video_not_the_scaled_output() {
        let _mf = MfRuntime::start().unwrap();
        // Test files always declare 30 fps (Mp4Writer), so: 4K30 needs 2 threads, its 720p output 1.
        let file = test_dir().join("uhd30.mp4");
        make_test_video(&file, 3840, 2160, 3, 30).unwrap();
        let gpu = primary_gpu();
        let d = Decoder::open(&file, &gpu, (1280, 720), true).unwrap();
        assert_eq!(d.size(), (1280, 720));
        assert_eq!(d.decoder_worker_threads(), Some(2), "4K decodes at full size whatever the output");
    }

    #[test]
    fn software_frames_arrive_as_nv12() {
        let _mf = MfRuntime::start().unwrap();
        let file = fixture(5);
        let gpu = primary_gpu();
        let mut d = Decoder::open(&file, &gpu, (1920, 1080), true).unwrap();
        let f = d.next().unwrap().unwrap();
        let FrameTexture::Uploaded(tex) = &f.tex else { panic!("software frame came from a GPU decoder") };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        assert_eq!(desc.Format, DXGI_FORMAT_NV12);
        assert_eq!(d.size(), (320, 180), "visible size, not the padded surface");
    }

    #[test]
    fn software_path_caps_output_size() {
        let _mf = MfRuntime::start().unwrap();
        let file = fixture(5);
        let gpu = primary_gpu();
        let d = Decoder::open(&file, &gpu, (160, 160), true).unwrap();
        assert_eq!(d.size(), (160, 90));
    }

    #[test]
    fn warp_path_works() {
        let _mf = MfRuntime::start().unwrap();
        let file = fixture(60);
        let gpu = create_warp().unwrap();
        let mut d = Decoder::open(&file, &gpu, (1920, 1080), false).unwrap();
        assert_eq!(d.path(), DecodePath::Warp);
        assert_eq!(read_all(&mut d).len(), 60);
    }

    #[test]
    fn open_missing_and_garbage_files_fail_cleanly() {
        let _mf = MfRuntime::start().unwrap();
        let gpu = primary_gpu();
        let missing = test_dir().join("nope.mp4");
        assert!(matches!(Decoder::open(&missing, &gpu, (1920, 1080), false), Err(DecodeError::NotFound)));
        let garbage = test_dir().join("garbage.mp4");
        let bytes: Vec<u8> = (0..4096u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
        std::fs::write(&garbage, bytes).unwrap();
        assert!(matches!(Decoder::open(&garbage, &gpu, (1920, 1080), false), Err(DecodeError::Unsupported(_))));
    }

    #[test]
    fn capped_always_returns_even_dimensions_for_odd_inputs() {
        for (native, max) in [
            ((321, 181), (1920, 1080)),
            ((1, 1), (1920, 1080)),
            ((1919, 1079), (1920, 1080)),
            ((321, 181), (160, 160)),
            ((1920, 1080), (1920, 1080)),
            ((0, 0), (1920, 1080)),
        ] {
            let (w, h) = capped(native, max);
            assert!(w >= 2 && w % 2 == 0, "odd/zero width {w} for {native:?} -> {max:?}");
            assert!(h >= 2 && h % 2 == 0, "odd/zero height {h} for {native:?} -> {max:?}");
        }
        assert_eq!(capped((321, 181), (1920, 1080)), (322, 182));
        assert_eq!(capped((1920, 1080), (1920, 1080)), (1920, 1080));
        assert_eq!(capped((320, 180), (160, 160)), (160, 90));
    }
}
