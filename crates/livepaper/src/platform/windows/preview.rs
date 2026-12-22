//! Small looping preview clips of previous wallpapers, made once and cached.
//!
//! A preview is the first few seconds of a video at tile size, letterboxed, so the
//! Previous wallpapers window can loop a dozen of them for almost nothing.

use livepaper_core::media::{Mp4Writer, sha256_hex};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING, Interface, PCWSTR};

pub const PREVIEW_W: u32 = 256;
pub const PREVIEW_H: u32 = 144;
pub const PREVIEW_FPS: u32 = 15;
pub const PREVIEW_SECONDS: u32 = 4;
const BITRATE: u32 = 600_000;
const FRAME_BYTES: usize = (PREVIEW_W * PREVIEW_H * 4) as usize;
const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// A finished preview and the size of the video it was made from.
#[derive(Clone, Debug, PartialEq)]
pub struct Made {
    pub preview: PathBuf,
    pub native: (u32, u32),
}

/// Names a preview by the video's path, size and modified time, so a changed file gets a
/// new preview without reading the whole video.
pub fn preview_key(video: &Path) -> std::io::Result<String> {
    let m = std::fs::metadata(video)?;
    let mtime = m.modified()?.duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let id = format!("{}|{}|{}", video.to_string_lossy().to_lowercase(), m.len(), mtime);
    Ok(sha256_hex(id.as_bytes()))
}

/// `cache_dir\previews\<key>.mp4`
pub fn preview_path(video: &Path, cache_dir: &Path) -> std::io::Result<PathBuf> {
    Ok(cache_dir.join("previews").join(format!("{}.mp4", preview_key(video)?)))
}

/// The video's own width and height. Needs an `MfRuntime` on this thread.
pub fn native_size(video: &Path) -> windows::core::Result<(u32, u32)> {
    let url = HSTRING::from(video.as_os_str());
    let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), None)? };
    Ok(split(unsafe { reader.GetNativeMediaType(VIDEO, 0)?.GetUINT64(&MF_MT_FRAME_SIZE)? }))
}

/// Makes (or finds) the preview of `video`. Written as `.part` and renamed, so a crash
/// never leaves a half-written preview that looks finished. Needs an `MfRuntime`.
pub fn make_preview(video: &Path, cache_dir: &Path) -> Result<Made, String> {
    let target = preview_path(video, cache_dir).map_err(|e| e.to_string())?;
    if target.exists() {
        return Ok(Made { native: native_size(video).map_err(|e| e.message())?, preview: target });
    }
    if let Some(dir) = target.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut part = target.as_os_str().to_owned();
    part.push(".part");
    let part = PathBuf::from(part);
    let _ = std::fs::remove_file(&part);
    match write_preview(video, &part) {
        Ok(native) => {
            std::fs::rename(&part, &target).map_err(|e| e.to_string())?;
            Ok(Made { preview: target, native })
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e.message())
        }
    }
}

fn write_preview(video: &Path, out: &Path) -> windows::core::Result<(u32, u32)> {
    let (mut src, native, fps) = RgbReader::open(video, Some((PREVIEW_W, PREVIEW_H)))?;
    // About 15 frames a second: scales cleanly for 30, 60 and 120 fps videos.
    let step = ((fps / PREVIEW_FPS as f64).round() as u64).max(1);
    let frame_us = (1_000_000.0 / if fps > 0.0 { fps } else { 30.0 }) as i64;
    let mut frame = vec![0u8; src.frame_bytes()];
    let mut tile = vec![0u8; FRAME_BYTES];
    let mut writer = Mp4Writer::create(out, PREVIEW_W, PREVIEW_H, BITRATE)?;
    let (mut i, mut written) = (0u64, 0u32);
    let mut first_pts: Option<i64> = None;
    while let Some(pts) = src.read(&mut frame)? {
        let rel_pts = pts.saturating_sub(*first_pts.get_or_insert(pts)).max(0);
        if rel_pts >= PREVIEW_SECONDS as i64 * 1_000_000 {
            break;
        }
        if i % step == 0 {
            letterbox(&frame, src.size, &mut tile);
            writer.write_frame(&tile, PREVIEW_W * 4, rel_pts, frame_us * step as i64)?;
            written += 1;
        }
        i += 1;
    }
    if written == 0 {
        return Err(windows::core::Error::from_hresult(E_FAIL));
    }
    writer.finish()?;
    Ok(native)
}

/// Loops a preview, frame by frame, as 256×144 top-down BGRA.
pub struct PreviewReader {
    src: RgbReader,
    frame: Vec<u8>,
    tile: Vec<u8>,
}

impl PreviewReader {
    pub fn open(preview: &Path) -> windows::core::Result<PreviewReader> {
        let (src, _, _) = RgbReader::open(preview, None)?;
        // A 256×144 clip needs one decoder thread; by default each open tile would get one per core.
        super::decoder::limit_worker_threads(&src.reader, 1);
        let frame = vec![0u8; src.frame_bytes()];
        Ok(PreviewReader { src, frame, tile: vec![0u8; FRAME_BYTES] })
    }

    /// The next frame; after the last one, the first again.
    pub fn next_frame(&mut self) -> windows::core::Result<&[u8]> {
        if self.src.read(&mut self.frame)?.is_none() {
            self.src.rewind()?;
            if self.src.read(&mut self.frame)?.is_none() {
                return Err(windows::core::Error::from_hresult(E_FAIL));
            }
        }
        letterbox(&self.frame, self.src.size, &mut self.tile);
        Ok(&self.tile)
    }
}

/// A preview's first frame as 256×144 top-down BGRA.
pub fn first_frame(preview: &Path) -> windows::core::Result<Vec<u8>> {
    Ok(PreviewReader::open(preview)?.next_frame()?.to_vec())
}

fn split(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

/// The largest even size with `native`'s shape that fits in `bound`.
fn fit(native: (u32, u32), bound: (u32, u32)) -> (u32, u32) {
    let s = (bound.0 as f64 / native.0.max(1) as f64).min(bound.1 as f64 / native.1.max(1) as f64);
    let even = |v: f64, max: u32| (((v.round() as u32).max(2) + 1) & !1).min(max);
    (even(native.0 as f64 * s, bound.0), even(native.1 as f64 * s, bound.1))
}

/// Copies a `size` frame into the middle of a black 256×144 tile.
fn letterbox(frame: &[u8], size: (u32, u32), tile: &mut [u8]) {
    tile.fill(0);
    let (w, h) = (size.0.min(PREVIEW_W) as usize, size.1.min(PREVIEW_H) as usize);
    let (x0, y0) = ((PREVIEW_W as usize - w) / 2, (PREVIEW_H as usize - h) / 2);
    let src_row = size.0 as usize * 4;
    let dst_row = PREVIEW_W as usize * 4;
    for y in 0..h {
        let s = &frame[y * src_row..y * src_row + w * 4];
        let d = (y0 + y) * dst_row + x0 * 4;
        tile[d..d + w * 4].copy_from_slice(s);
    }
}

/// A source reader that hands out RGB32 frames as tightly packed top-down rows.
struct RgbReader {
    reader: IMFSourceReader,
    size: (u32, u32),
    /// Bytes per row in a contiguous buffer; negative for bottom-up images.
    stride: i32,
}

impl RgbReader {
    /// Opens `path`, scaled to fit `fit_in` if given. Returns the reader, the native size
    /// and the frame rate (0 if unknown).
    fn open(path: &Path, fit_in: Option<(u32, u32)>) -> windows::core::Result<(RgbReader, (u32, u32), f64)> {
        unsafe {
            let mut attrs: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.expect("attributes");
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            let url = HSTRING::from(path.as_os_str());
            let reader = MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), &attrs)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(VIDEO, true)?;
            let native_type = reader.GetNativeMediaType(VIDEO, 0)?;
            let native = split(native_type.GetUINT64(&MF_MT_FRAME_SIZE)?);
            let fps = native_type.GetUINT64(&MF_MT_FRAME_RATE).map(split).map(|(n, d)| if d > 0 { n as f64 / d as f64 } else { 0.0 }).unwrap_or(0.0);
            let out = fit_in.map(|b| fit(native, b)).unwrap_or(native);
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, ((out.0 as u64) << 32) | out.1 as u64)?;
            reader.SetCurrentMediaType(VIDEO, None, &t)?;
            let cur = reader.GetCurrentMediaType(VIDEO)?;
            let size = split(cur.GetUINT64(&MF_MT_FRAME_SIZE)?);
            let stride = cur.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(size.0 as i32 * 4);
            Ok((RgbReader { reader, size, stride }, native, fps))
        }
    }

    fn frame_bytes(&self) -> usize {
        self.size.0 as usize * 4 * self.size.1 as usize
    }

    /// Fills `out` with the next frame and returns its time in µs, or `None` at the end.
    fn read(&mut self, out: &mut [u8]) -> windows::core::Result<Option<i64>> {
        let too_small = || windows::core::Error::from_hresult(MF_E_BUFFERTOOSMALL);
        loop {
            let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
            unsafe { self.reader.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))? };
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(windows::core::Error::from_hresult(MF_E_INVALIDREQUEST));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                let cur = unsafe { self.reader.GetCurrentMediaType(VIDEO)? };
                self.size = split(unsafe { cur.GetUINT64(&MF_MT_FRAME_SIZE)? });
                self.stride = unsafe { cur.GetUINT32(&MF_MT_DEFAULT_STRIDE) }
                    .map(|s| s as i32)
                    .unwrap_or(self.size.0 as i32 * 4);
            }
            let Some(sample): Option<IMFSample> = sample else { continue };
            let row = (self.size.0 as usize).checked_mul(4).ok_or_else(too_small)?;
            let h = self.size.1 as usize;
            let out_need = row.checked_mul(h).ok_or_else(too_small)?;
            if out.len() < out_need {
                return Err(too_small());
            }
            if h == 0 || row == 0 {
                return Ok(Some(ts / 10));
            }
            unsafe {
                let buffer = if sample.GetBufferCount()? > 1 {
                    sample.ConvertToContiguousBuffer()?
                } else {
                    sample.GetBufferByIndex(0)?
                };
                if let Ok(b2) = buffer.cast::<IMF2DBuffer2>() {
                    let (mut scan0, mut pitch, mut start, mut len) = (std::ptr::null_mut(), 0i32, std::ptr::null_mut(), 0u32);
                    b2.Lock2DSize(MF2DBuffer_LockFlags_Read, &mut scan0, &mut pitch, &mut start, &mut len)?;
                    let abs_pitch = pitch.unsigned_abs() as usize;
                    let fits = !scan0.is_null()
                        && !start.is_null()
                        && (scan0 as usize) >= (start as usize)
                        && abs_pitch >= row
                        && (start as usize).checked_add(len as usize).is_some_and(|buf_end| {
                            let s0 = scan0 as usize;
                            let step_rows = (h - 1).checked_mul(abs_pitch);
                            if pitch > 0 {
                                step_rows
                                    .and_then(|d| d.checked_add(row))
                                    .and_then(|span| s0.checked_add(span))
                                    .is_some_and(|end| end <= buf_end)
                            } else {
                                step_rows
                                    .and_then(|back| s0.checked_sub(back))
                                    .is_some_and(|min_addr| min_addr >= start as usize)
                                    && s0.checked_add(row).is_some_and(|end| end <= buf_end)
                            }
                        });
                    if fits {
                        for y in 0..h {
                            std::ptr::copy_nonoverlapping(scan0.offset(y as isize * pitch as isize), out[y * row..].as_mut_ptr(), row);
                        }
                    }
                    b2.Unlock2D()?;
                    if !fits {
                        return Err(too_small());
                    }
                } else if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                    // Lock2D gives the top row and a pitch that is negative for bottom-up images.
                    let (mut p, mut pitch) = (std::ptr::null_mut(), 0i32);
                    b2.Lock2D(&mut p, &mut pitch)?;
                    let fits = !p.is_null() && (pitch.unsigned_abs() as usize) >= row;
                    if fits {
                        for y in 0..h {
                            std::ptr::copy_nonoverlapping(p.offset(y as isize * pitch as isize), out[y * row..].as_mut_ptr(), row);
                        }
                    }
                    b2.Unlock2D()?;
                    if !fits {
                        return Err(too_small());
                    }
                } else {
                    let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                    buffer.Lock(&mut p, None, Some(&mut len))?;
                    let pitch = self.stride.unsigned_abs() as usize;
                    let fits = !p.is_null() && pitch >= row && pitch.checked_mul(h).is_some_and(|need| need <= len as usize);
                    if fits {
                        for y in 0..h {
                            let src_y = if self.stride < 0 { h - 1 - y } else { y };
                            std::ptr::copy_nonoverlapping(p.add(src_y * pitch), out[y * row..].as_mut_ptr(), row);
                        }
                    }
                    buffer.Unlock()?;
                    if !fits {
                        return Err(too_small());
                    }
                }
            }
            return Ok(Some(ts / 10));
        }
    }

    fn rewind(&mut self) -> windows::core::Result<()> {
        let mut pv = PROPVARIANT::default();
        unsafe {
            (*pv.Anonymous.Anonymous).vt = VT_I8;
            (*pv.Anonymous.Anonymous).Anonymous.hVal = 0;
            self.reader.SetCurrentPosition(&GUID::zeroed(), &pv)
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::windows::gif::tests::test_dir;
    use livepaper_core::media::{MfRuntime, duration_us, testutil::make_test_video};
    use std::path::PathBuf;

    fn dir(name: &str) -> PathBuf {
        let d = test_dir().join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn preview_reader_decodes_on_one_thread() {
        use crate::platform::windows::decoder::decoder_codec_api;
        use windows::Win32::Media::MediaFoundation::CODECAPI_AVDecNumWorkerThreads;
        let _mf = MfRuntime::start().unwrap();
        let d = dir("pv-threads");
        let v = d.join("v.mp4");
        make_test_video(&v, 320, 180, 30, 30).unwrap();
        let made = make_preview(&v, &d.join("cache")).unwrap();
        let r = PreviewReader::open(&made.preview).unwrap();
        let api = decoder_codec_api(&r.src.reader).expect("a decoder in the reader");
        let threads = unsafe { api.GetValue(&CODECAPI_AVDecNumWorkerThreads) }.unwrap();
        assert_eq!(unsafe { threads.Anonymous.Anonymous.Anonymous.lVal }, 1);
    }

    #[test]
    fn preview_is_256x144_and_at_most_4_seconds() {
        let _mf = MfRuntime::start().unwrap();
        let d = dir("pv-long");
        let v = d.join("long.mp4");
        make_test_video(&v, 320, 180, 300, 30).unwrap();
        let made = make_preview(&v, &d.join("cache")).unwrap();
        assert!(duration_us(&made.preview).unwrap() <= 4_100_000, "{}", duration_us(&made.preview).unwrap());
        assert_eq!(native_size(&made.preview).unwrap(), (PREVIEW_W, PREVIEW_H));
        assert_eq!(made.native, (320, 180));
    }

    #[test]
    fn short_video_previews_whole_length() {
        let _mf = MfRuntime::start().unwrap();
        let d = dir("pv-short");
        let v = d.join("short.mp4");
        make_test_video(&v, 320, 180, 45, 30).unwrap();
        let made = make_preview(&v, &d.join("cache")).unwrap();
        let dur = duration_us(&made.preview).unwrap();
        assert!((dur - 1_500_000).abs() <= 200_000, "{dur}");
    }

    #[test]
    fn portrait_video_preview_is_letterboxed() {
        let _mf = MfRuntime::start().unwrap();
        let d = dir("pv-portrait");
        let v = d.join("tall.mp4");
        make_test_video(&v, 180, 320, 10, 30).unwrap();
        let made = make_preview(&v, &d.join("cache")).unwrap();
        let f = first_frame(&made.preview).unwrap();
        let px = |x: u32, y: u32| {
            let o = ((y * PREVIEW_W + x) * 4) as usize;
            [f[o], f[o + 1], f[o + 2]]
        };
        let [b, g, r] = px(128, 72);
        assert!(r > 200 && g < 60 && b < 60, "centre {:?}", px(128, 72));
        assert!(px(8, 72).iter().all(|&c| c < 16), "bar {:?}", px(8, 72));
    }

    #[test]
    fn changed_file_gets_new_key() {
        let d = dir("pv-key");
        let v = d.join("k.mp4");
        std::fs::write(&v, b"one").unwrap();
        let a = preview_key(&v).unwrap();
        std::fs::write(&v, b"two and more").unwrap();
        assert_ne!(a, preview_key(&v).unwrap());
    }

    #[test]
    fn stale_part_file_is_rebuilt() {
        let _mf = MfRuntime::start().unwrap();
        let d = dir("pv-part");
        let v = d.join("p.mp4");
        make_test_video(&v, 320, 180, 30, 30).unwrap();
        let cache = d.join("cache");
        let target = preview_path(&v, &cache).unwrap();
        std::fs::create_dir_all(target.parent().unwrap()).unwrap();
        let mut part = target.as_os_str().to_owned();
        part.push(".part");
        let part = PathBuf::from(part);
        std::fs::write(&part, b"garbage").unwrap();
        let made = make_preview(&v, &cache).unwrap();
        assert!(!part.exists());
        assert_eq!(made.preview, target);
        assert!(first_frame(&made.preview).is_ok());
    }

    #[test]
    fn failed_preview_leaves_nothing() {
        let _mf = MfRuntime::start().unwrap();
        let d = dir("pv-bad");
        let v = d.join("bad.mp4");
        std::fs::write(&v, b"not a video at all").unwrap();
        assert!(make_preview(&v, &d.join("cache")).is_err());
        let left = std::fs::read_dir(d.join("cache").join("previews")).map(|r| r.count()).unwrap_or(0);
        assert_eq!(left, 0);
    }

    #[test]
    fn reader_loops() {
        let _mf = MfRuntime::start().unwrap();
        let d = dir("pv-loop");
        let v = d.join("l.mp4");
        make_test_video(&v, 320, 180, 120, 30).unwrap();
        let made = make_preview(&v, &d.join("cache")).unwrap();
        let mut r = PreviewReader::open(&made.preview).unwrap();
        for _ in 0..(PREVIEW_FPS * PREVIEW_SECONDS + 5) {
            assert_eq!(r.next_frame().unwrap().len(), (PREVIEW_W * PREVIEW_H * 4) as usize);
        }
    }

    #[test]
    fn nonzero_start_pts_generates_valid_preview() {
        let _mf = MfRuntime::start().unwrap();
        let d = dir("pv-offset-pts");
        let v = d.join("offset.mp4");
        let (w, h) = (320u32, 180u32);
        let mut frame = vec![0u8; (w * h * 4) as usize];
        for px in frame.chunks_exact_mut(4) {
            px.copy_from_slice(&[0, 0, 255, 255]); // red
        }
        let mut wr = Mp4Writer::create(&v, w, h, 1_000_000).unwrap();
        let start_pts_us = 10_000_000i64; // 10 seconds (> PREVIEW_SECONDS)
        for i in 0..45i64 {
            wr.write_frame(&frame, w * 4, start_pts_us + i * 33_333, 33_333).unwrap();
        }
        wr.finish().unwrap();

        let made = make_preview(&v, &d.join("cache")).unwrap();
        assert_eq!(made.native, (w, h));
        let dur = duration_us(&made.preview).unwrap();
        assert!(dur > 500_000 && dur <= 4_100_000, "unexpected preview duration {dur}");
        assert_eq!(first_frame(&made.preview).unwrap().len(), FRAME_BYTES);
    }
}
