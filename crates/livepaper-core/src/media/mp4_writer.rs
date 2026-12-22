//! Encodes BGRA frames to an H.264 MP4 with Media Foundation's Sink Writer.

use super::wide;
use std::path::Path;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::Media::MediaFoundation::*;
use windows::core::PCWSTR;

pub struct Mp4Writer {
    writer: IMFSinkWriter,
    stream: u32,
    width: u32,
    height: u32,
    frames: u64,
}

fn pack(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | lo as u64
}

fn video_type(subtype: &windows::core::GUID, w: u32, h: u32) -> windows::core::Result<IMFMediaType> {
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT64(&MF_MT_FRAME_SIZE, pack(w, h))?;
        t.SetUINT64(&MF_MT_FRAME_RATE, pack(30, 1))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
        Ok(t)
    }
}

fn open(path: &Path, w: u32, h: u32, bitrate: u32, hardware: bool) -> windows::core::Result<(IMFSinkWriter, u32)> {
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.expect("MFCreateAttributes returned no attributes");
        attrs.SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, hardware as u32)?;
        // Don't infer the container from the extension: callers write to temp names.
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)?;
        let url = wide(path);
        let writer = MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, &attrs)?;
        let out = video_type(&MFVideoFormat_H264, w, h)?;
        out.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
        let stream = writer.AddStream(&out)?;
        let input = video_type(&MFVideoFormat_RGB32, w, h)?;
        // Positive stride = top-down rows, matching how callers fill buffers.
        input.SetUINT32(&MF_MT_DEFAULT_STRIDE, w * 4)?;
        writer.SetInputMediaType(stream, &input, None)?;
        writer.BeginWriting()?;
        Ok((writer, stream))
    }
}

impl Mp4Writer {
    /// Creates an H.264 MP4. Odd sizes are padded up to even with black.
    /// Tries hardware encoding first and falls back to Windows' software encoder.
    /// Requires a [`super::MfRuntime`] on this thread.
    pub fn create(path: &Path, width: u32, height: u32, bitrate: u32) -> windows::core::Result<Mp4Writer> {
        if width == 0 || height == 0 {
            return Err(windows::core::Error::from_hresult(E_INVALIDARG));
        }
        let Some(w) = width.checked_add(width & 1) else {
            return Err(windows::core::Error::from_hresult(E_INVALIDARG));
        };
        let Some(h) = height.checked_add(height & 1) else {
            return Err(windows::core::Error::from_hresult(E_INVALIDARG));
        };
        if w.checked_mul(4).and_then(|row| row.checked_mul(h)).is_none() {
            return Err(windows::core::Error::from_hresult(E_INVALIDARG));
        }
        let (writer, stream) = match open(path, w, h, bitrate, true) {
            Ok(x) => x,
            Err(_) => {
                let _ = std::fs::remove_file(path);
                open(path, w, h, bitrate, false)?
            }
        };
        Ok(Mp4Writer { writer, stream, width: w, height: h, frames: 0 })
    }

    /// Writes one top-down BGRA frame of the size given to `create` (before padding).
    pub fn write_frame(&mut self, bgra: &[u8], stride: u32, pts_us: i64, duration_us: i64) -> windows::core::Result<()> {
        if stride == 0 {
            return Err(windows::core::Error::from_hresult(E_INVALIDARG));
        }
        let row = (self.width * 4) as usize;
        let len = row * self.height as usize;
        unsafe {
            let buf = MFCreateMemoryBuffer(len as u32)?;
            let mut p = std::ptr::null_mut();
            buf.Lock(&mut p, None, None)?;
            let dst = std::slice::from_raw_parts_mut(p, len);
            dst.fill(0);
            let src_rows = bgra.len() / stride as usize;
            for (y, chunk) in bgra.chunks(stride as usize).take(src_rows.min(self.height as usize)).enumerate() {
                let n = chunk.len().min(row);
                dst[y * row..y * row + n].copy_from_slice(&chunk[..n]);
            }
            buf.Unlock()?;
            buf.SetCurrentLength(len as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buf)?;
            sample.SetSampleTime(pts_us * 10)?;
            sample.SetSampleDuration(duration_us * 10)?;
            self.writer.WriteSample(self.stream, &sample)?;
            self.frames += 1;
            Ok(())
        }
    }

    pub fn finish(self) -> windows::core::Result<()> {
        unsafe {
            if self.frames > 0 {
                let _ = self.writer.NotifyEndOfSegment(self.stream);
            }
            self.writer.Finalize()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::tempdir_in_target;
    use crate::media::{MfRuntime, duration_us};

    #[test]
    fn writes_playable_mp4() {
        let _mf = MfRuntime::start().unwrap();
        let p = tempdir_in_target().join("a.mp4");
        crate::media::testutil::make_test_video(&p, 320, 180, 60, 30).unwrap();
        let d = duration_us(&p).unwrap();
        assert!((d - 2_000_000).abs() <= 33_334, "duration {d}");
    }

    #[test]
    fn odd_size_is_padded() {
        let _mf = MfRuntime::start().unwrap();
        let p = tempdir_in_target().join("odd.mp4");
        crate::media::testutil::make_test_video(&p, 321, 181, 10, 30).unwrap();
        assert!(duration_us(&p).unwrap() > 0);
    }

    #[test]
    fn variable_frame_durations_are_kept() {
        let _mf = MfRuntime::start().unwrap();
        let p = tempdir_in_target().join("vfr.mp4");
        let frame = vec![0u8; 64 * 64 * 4];
        let mut w = Mp4Writer::create(&p, 64, 64, 1_000_000).unwrap();
        w.write_frame(&frame, 64 * 4, 0, 100_000).unwrap();
        w.write_frame(&frame, 64 * 4, 100_000, 500_000).unwrap();
        w.finish().unwrap();
        let d = duration_us(&p).unwrap();
        assert!((d - 600_000).abs() <= 40_000, "duration {d}");
    }

    #[test]
    fn rejects_zero_dimensions_overflow_and_zero_stride() {
        let _mf = MfRuntime::start().unwrap();
        let dir = tempdir_in_target();
        assert!(Mp4Writer::create(&dir.join("z1.mp4"), 0, 64, 1_000_000).is_err());
        assert!(Mp4Writer::create(&dir.join("z2.mp4"), 64, 0, 1_000_000).is_err());
        assert!(Mp4Writer::create(&dir.join("ov.mp4"), u32::MAX, 64, 1_000_000).is_err());

        let p = dir.join("stride.mp4");
        let frame = vec![0u8; 64 * 64 * 4];
        let mut w = Mp4Writer::create(&p, 64, 64, 1_000_000).unwrap();
        let err = w.write_frame(&frame, 0, 0, 33_333).unwrap_err();
        assert_eq!(err.code(), E_INVALIDARG);
    }
}
