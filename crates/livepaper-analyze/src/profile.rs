//! Profiling the video file itself, offline: compressed frame sizes, keyframes,
//! scene changes, and which codecs this machine's GPUs decode in hardware.

/// One compressed frame as stored in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
    pub pts_us: i64,
    pub bytes: u32,
    pub keyframe: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoProfile {
    pub duration_us: i64,
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    /// `H.264`, `HEVC`, `AV1`, `VP9`, or the subtype GUID for anything else.
    pub codec: String,
    pub frames: Vec<FrameInfo>,
    /// (pts, score 0..=1) for each frame after the first.
    pub scene: Vec<(i64, f32)>,
}

/// Width and height of the frames compared for scene changes.
pub const SCENE_SIZE: (u32, u32) = (64, 36);

/// How different two BGRA frames look: mean absolute luma difference, 0..=1.
pub fn scene_score(prev: &[u8], cur: &[u8]) -> f32 {
    if prev.len() != cur.len() || prev.len() < 4 {
        return 0.0;
    }
    let luma = |p: &[u8]| (77 * p[2] as u32 + 150 * p[1] as u32 + 29 * p[0] as u32) >> 8;
    let (sum, n) = prev.chunks_exact(4).zip(cur.chunks_exact(4)).fold((0u64, 0u64), |(s, n), (a, b)| (s + luma(a).abs_diff(luma(b)) as u64, n + 1));
    sum as f32 / n as f32 / 255.0
}

#[cfg(windows)]
pub use mf::{hardware_decoders, profile};

#[cfg(windows)]
mod mf {
    use super::*;
    use std::path::Path;
    use windows::Win32::Media::MediaFoundation::*;
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::core::{GUID, HSTRING, PCWSTR};

    const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

    fn codec_name(subtype: &GUID) -> String {
        let s = *subtype;
        if s == MFVideoFormat_H264 {
            "H.264".into()
        } else if s == MFVideoFormat_HEVC || s == MFVideoFormat_HEVC_ES {
            "HEVC".into()
        } else if s == MFVideoFormat_AV1 {
            "AV1".into()
        } else if s == MFVideoFormat_VP90 {
            "VP9".into()
        } else {
            format!("{s:?}")
        }
    }

    fn reader(path: &Path, advanced: bool) -> windows::core::Result<IMFSourceReader> {
        unsafe {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.unwrap();
            if advanced {
                attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)?;
            }
            let url = HSTRING::from(path.as_os_str());
            let r = MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), &attrs)?;
            r.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            r.SetStreamSelection(VIDEO, true)?;
            Ok(r)
        }
    }

    /// Reads one sample; `None` at the end of the stream.
    fn next(r: &IMFSourceReader) -> windows::core::Result<Option<(i64, IMFSample)>> {
        loop {
            let (mut flags, mut ts, mut sample) = (0u32, 0i64, None);
            unsafe { r.ReadSample(VIDEO, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))? };
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
            if let Some(s) = sample {
                return Ok(Some((ts / 10, s)));
            }
        }
    }

    /// Profiles a video file. Media Foundation must be started on this thread.
    pub fn profile(path: &Path) -> windows::core::Result<VideoProfile> {
        let compressed = reader(path, false)?;
        let native = unsafe { compressed.GetNativeMediaType(VIDEO, 0)? };
        let subtype = unsafe { native.GetGUID(&MF_MT_SUBTYPE)? };
        let size = unsafe { native.GetUINT64(&MF_MT_FRAME_SIZE) }.unwrap_or(0);
        let (width, height) = ((size >> 32) as u32, size as u32);
        let rate = unsafe { native.GetUINT64(&MF_MT_FRAME_RATE) }.unwrap_or(0);
        let (num, den) = ((rate >> 32) as f32, (rate as u32) as f32);

        // Compressed frames: no output type set, so the reader doesn't decode.
        let mut frames = Vec::new();
        while let Some((pts_us, s)) = next(&compressed)? {
            let bytes = unsafe { s.GetTotalLength() }.unwrap_or(0);
            let keyframe = unsafe { s.GetUINT32(&MFSampleExtension_CleanPoint) }.unwrap_or(0) != 0;
            frames.push(FrameInfo { pts_us, bytes, keyframe });
        }
        frames.sort_by_key(|f| f.pts_us); // B-frames arrive in decode order

        let duration_us = livepaper_core::media::duration_us(path).unwrap_or_else(|_| frames.last().map_or(0, |f| f.pts_us));
        let fps = if den > 0.0 && num > 0.0 {
            num / den
        } else if duration_us > 0 {
            frames.len() as f32 / (duration_us as f32 / 1e6)
        } else {
            0.0
        };

        // Scene changes: decode tiny frames and compare neighbours.
        let small = reader(path, true)?;
        unsafe {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            t.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            t.SetUINT64(&MF_MT_FRAME_SIZE, ((SCENE_SIZE.0 as u64) << 32) | SCENE_SIZE.1 as u64)?;
            small.SetCurrentMediaType(VIDEO, None, &t)?;
        }
        let mut scene = Vec::new();
        let mut prev: Vec<u8> = Vec::new();
        while let Some((pts_us, s)) = next(&small)? {
            let cur = unsafe {
                let buf = s.ConvertToContiguousBuffer()?;
                let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
                buf.Lock(&mut p, None, Some(&mut len))?;
                let v = std::slice::from_raw_parts(p, len as usize).to_vec();
                buf.Unlock()?;
                v
            };
            if !prev.is_empty() {
                scene.push((pts_us, scene_score(&prev, &cur)));
            }
            prev = cur;
        }
        Ok(VideoProfile { duration_us, width, height, fps, codec: codec_name(&subtype), frames, scene })
    }

    /// Codecs (`H.264`, `HEVC`, `AV1`, `VP9`) that a hardware decoder on this machine accepts.
    pub fn hardware_decoders() -> Vec<String> {
        let mut out = Vec::new();
        for subtype in [MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_AV1, MFVideoFormat_VP90] {
            let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
            let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
            let mut count = 0u32;
            let ok = unsafe { MFTEnumEx(MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER, Some(&input), None, &mut list, &mut count) }.is_ok();
            if ok && !list.is_null() {
                unsafe {
                    for i in 0..count as usize {
                        drop(std::ptr::read(list.add(i))); // release each activation object
                    }
                    CoTaskMemFree(Some(list as _));
                }
                if count > 0 {
                    out.push(codec_name(&subtype));
                }
            }
        }
        out
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    #[cfg(windows)]
    use livepaper_core::media::{MfRuntime, testutil::make_test_video};

    #[cfg(windows)]
    pub(crate) fn test_dir() -> std::path::PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let d = std::env::temp_dir().join("livepaper-test").join(format!("analyze-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[cfg(windows)]
    #[test]
    fn profile_fixture() {
        let _mf = MfRuntime::start().unwrap();
        let path = test_dir().join("clip.mp4");
        make_test_video(&path, 320, 180, 60, 30).unwrap();
        let p = profile(&path).unwrap();
        assert_eq!(p.frames.len(), 60);
        assert!(p.frames[0].keyframe);
        assert!(p.frames.iter().all(|f| f.bytes > 0));
        assert!((p.duration_us - 2_000_000).abs() <= 34_000, "duration {}", p.duration_us);
        assert_eq!(p.codec, "H.264");
        assert_eq!((p.width, p.height), (320, 180));
        assert!((p.fps - 30.0).abs() < 0.5, "fps {}", p.fps);
        let score_at = |pts: i64| p.scene.iter().find(|(t, _)| (*t - pts).abs() < 20_000).map(|(_, s)| *s).unwrap_or(0.0);
        // Red→green and green→blue changes are large luma jumps.
        for frame in [10, 20, 40, 50] {
            let s = score_at(frame * 1_000_000 / 30);
            assert!(s > 0.25, "scene score at frame {frame}: {s}");
        }
        // Blue→red is a smaller luma change but still clearly not a static frame.
        assert!(score_at(30 * 1_000_000 / 30) > 0.1);
        // Inside a solid-color run nothing changes.
        assert!(score_at(5 * 1_000_000 / 30) < 0.05);
    }

    #[test]
    fn scene_score_bounds() {
        let black = vec![0u8; 64 * 36 * 4];
        let white = vec![255u8; 64 * 36 * 4];
        assert_eq!(scene_score(&black, &black), 0.0);
        assert!((scene_score(&black, &white) - 1.0).abs() < 0.01);
        assert_eq!(scene_score(&black, &[]), 0.0);
    }

    #[cfg(windows)]
    #[test]
    fn missing_file_is_an_error() {
        let _mf = MfRuntime::start().unwrap();
        assert!(profile(&test_dir().join("nope.mp4")).is_err());
    }
}
