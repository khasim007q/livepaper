//! One-time GIF → H.264 MP4 conversion, cached by content hash.
//!
//! Playback never decodes GIFs: they become ordinary hardware-decodable videos.

use livepaper_core::media::{Mp4Writer, sha256_file};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use windows::Win32::Foundation::{E_INVALIDARG, GENERIC_READ};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::*;
use windows::core::{HSTRING, PCWSTR};

#[derive(Debug)]
pub enum GifError {
    Io(std::io::Error),
    Decode(windows::core::Error),
    Encode(windows::core::Error),
    Empty,
}

impl std::fmt::Display for GifError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GifError::Io(e) => write!(f, "{e}"),
            GifError::Decode(e) => write!(f, "not a readable GIF ({})", e.message()),
            GifError::Encode(e) => write!(f, "video encoding failed ({})", e.message()),
            GifError::Empty => write!(f, "the GIF has no frames"),
        }
    }
}
impl std::error::Error for GifError {}

fn factory() -> windows::core::Result<IWICImagingFactory> {
    unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER) }
}

/// Reads a small unsigned metadata value (e.g. `/grctlext/Delay`), if present.
fn meta_u32(reader: &IWICMetadataQueryReader, name: &str) -> Option<u32> {
    let mut pv = PROPVARIANT::default();
    let n = HSTRING::from(name);
    unsafe { reader.GetMetadataByName(PCWSTR(n.as_ptr()), &mut pv) }.ok()?;
    let v = unsafe {
        let inner = &pv.Anonymous.Anonymous;
        match inner.vt {
            VT_UI1 => Some(inner.Anonymous.bVal as u32),
            VT_UI2 => Some(inner.Anonymous.uiVal as u32),
            VT_UI4 => Some(inner.Anonymous.ulVal),
            VT_BOOL => Some((inner.Anonymous.boolVal.0 != 0) as u32),
            _ => None,
        }
    };
    unsafe {
        let _ = PropVariantClear(&mut pv);
    }
    v
}

/// GIF delays are in centiseconds; like browsers, 0 or 1 cs means 10 cs.
fn delay_us(cs: u32) -> i64 {
    let cs = if cs <= 1 { 10 } else { cs };
    cs as i64 * 10_000
}

const MAX_GIF_DIM: u32 = 8192;
static PART_SEQ: AtomicU64 = AtomicU64::new(0);

/// Decodes and composites every frame, calling `emit(canvas_bgra, pts_us, duration_us)`.
fn composite_frames(gif: &Path, mut emit: impl FnMut(&[u8], u32, u32, i64, i64) -> Result<(), GifError>) -> Result<(), GifError> {
    let f = factory().map_err(GifError::Decode)?;
    let name = HSTRING::from(gif.as_os_str());
    let dec = unsafe { f.CreateDecoderFromFilename(PCWSTR(name.as_ptr()), None, GENERIC_READ, WICDecodeMetadataCacheOnLoad) }
        .map_err(GifError::Decode)?;
    let count = unsafe { dec.GetFrameCount() }.map_err(GifError::Decode)?;
    if count == 0 {
        return Err(GifError::Empty);
    }
    let first = unsafe { dec.GetFrame(0) }.map_err(GifError::Decode)?;
    let (mut fw, mut fh) = (0u32, 0u32);
    unsafe { first.GetSize(&mut fw, &mut fh) }.map_err(GifError::Decode)?;
    let (w, h) = match unsafe { dec.GetMetadataQueryReader() } {
        Ok(r) => (
            meta_u32(&r, "/logscrdesc/Width").filter(|&v| v > 0).unwrap_or(fw),
            meta_u32(&r, "/logscrdesc/Height").filter(|&v| v > 0).unwrap_or(fh),
        ),
        Err(_) => (fw, fh),
    };
    if w == 0 || h == 0 || w > MAX_GIF_DIM || h > MAX_GIF_DIM {
        return Err(GifError::Decode(windows::core::Error::from_hresult(E_INVALIDARG)));
    }
    let stride = w as usize * 4;
    let mut canvas = vec![0u8; stride * h as usize];
    let mut pts = 0i64;
    for i in 0..count {
        let frame = unsafe { dec.GetFrame(i) }.map_err(GifError::Decode)?;
        let meta = unsafe { frame.GetMetadataQueryReader() }.ok();
        let get = |n: &str| meta.as_ref().and_then(|m| meta_u32(m, n));
        let (left, top) = (get("/imgdesc/Left").unwrap_or(0), get("/imgdesc/Top").unwrap_or(0));
        let dur = delay_us(get("/grctlext/Delay").unwrap_or(0));
        let disposal = get("/grctlext/Disposal").unwrap_or(0);
        let (mut iw, mut ih) = (0u32, 0u32);
        unsafe { frame.GetSize(&mut iw, &mut ih) }.map_err(GifError::Decode)?;
        if iw == 0 || ih == 0 || iw > MAX_GIF_DIM || ih > MAX_GIF_DIM {
            return Err(GifError::Decode(windows::core::Error::from_hresult(E_INVALIDARG)));
        }
        let conv = unsafe { f.CreateFormatConverter() }.map_err(GifError::Decode)?;
        unsafe { conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom) }
            .map_err(GifError::Decode)?;
        let mut px = vec![0u8; iw as usize * ih as usize * 4];
        unsafe { conv.CopyPixels(std::ptr::null(), iw * 4, &mut px) }.map_err(GifError::Decode)?;

        let saved = (disposal == 3).then(|| canvas.clone());
        for y in 0..ih {
            let Some(cy) = top.checked_add(y) else { break };
            if cy >= h {
                break;
            }
            for x in 0..iw {
                let Some(cx) = left.checked_add(x) else { break };
                if cx >= w {
                    break;
                }
                let s = (y * iw + x) as usize * 4;
                if px[s + 3] == 0 {
                    continue; // transparent: keep what is underneath
                }
                let d = cy as usize * stride + cx as usize * 4;
                canvas[d..d + 4].copy_from_slice(&px[s..s + 4]);
            }
        }
        emit(&canvas, w, h, pts, dur)?;
        pts += dur;
        match disposal {
            2 => {
                // Restore to background: clear this frame's area to black.
                for y in top..top.saturating_add(ih).min(h) {
                    let a = y as usize * stride + left.min(w) as usize * 4;
                    let b = y as usize * stride + left.saturating_add(iw).min(w) as usize * 4;
                    canvas[a..b].fill(0);
                }
            }
            3 => canvas = saved.expect("saved for disposal 3"),
            _ => {}
        }
    }
    Ok(())
}

/// Converts `gif` to `cache_dir/<sha256>.mp4`, or returns the cached file if it exists.
/// Requires an `MfRuntime` (COM + MF) on this thread.
pub fn convert_gif(gif: &Path, cache_dir: &Path) -> Result<PathBuf, GifError> {
    let hash = sha256_file(gif).map_err(GifError::Io)?;
    let out = cache_dir.join(format!("{hash}.mp4"));
    if out.exists() {
        return Ok(out);
    }
    std::fs::create_dir_all(cache_dir).map_err(GifError::Io)?;
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let part = cache_dir.join(format!("{hash}.{}.{seq}.mp4.part", std::process::id()));
    let mut writer: Option<Mp4Writer> = None;
    let result = composite_frames(gif, |canvas, w, h, pts, dur| {
        if writer.is_none() {
            let bitrate = ((w as u64) * (h as u64) * 4).clamp(1_000_000, 50_000_000) as u32;
            writer = Some(Mp4Writer::create(&part, w, h, bitrate).map_err(GifError::Encode)?);
        }
        writer.as_mut().unwrap().write_frame(canvas, w * 4, pts, dur).map_err(GifError::Encode)
    })
    .and_then(|()| match writer.take() {
        Some(w) => w.finish().map_err(GifError::Encode),
        None => Err(GifError::Empty),
    });
    drop(writer);
    if let Err(e) = result {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&part, &out) {
        let _ = std::fs::remove_file(&part);
        if out.exists() {
            return Ok(out);
        }
        return Err(GifError::Io(e));
    }
    Ok(out)
}

/// Test helper: writes an animated GIF whose frames cycle through solid colors.
#[doc(hidden)]
pub fn write_test_gif(path: &Path, w: u32, h: u32, delays_cs: &[u16]) -> windows::core::Result<()> {
    let f = factory()?;
    unsafe {
        let stream = f.CreateStream()?;
        let name = HSTRING::from(path.as_os_str());
        stream.InitializeFromFilename(PCWSTR(name.as_ptr()), windows::Win32::Foundation::GENERIC_WRITE.0)?;
        let enc = f.CreateEncoder(&GUID_ContainerFormatGif, std::ptr::null())?;
        enc.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let palette = f.CreatePalette()?;
        palette.InitializeCustom(&[0xFFFF0000, 0xFF00FF00, 0xFF0000FF, 0xFF000000])?;
        for (i, &d) in delays_cs.iter().enumerate() {
            let mut frame = None;
            enc.CreateNewFrame(&mut frame, std::ptr::null_mut())?;
            let frame = frame.expect("CreateNewFrame returned no frame");
            frame.Initialize(None)?;
            frame.SetSize(w, h)?;
            let mut fmt = GUID_WICPixelFormat8bppIndexed;
            frame.SetPixelFormat(&mut fmt)?;
            frame.SetPalette(&palette)?;
            let meta = frame.GetMetadataQueryWriter()?;
            let mut pv = PROPVARIANT::default();
            (*pv.Anonymous.Anonymous).vt = VT_UI2;
            (*pv.Anonymous.Anonymous).Anonymous.uiVal = d;
            let key = HSTRING::from("/grctlext/Delay");
            meta.SetMetadataByName(PCWSTR(key.as_ptr()), &pv)?;
            let px = vec![(i % 3) as u8; (w * h) as usize];
            frame.WritePixels(h, w, &px)?;
            frame.Commit()?;
        }
        enc.Commit()?;
        stream.Commit(windows::Win32::System::Com::STGC_DEFAULT)?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use livepaper_core::media::{MfRuntime, duration_us};

    pub(crate) fn test_dir() -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join("livepaper-test").join(format!(
            "app-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn converts_and_caches() {
        let _mf = MfRuntime::start().unwrap();
        let dir = test_dir();
        let gif = dir.join("three.gif");
        write_test_gif(&gif, 64, 64, &[10, 10, 10]).unwrap();
        let cache = dir.join("cache");
        let mp4 = convert_gif(&gif, &cache).unwrap();
        assert!(mp4.starts_with(&cache));
        let d = duration_us(&mp4).unwrap();
        assert!((d - 300_000).abs() <= 34_000, "duration {d}");
        let mtime = std::fs::metadata(&mp4).unwrap().modified().unwrap();
        let again = convert_gif(&gif, &cache).unwrap();
        assert_eq!(again, mp4);
        assert_eq!(std::fs::metadata(&again).unwrap().modified().unwrap(), mtime);
    }

    #[test]
    fn odd_gifs_convert() {
        let _mf = MfRuntime::start().unwrap();
        let dir = test_dir();
        let gif = dir.join("odd.gif");
        write_test_gif(&gif, 65, 33, &[0, 1, 5]).unwrap();
        let d = duration_us(&convert_gif(&gif, &dir.join("cache")).unwrap()).unwrap();
        assert!((d - 250_000).abs() <= 34_000, "duration {d}");
    }

    #[test]
    fn single_frame_gif_converts() {
        let _mf = MfRuntime::start().unwrap();
        let dir = test_dir();
        let gif = dir.join("one.gif");
        write_test_gif(&gif, 40, 40, &[0]).unwrap();
        let d = duration_us(&convert_gif(&gif, &dir.join("cache")).unwrap()).unwrap();
        assert!((d - 100_000).abs() <= 34_000, "duration {d}");
    }

    #[test]
    fn not_a_gif_errors() {
        let _mf = MfRuntime::start().unwrap();
        let dir = test_dir();
        let p = dir.join("fake.gif");
        std::fs::write(&p, b"definitely not a gif").unwrap();
        assert!(convert_gif(&p, &dir.join("cache")).is_err());
        assert!(std::fs::read_dir(dir.join("cache")).map(|d| d.count()).unwrap_or(0) == 0);
    }
}
