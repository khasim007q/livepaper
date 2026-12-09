//! Media Foundation helpers shared by the wallpaper and the analyzer (Windows only).

pub mod mp4_writer;

pub use mp4_writer::Mp4Writer;

use std::io::{self, Read};
use std::path::Path;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Security::Cryptography::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{HSTRING, PCWSTR};

/// Keeps COM and Media Foundation started on the current thread while alive.
///
/// If the thread already joined a single-threaded apartment (the UI thread does,
/// for the file dialog), that apartment is kept and only MF is started.
pub struct MfRuntime {
    com_owned: bool,
}

impl MfRuntime {
    pub fn start() -> windows::core::Result<MfRuntime> {
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let com_owned = if hr == RPC_E_CHANGED_MODE {
            false
        } else {
            hr.ok()?;
            true
        };
        if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_FULL) } {
            if com_owned {
                unsafe { CoUninitialize() };
            }
            return Err(e);
        }
        Ok(MfRuntime { com_owned })
    }
}

impl Drop for MfRuntime {
    fn drop(&mut self) {
        unsafe {
            let _ = MFShutdown();
            if self.com_owned {
                CoUninitialize();
            }
        }
    }
}

pub(crate) fn wide(path: &Path) -> HSTRING {
    HSTRING::from(path.as_os_str())
}

/// A file's duration as Media Foundation reports it, in microseconds.
/// Requires an [`MfRuntime`] on this thread.
pub fn duration_us(path: &Path) -> windows::core::Result<i64> {
    let url = wide(path);
    let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), None)? };
    let pv = unsafe { reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)? };
    let hns = unsafe { pv.Anonymous.Anonymous.Anonymous.uhVal };
    Ok((hns / 10) as i64)
}

struct Bcrypt<T: Copy>(T, fn(T));
impl<T: Copy> Drop for Bcrypt<T> {
    fn drop(&mut self) {
        (self.1)(self.0)
    }
}

/// SHA-256 of a file's contents as lowercase hex, streamed in 1 MiB chunks.
pub fn sha256_file(path: &Path) -> io::Result<String> {
    sha256_reader(std::fs::File::open(path)?)
}

/// SHA-256 of `data` as lowercase hex.
pub fn sha256_hex(data: &[u8]) -> String {
    sha256_reader(data).expect("Windows' SHA-256 provider failed")
}

fn sha256_reader(mut file: impl Read) -> io::Result<String> {
    let fail = |s: windows::Win32::Foundation::NTSTATUS| -> io::Result<()> {
        if s.is_ok() { Ok(()) } else { Err(io::Error::other(format!("bcrypt failed: {:#x}", s.0))) }
    };
    let mut alg = BCRYPT_ALG_HANDLE::default();
    fail(unsafe { BCryptOpenAlgorithmProvider(&mut alg, BCRYPT_SHA256_ALGORITHM, None, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0)) })?;
    let _alg = Bcrypt(alg, |a| unsafe {
        let _ = BCryptCloseAlgorithmProvider(a, 0);
    });
    let mut hash = BCRYPT_HASH_HANDLE::default();
    fail(unsafe { BCryptCreateHash(alg, &mut hash, None, None, 0) })?;
    let _hash = Bcrypt(hash, |h| unsafe {
        let _ = BCryptDestroyHash(h);
    });
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        fail(unsafe { BCryptHashData(hash, &buf[..n], 0) })?;
    }
    let mut out = [0u8; 32];
    fail(unsafe { BCryptFinishHash(hash, &mut out, 0) })?;
    Ok(out.iter().map(|b| format!("{b:02x}")).collect())
}

/// Fixture generators for tests in this and other crates.
#[doc(hidden)]
pub mod testutil {
    use super::Mp4Writer;
    use std::path::Path;

    /// Writes `frames` solid-color frames; the color cycles red, green, blue every 10 frames.
    pub fn make_test_video(path: &Path, w: u32, h: u32, frames: u32, fps: u32) -> windows::core::Result<()> {
        let mut wr = Mp4Writer::create(path, w, h, 2_000_000)?;
        let dur = 1_000_000 / fps as i64;
        let mut buf = vec![0u8; (w * h * 4) as usize];
        for i in 0..frames {
            let (r, g, b) = match (i / 10) % 3 {
                0 => (255u8, 0u8, 0u8),
                1 => (0, 255, 0),
                _ => (0, 0, 255),
            };
            for px in buf.chunks_exact_mut(4) {
                px.copy_from_slice(&[b, g, r, 255]);
            }
            wr.write_frame(&buf, w * 4, i as i64 * 1_000_000 / fps as i64, dur)?;
        }
        wr.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::tempdir_in_target;

    #[test]
    fn sha256_known_value() {
        let p = tempdir_in_target().join("abc.txt");
        std::fs::write(&p, b"abc").unwrap();
        assert_eq!(
            sha256_file(&p).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn sha256_hex_of_bytes() {
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    #[test]
    fn sha256_larger_than_one_chunk() {
        let p = tempdir_in_target().join("big.bin");
        std::fs::write(&p, vec![0u8; 3 * 1024 * 1024 + 7]).unwrap();
        assert_eq!(sha256_file(&p).unwrap().len(), 64);
    }

    #[test]
    fn runtime_starts_twice_on_one_thread() {
        let a = MfRuntime::start().unwrap();
        let b = MfRuntime::start().unwrap();
        drop(b);
        drop(a);
    }
}
