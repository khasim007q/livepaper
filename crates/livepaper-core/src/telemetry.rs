//! Telemetry recording file format (`.lptl`), shared by the wallpaper and the analyzer.
//!
//! Layout: `b"LPTL"`, `u16 LE` version, then chunks of `[tag u8][len u32 LE][payload]`.
//! Tag 1 = [`Header`] (JSON, first), tag 2 = [`FileEntry`] (JSON), tag 3 = [`Sample`]
//! (93 bytes, little-endian, fields in declaration order).

use serde::{Deserialize, Serialize};
use std::io::{self, BufWriter, Read, Write};

pub const MAGIC: [u8; 4] = *b"LPTL";
pub const VERSION: u16 = 1;
pub const SAMPLE_SIZE: usize = 93;
pub const NO_FILE: u32 = u32::MAX;
pub const FLAG_PAUSED: u8 = 1;
pub const FLAG_CPU_DECODE: u8 = 2;
pub const FLAG_WARP: u8 = 4;

const TAG_HEADER: u8 = 1;
const TAG_FILE: u8 = 2;
const TAG_SAMPLE: u8 = 3;

/// GPU engine families as Windows reports them (`engtype_*`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Engine {
    ThreeD = 0,
    VideoDecode = 1,
    VideoProcessing = 2,
    Copy = 3,
    /// Anything else, including vendor-specific engine names.
    Other = 4,
}
pub const ENGINE_COUNT: usize = 5;

impl Engine {
    pub const ALL: [Engine; ENGINE_COUNT] =
        [Engine::ThreeD, Engine::VideoDecode, Engine::VideoProcessing, Engine::Copy, Engine::Other];
    pub fn name(self) -> &'static str {
        match self {
            Engine::ThreeD => "3D",
            Engine::VideoDecode => "Video Decode",
            Engine::VideoProcessing => "Video Processing",
            Engine::Copy => "Copy",
            Engine::Other => "Other",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RecordMode {
    All,
    Only { monitor_index: u16 },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdapterMeta {
    pub id: i64,
    pub name: String,
    pub warp: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorMeta {
    pub index: u16,
    pub id: String,
    pub number: u32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub adapter: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Header {
    pub version: u16,
    pub interval_ms: u32,
    pub started_unix_ms: u64,
    pub mode: RecordMode,
    pub our_pid: u32,
    pub adapters: Vec<AdapterMeta>,
    pub monitors: Vec<MonitorMeta>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub index: u32,
    pub path: String,
    pub sha256_hex: String,
}

/// One reading for one monitor. `adapter` indexes `Header::adapters`,
/// `monitor` is `MonitorMeta::index`, `file` indexes the file entries.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Sample {
    pub t_ms: u64,
    pub monitor: u16,
    pub adapter: u16,
    pub file: u32,
    pub video_pos_us: i64,
    pub loop_no: u32,
    pub presented: u16,
    pub dropped: u16,
    pub flags: u8,
    pub ours: [f32; ENGINE_COUNT],
    pub dwm: [f32; ENGINE_COUNT],
    pub system_total: f32,
    pub gpu_dedicated_mb: f32,
    pub gpu_shared_mb: f32,
    pub cpu_pct: f32,
    pub working_set_mb: f32,
}

impl Sample {
    fn encode(&self) -> [u8; SAMPLE_SIZE] {
        let mut b = Vec::with_capacity(SAMPLE_SIZE);
        b.extend_from_slice(&self.t_ms.to_le_bytes());
        b.extend_from_slice(&self.monitor.to_le_bytes());
        b.extend_from_slice(&self.adapter.to_le_bytes());
        b.extend_from_slice(&self.file.to_le_bytes());
        b.extend_from_slice(&self.video_pos_us.to_le_bytes());
        b.extend_from_slice(&self.loop_no.to_le_bytes());
        b.extend_from_slice(&self.presented.to_le_bytes());
        b.extend_from_slice(&self.dropped.to_le_bytes());
        b.push(self.flags);
        for v in self.ours.iter().chain(&self.dwm) {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for v in [self.system_total, self.gpu_dedicated_mb, self.gpu_shared_mb, self.cpu_pct, self.working_set_mb] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.try_into().expect("sample layout is SAMPLE_SIZE bytes")
    }

    fn decode(b: &[u8]) -> Sample {
        let mut at = 0usize;
        let mut take = |n: usize| {
            let s = &b[at..at + n];
            at += n;
            s
        };
        let u64_ = |s: &[u8]| u64::from_le_bytes(s.try_into().unwrap());
        let mut s = Sample {
            t_ms: u64_(take(8)),
            monitor: u16::from_le_bytes(take(2).try_into().unwrap()),
            adapter: u16::from_le_bytes(take(2).try_into().unwrap()),
            file: u32::from_le_bytes(take(4).try_into().unwrap()),
            video_pos_us: i64::from_le_bytes(take(8).try_into().unwrap()),
            loop_no: u32::from_le_bytes(take(4).try_into().unwrap()),
            presented: u16::from_le_bytes(take(2).try_into().unwrap()),
            dropped: u16::from_le_bytes(take(2).try_into().unwrap()),
            flags: take(1)[0],
            ..Default::default()
        };
        let mut f = || f32::from_le_bytes(take(4).try_into().unwrap());
        for i in 0..ENGINE_COUNT {
            s.ours[i] = f();
        }
        for i in 0..ENGINE_COUNT {
            s.dwm[i] = f();
        }
        s.system_total = f();
        s.gpu_dedicated_mb = f();
        s.gpu_shared_mb = f();
        s.cpu_pct = f();
        s.working_set_mb = f();
        s
    }
}

pub struct Writer<W: Write> {
    out: BufWriter<W>,
}

impl<W: Write> Writer<W> {
    pub fn new(w: W, header: &Header) -> io::Result<Self> {
        let mut out = BufWriter::new(w);
        out.write_all(&MAGIC)?;
        out.write_all(&VERSION.to_le_bytes())?;
        let mut me = Writer { out };
        me.chunk(TAG_HEADER, &serde_json::to_vec(header).map_err(io::Error::other)?)?;
        Ok(me)
    }

    fn chunk(&mut self, tag: u8, payload: &[u8]) -> io::Result<()> {
        self.out.write_all(&[tag])?;
        self.out.write_all(&(payload.len() as u32).to_le_bytes())?;
        self.out.write_all(payload)
    }

    pub fn add_file(&mut self, f: &FileEntry) -> io::Result<()> {
        self.chunk(TAG_FILE, &serde_json::to_vec(f).map_err(io::Error::other)?)
    }

    pub fn add_sample(&mut self, s: &Sample) -> io::Result<()> {
        self.chunk(TAG_SAMPLE, &s.encode())
    }

    pub fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Recording {
    pub header: Header,
    pub files: Vec<FileEntry>,
    pub samples: Vec<Sample>,
    /// The file ended mid-chunk (e.g. the process was killed while recording).
    pub truncated: bool,
}

impl Recording {
    pub fn monitor(&self, index: u16) -> Option<&MonitorMeta> {
        self.header.monitors.iter().find(|m| m.index == index)
    }
    pub fn file(&self, index: u32) -> Option<&FileEntry> {
        self.files.iter().find(|f| f.index == index)
    }
}

#[derive(Debug)]
pub enum FormatError {
    Io(io::Error),
    BadMagic,
    UnsupportedVersion(u16),
    MissingHeader,
    BadChunk(String),
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FormatError::Io(e) => write!(f, "read error: {e}"),
            FormatError::BadMagic => write!(f, "not a Livepaper recording"),
            FormatError::UnsupportedVersion(v) => write!(f, "unsupported recording version {v}"),
            FormatError::MissingHeader => write!(f, "recording has no header"),
            FormatError::BadChunk(m) => write!(f, "corrupt recording: {m}"),
        }
    }
}
impl std::error::Error for FormatError {}

/// Reads a whole recording. A partial final chunk is tolerated.
pub fn read(mut r: impl Read) -> Result<Recording, FormatError> {
    let mut data = Vec::new();
    r.read_to_end(&mut data).map_err(FormatError::Io)?;
    if data.len() < 6 || data[..4] != MAGIC {
        return Err(FormatError::BadMagic);
    }
    let version = u16::from_le_bytes([data[4], data[5]]);
    if version != VERSION {
        return Err(FormatError::UnsupportedVersion(version));
    }
    let mut at = 6usize;
    let mut header: Option<Header> = None;
    let mut files = Vec::new();
    let mut samples = Vec::new();
    let mut truncated = false;
    while at < data.len() {
        if data.len() - at < 5 {
            truncated = true;
            break;
        }
        let tag = data[at];
        let len = u32::from_le_bytes(data[at + 1..at + 5].try_into().unwrap()) as usize;
        let start = at + 5;
        if data.len() - start < len {
            truncated = true;
            break;
        }
        let payload = &data[start..start + len];
        at = start + len;
        match tag {
            TAG_HEADER => {
                header = Some(serde_json::from_slice(payload).map_err(|e| FormatError::BadChunk(e.to_string()))?)
            }
            TAG_FILE => files.push(serde_json::from_slice(payload).map_err(|e| FormatError::BadChunk(e.to_string()))?),
            TAG_SAMPLE if len == SAMPLE_SIZE => samples.push(Sample::decode(payload)),
            TAG_SAMPLE => return Err(FormatError::BadChunk(format!("sample of {len} bytes"))),
            _ => {} // unknown chunk: skip, for forward compatibility
        }
    }
    let header = header.ok_or(FormatError::MissingHeader)?;
    Ok(Recording { header, files, samples, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> Header {
        Header {
            version: VERSION,
            interval_ms: 100,
            started_unix_ms: 1_764_700_000_000,
            mode: RecordMode::Only { monitor_index: 1 },
            our_pid: 4242,
            adapters: vec![AdapterMeta { id: 0xD1F3, name: "GPU".into(), warp: false }],
            monitors: vec![
                MonitorMeta { index: 0, id: "A".into(), number: 1, width: 2560, height: 1440, refresh_hz: 200, adapter: 0xD1F3 },
                MonitorMeta { index: 1, id: "B".into(), number: 2, width: 1920, height: 1080, refresh_hz: 60, adapter: 0xD1F3 },
            ],
        }
    }

    fn sample(t: u64) -> Sample {
        Sample {
            t_ms: t,
            monitor: 1,
            adapter: 0,
            file: 0,
            video_pos_us: (t as i64) * 1000 - 5,
            loop_no: 2,
            presented: 3,
            dropped: 1,
            flags: FLAG_CPU_DECODE,
            ours: [1.0, 2.0, 3.0, 4.0, 5.0],
            dwm: [0.5, 0.0, 0.0, 0.25, 0.0],
            system_total: 47.5,
            gpu_dedicated_mb: 120.0,
            gpu_shared_mb: 8.0,
            cpu_pct: 0.4,
            working_set_mb: 31.5,
        }
    }

    fn write_three() -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut w = Writer::new(&mut buf, &header()).unwrap();
            w.add_file(&FileEntry { index: 0, path: r"C:\v\a.mp4".into(), sha256_hex: "ab".into() }).unwrap();
            for t in [0, 100, 200] {
                w.add_sample(&sample(t)).unwrap();
            }
            w.flush().unwrap();
        }
        buf
    }

    #[test]
    fn roundtrip() {
        let rec = read(&write_three()[..]).unwrap();
        assert_eq!(rec.header, header());
        assert_eq!(rec.files.len(), 1);
        assert_eq!(rec.files[0].path, r"C:\v\a.mp4");
        assert_eq!(rec.samples, vec![sample(0), sample(100), sample(200)]);
        assert!(!rec.truncated);
    }

    #[test]
    fn sample_is_93_bytes() {
        assert_eq!(SAMPLE_SIZE, 93);
        let buf = write_three();
        // The last chunk is a sample: tag 3, then its length.
        let start = buf.len() - SAMPLE_SIZE - 5;
        assert_eq!(buf[start], 3);
        assert_eq!(u32::from_le_bytes(buf[start + 1..start + 5].try_into().unwrap()), 93);
    }

    #[test]
    fn truncated_tail_is_tolerated() {
        let buf = write_three();
        let rec = read(&buf[..buf.len() - 10]).unwrap();
        assert!(rec.truncated);
        assert_eq!(rec.samples.len(), 2);
    }

    #[test]
    fn bad_magic_errors() {
        assert!(read(&b"NOPE\x01\x00"[..]).is_err());
    }

    #[test]
    fn missing_header_errors() {
        assert!(read(&b"LPTL\x01\x00"[..]).is_err());
    }
}
