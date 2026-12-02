//! `livepaper-analyze`: turns Livepaper telemetry recordings into HTML reports.
//!
//! ```text
//! livepaper-analyze report <recording.lptl> [--out report.html]
//! livepaper-analyze compare <before.lptl> <after.lptl> [--out compare.html] [--pair N=M]...
//! ```

use livepaper_analyze::causes::{attribute, file_suggestions, suggestion};
use livepaper_analyze::compare::{mixed_groups, pair_monitors, summarize};
use livepaper_analyze::fold::{Bin, dwm_baseline, fold, group_samples};
use livepaper_analyze::html::*;
use livepaper_analyze::profile::VideoProfile;
use livepaper_analyze::spikes::find_spikes;
use livepaper_core::telemetry::{Recording, Sample, read};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const BIN_US: i64 = 250_000;

const USAGE: &str = "usage:
  livepaper-analyze report <recording.lptl> [--out report.html]
  livepaper-analyze compare <before.lptl> <after.lptl> [--out compare.html] [--pair N=M]...

  --pair N=M   compare monitor N of the first recording with monitor M of the second
               (monitor numbers as shown in the tray menu)";

fn usage(msg: &str) -> ExitCode {
    eprintln!("{msg}\n\n{USAGE}");
    ExitCode::from(2)
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut positional = Vec::new();
    let mut out: Option<PathBuf> = None;
    let mut pairs: Vec<(u32, u32)> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => {
                i += 1;
                let Some(v) = args.get(i) else { return usage("--out needs a file name") };
                out = Some(PathBuf::from(v));
            }
            "--pair" => {
                i += 1;
                let parsed = args.get(i).and_then(|v| v.split_once('=')).and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?)));
                let Some(p) = parsed else { return usage("--pair needs N=M, e.g. --pair 1=2") };
                pairs.push(p);
            }
            "-h" | "--help" => {
                println!("{USAGE}");
                return ExitCode::SUCCESS;
            }
            a if a.starts_with("--") => return usage(&format!("unknown option {a}")),
            a => positional.push(PathBuf::from(a)),
        }
        i += 1;
    }
    let result = match positional.first().and_then(|p| p.to_str()) {
        Some("report") if positional.len() == 2 => {
            let rec = &positional[1];
            report(rec, &out.unwrap_or_else(|| rec.with_extension("html")))
        }
        Some("compare") if positional.len() == 3 => {
            let (a, b) = (&positional[1], &positional[2]);
            compare(a, b, &out.unwrap_or_else(|| b.with_extension("compare.html")), &pairs)
        }
        Some("report") | Some("compare") => return usage("wrong number of arguments"),
        _ => return usage("expected a command: report or compare"),
    };
    match result {
        Ok(path) => {
            println!("Wrote {}", path.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(1)
        }
    }
}

fn load(path: &Path) -> Result<Recording, String> {
    let f = std::fs::File::open(path).map_err(|e| format!("can't open {}: {e}", path.display()))?;
    read(std::io::BufReader::new(f)).map_err(|e| format!("{}: {e}", path.display()))
}

/// The video's profile, when its file still exists and can be read.
fn profile_of(path: &str) -> Option<VideoProfile> {
    #[cfg(windows)]
    {
        if !Path::new(path).exists() {
            return None;
        }
        livepaper_analyze::profile::profile(Path::new(path)).ok()
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        None
    }
}

fn hardware_decoders() -> Vec<String> {
    #[cfg(windows)]
    {
        livepaper_analyze::profile::hardware_decoders()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Clip length: from the file if we have it, else from the furthest position seen.
fn duration_of(profile: Option<&VideoProfile>, samples: &[Sample]) -> i64 {
    profile.map(|p| p.duration_us).filter(|d| *d > 0).unwrap_or_else(|| samples.iter().map(|s| s.video_pos_us).max().unwrap_or(0) + 33_334)
}

fn monitor_number(rec: &Recording, index: u16) -> u32 {
    rec.monitor(index).map(|m| m.number).unwrap_or(index as u32 + 1)
}

fn file_label(rec: &Recording, file: u32) -> String {
    rec.file(file).map(|f| Path::new(&f.path).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| f.path.clone())).unwrap_or_else(|| format!("file {file}"))
}

fn report(path: &Path, out: &Path) -> Result<PathBuf, String> {
    let rec = load(path)?;
    #[cfg(windows)]
    let _mf = livepaper_core::media::MfRuntime::start().map_err(|e| e.to_string())?;
    let mut notes = Vec::new();
    if rec.truncated {
        notes.push(NOTE_TRUNCATED.to_string());
    }
    let baseline = dwm_baseline(&rec);
    if baseline.is_none() {
        notes.push(NOTE_NO_BASELINE.to_string());
    }
    let mixed = mixed_groups(&rec);
    let hw = hardware_decoders();
    let mut groups = Vec::new();
    for ((monitor, file), samples) in group_samples(&rec) {
        let file_path = rec.file(file).map(|f| f.path.clone()).unwrap_or_default();
        let profile = profile_of(&file_path);
        let mut gnotes = Vec::new();
        if profile.is_none() {
            gnotes.push(NOTE_NO_VIDEO.to_string());
        }
        let duration_us = duration_of(profile.as_ref(), &samples);
        let bins: Vec<Bin> = fold(&samples, duration_us, BIN_US, baseline);
        let is_mixed = mixed.contains(&(monitor, file));
        let segments = find_spikes(&bins)
            .into_iter()
            .map(|segment| {
                let causes = attribute(&segment, &bins, BIN_US, profile.as_ref(), is_mixed);
                let suggestions = causes.iter().map(|c| suggestion(*c).to_string()).collect();
                SegmentRow { segment, causes, suggestions }
            })
            .collect();
        let size = rec.monitor(monitor).map(|m| (m.width, m.height)).unwrap_or((0, 0));
        let file_suggestions = profile.as_ref().map(|p| file_suggestions(p, &bins, size, &hw)).unwrap_or_default();
        groups.push(GroupReport {
            label: format!("Monitor {} — {}", monitor_number(&rec, monitor), file_label(&rec, file)),
            bins,
            bin_us: BIN_US,
            duration_us,
            segments,
            profile,
            summary: summarize(&rec, monitor, baseline),
            file_suggestions,
            mixed: is_mixed,
            notes: gnotes,
        });
    }
    let html = render_report(&ReportModel { header: rec.header.clone(), groups, notes });
    std::fs::write(out, html).map_err(|e| format!("can't write {}: {e}", out.display()))?;
    Ok(out.to_path_buf())
}

/// The file a monitor played most during a recording, with its samples.
fn main_group(rec: &Recording, monitor: u16) -> Option<(u32, Vec<Sample>)> {
    group_samples(rec).into_iter().filter(|((m, _), _)| *m == monitor).max_by_key(|(_, v)| v.len()).map(|((_, f), v)| (f, v))
}

fn compare(a: &Path, b: &Path, out: &Path, overrides: &[(u32, u32)]) -> Result<PathBuf, String> {
    let (ra, rb) = (load(a)?, load(b)?);
    #[cfg(windows)]
    let _mf = livepaper_core::media::MfRuntime::start().map_err(|e| e.to_string())?;
    let mut notes = Vec::new();
    for (r, which) in [(&ra, "before"), (&rb, "after")] {
        if r.truncated {
            notes.push(format!("The {which} recording ends abruptly; the samples up to that point are used."));
        }
    }
    let (base_a, base_b) = (dwm_baseline(&ra), dwm_baseline(&rb));
    if base_a.is_none() || base_b.is_none() {
        notes.push(NOTE_NO_BASELINE.to_string());
    }
    let mut pairs = Vec::new();
    for (ia, ib) in pair_monitors(&ra.header, &rb.header, overrides) {
        let (Some((fa, sa)), Some((fb, sb))) = (main_group(&ra, ia), main_group(&rb, ib)) else { continue };
        let pa = ra.file(fa).and_then(|f| profile_of(&f.path));
        let pb = rb.file(fb).and_then(|f| profile_of(&f.path));
        let (da, db) = (duration_of(pa.as_ref(), &sa), duration_of(pb.as_ref(), &sb));
        let (na, nb) = (monitor_number(&ra, ia), monitor_number(&rb, ib));
        let label = if na == nb { format!("Monitor {na}") } else { format!("Monitor {na} → Monitor {nb}") };
        pairs.push(ComparePair {
            label: format!("{label}: {} → {}", file_label(&ra, fa), file_label(&rb, fb)),
            before: summarize(&ra, ia, base_a),
            after: summarize(&rb, ib, base_b),
            before_bins: fold(&sa, da, BIN_US, base_a),
            after_bins: fold(&sb, db, BIN_US, base_b),
            before_duration_us: da,
            after_duration_us: db,
            bin_us: BIN_US,
        });
    }
    let html = render_compare(&CompareModel { before: ra.header.clone(), after: rb.header.clone(), pairs, notes });
    std::fs::write(out, html).map_err(|e| format!("can't write {}: {e}", out.display()))?;
    Ok(out.to_path_buf())
}
