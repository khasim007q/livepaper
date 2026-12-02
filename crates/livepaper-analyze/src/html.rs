//! Self-contained HTML reports: inline CSS, inline SVG, a little inline JS for
//! hover readouts, and nothing fetched from the network.

use crate::causes::Cause;
use crate::compare::Summary;
use crate::fold::{Bin, value};
use crate::profile::VideoProfile;
use crate::spikes::Segment;
use livepaper_core::telemetry::{ENGINE_COUNT, Engine, Header, RecordMode};
use std::fmt::Write;

pub const NOTE_NO_VIDEO: &str = "Video file not found; profile-based causes unavailable.";
pub const NOTE_NO_BASELINE: &str = "No idle baseline; dwm shown in full.";
pub const NOTE_MIXED: &str = "Mixed — not attributable";
pub const NOTE_TRUNCATED: &str = "The recording ends abruptly (the app may have been closed while recording); the samples up to that point are shown.";

pub struct SegmentRow {
    pub segment: Segment,
    pub causes: Vec<Cause>,
    pub suggestions: Vec<String>,
}

/// One (monitor, file) pair of a recording.
pub struct GroupReport {
    pub label: String,
    pub bins: Vec<Bin>,
    pub bin_us: i64,
    pub duration_us: i64,
    pub segments: Vec<SegmentRow>,
    pub profile: Option<VideoProfile>,
    pub summary: Summary,
    pub file_suggestions: Vec<String>,
    pub mixed: bool,
    pub notes: Vec<String>,
}

pub struct ReportModel {
    pub header: Header,
    pub groups: Vec<GroupReport>,
    pub notes: Vec<String>,
}

pub struct ComparePair {
    pub label: String,
    pub before: Summary,
    pub after: Summary,
    pub before_bins: Vec<Bin>,
    pub after_bins: Vec<Bin>,
    pub before_duration_us: i64,
    pub after_duration_us: i64,
    pub bin_us: i64,
}

pub struct CompareModel {
    pub before: Header,
    pub after: Header,
    pub pairs: Vec<ComparePair>,
    pub notes: Vec<String>,
}

pub fn escape(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&#39;"),
            c => o.push(c),
        }
    }
    o
}

// ---------------------------------------------------------------- page shell

/// Engine colors: categorical slots 1–5 of the validated palette, in fixed order.
const STYLE: &str = r#"
.viz-root{color-scheme:light;--surface-1:#ffffff;--surface-2:#f6f6f6;--text-primary:#191919;--text-secondary:#666666;--grid:#e8e8e8;--axis:#bdbdbd;--shade:#efefef;
--series-1:#257de0;--series-2:#f47230;--series-3:#00b894;--series-4:#f2a600;--series-5:#ee7fac}
@media (prefers-color-scheme:dark){:root:where(:not([data-theme="light"])) .viz-root{color-scheme:dark;--surface-1:#191919;--surface-2:#222222;--text-primary:#efefef;--text-secondary:#9c9c9c;--grid:#2e2e2e;--axis:#555555;--shade:#2a2a2a;
--series-1:#338ced;--series-2:#e76624;--series-3:#00a888;--series-4:#d28e05;--series-5:#e24d8b}}
:root[data-theme="dark"] .viz-root{color-scheme:dark;--surface-1:#191919;--surface-2:#222222;--text-primary:#efefef;--text-secondary:#9c9c9c;--grid:#2e2e2e;--axis:#555555;--shade:#2a2a2a;
--series-1:#338ced;--series-2:#e76624;--series-3:#00a888;--series-4:#d28e05;--series-5:#e24d8b}
body{margin:0}
.viz-root{background:var(--surface-1);color:var(--text-primary);font:14px/1.45 "Segoe UI",system-ui,sans-serif;padding:24px 32px;min-height:100vh;box-sizing:border-box}
h1{font-size:22px;margin:0 0 4px}h2{font-size:18px;margin:32px 0 8px}h3{font-size:14px;margin:20px 0 6px;color:var(--text-secondary);font-weight:600}
.meta,.muted{color:var(--text-secondary)}
.cards{display:flex;flex-wrap:wrap;gap:12px;margin:12px 0}
.card{background:var(--surface-2);border-radius:8px;padding:10px 14px;min-width:120px}
.card b{display:block;font-size:20px;font-variant-numeric:tabular-nums}
.card span{color:var(--text-secondary);font-size:12px}
table{border-collapse:collapse;margin:8px 0;font-variant-numeric:tabular-nums}
th,td{text-align:left;padding:6px 12px 6px 0;border-bottom:1px solid var(--grid);vertical-align:top}
th{color:var(--text-secondary);font-weight:600;font-size:12px}
td.num,th.num{text-align:right}
.chart{position:relative;max-width:980px}
.chart svg{display:block;width:100%;height:auto;overflow:visible}
.tip{position:absolute;pointer-events:none;background:var(--surface-1);border:1px solid var(--axis);border-radius:6px;padding:6px 8px;font-size:12px;display:none;white-space:nowrap;box-shadow:0 2px 8px rgba(0,0,0,.15)}
.tip i{display:inline-block;width:10px;height:2px;vertical-align:middle;margin-right:6px}
.legend{display:flex;flex-wrap:wrap;gap:14px;font-size:12px;color:var(--text-secondary);margin:4px 0}
.legend i{display:inline-block;width:14px;height:2px;vertical-align:middle;margin-right:6px}
.badge{display:inline-block;font-size:12px;border:1px solid var(--axis);border-radius:10px;padding:0 8px;margin-left:8px;color:var(--text-secondary)}
ul.notes li{color:var(--text-secondary)}
"#;

/// Hover readout for every `.chart`: a crosshair and the values at that position.
const SCRIPT: &str = r#"
document.querySelectorAll('.chart[data-x]').forEach(function(c){
 var svg=c.querySelector('svg'),tip=c.querySelector('.tip'),cross=c.querySelector('.cross');
 var xs=JSON.parse(c.dataset.x),ser=JSON.parse(c.dataset.series),L=+c.dataset.l,R=+c.dataset.r,W=+c.dataset.w,xmax=+c.dataset.xmax,unit=c.dataset.unit;
 function hide(){tip.style.display='none';cross.setAttribute('visibility','hidden')}
 svg.addEventListener('mouseleave',hide);
 svg.addEventListener('mousemove',function(e){
  var r=svg.getBoundingClientRect(),sx=(e.clientX-r.left)*W/r.width;
  if(sx<L||sx>W-R||!xs.length){hide();return}
  var xv=(sx-L)/(W-L-R)*xmax,best=0;
  for(var i=1;i<xs.length;i++){if(Math.abs(xs[i]-xv)<Math.abs(xs[best]-xv))best=i}
  var px=L+xs[best]/xmax*(W-L-R);
  cross.setAttribute('x1',px);cross.setAttribute('x2',px);cross.setAttribute('visibility','visible');
  var h='<b>'+(unit==='%'?xs[best].toFixed(1)+' %':xs[best].toFixed(2)+' s')+'</b>';
  ser.forEach(function(s){h+='<br><i style="background:'+s.color+'"></i>'+s.name+': '+s.values[best].toFixed(1)+' %'});
  tip.innerHTML=h;tip.style.display='block';
  var left=(px/W)*r.width+12;if(left+tip.offsetWidth>r.width)left-=tip.offsetWidth+24;
  tip.style.left=left+'px';tip.style.top='8px';
 });
});
"#;

fn page(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>{}</title><style>{STYLE}</style></head>\n<body><div class=\"viz-root\">{body}</div><script>{SCRIPT}</script></body></html>\n",
        escape(title)
    )
}

// ---------------------------------------------------------------- charts

struct Series {
    name: String,
    color: &'static str,
    /// (x, y) points.
    points: Vec<(f64, f64)>,
    /// (x, low, high) band, drawn under the line.
    band: Vec<(f64, f64, f64)>,
}

const W: f64 = 980.0;
const L: f64 = 48.0;
const R: f64 = 130.0;
const TOP: f64 = 12.0;
const BOTTOM: f64 = 28.0;

fn engine_color(e: Engine) -> &'static str {
    match e {
        Engine::ThreeD => "var(--series-1)",
        Engine::VideoDecode => "var(--series-2)",
        Engine::VideoProcessing => "var(--series-3)",
        Engine::Copy => "var(--series-4)",
        Engine::Other => "var(--series-5)",
    }
}

fn nice_max(v: f64) -> f64 {
    for m in [1.0, 2.0, 5.0, 10.0, 20.0, 25.0, 50.0, 100.0] {
        if v <= m {
            return m;
        }
    }
    v.ceil()
}

fn nice_step(max: f64) -> f64 {
    let raw = max / 8.0;
    let mag = 10f64.powf(raw.log10().floor());
    [1.0, 2.0, 5.0, 10.0].iter().map(|m| m * mag).find(|s| *s >= raw).unwrap_or(mag * 10.0)
}

/// A line chart with one y axis (GPU %), optional shaded x ranges (spikes),
/// direct end labels and a hover layer.
fn line_chart(series: &[Series], x_max: f64, unit: &str, shades: &[(f64, f64)], height: f64) -> String {
    let y_top = series.iter().flat_map(|s| s.points.iter().map(|p| p.1).chain(s.band.iter().map(|b| b.2))).fold(0.0, f64::max);
    let y_max = nice_max((y_top * 1.1).max(1.0));
    let pw = W - L - R;
    let ph = height - TOP - BOTTOM;
    let x = |v: f64| L + if x_max > 0.0 { v / x_max * pw } else { 0.0 };
    let y = |v: f64| TOP + ph - (v / y_max).clamp(0.0, 1.0) * ph;
    let mut s = String::new();
    let _ = write!(s, "<svg viewBox=\"0 0 {W} {height}\" role=\"img\" aria-label=\"GPU use over the video timeline\">");
    for (a, b) in shades {
        let _ = write!(s, "<rect x=\"{:.1}\" y=\"{TOP}\" width=\"{:.1}\" height=\"{ph:.1}\" fill=\"var(--shade)\"/>", x(*a), (x(*b) - x(*a)).max(1.0));
    }
    // Recessive grid and axis labels.
    // Round tick steps: 5 divisions for 5/10/25/50, else 4 (1→0.25, 2→0.5, 20→5, 100→25).
    let divisions = if [5.0, 10.0, 25.0, 50.0].contains(&y_max) { 5 } else { 4 };
    for i in 0..=divisions {
        let v = y_max * i as f64 / divisions as f64;
        let _ = write!(
            s,
            "<line x1=\"{L}\" x2=\"{:.1}\" y1=\"{yy:.1}\" y2=\"{yy:.1}\" stroke=\"var(--grid)\" stroke-width=\"1\"/><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"11\" text-anchor=\"end\" fill=\"var(--text-secondary)\">{} %</text>",
            W - R,
            L - 6.0,
            y(v) + 4.0,
            format!("{v:.2}").trim_end_matches('0').trim_end_matches('.').to_string(),
            yy = y(v)
        );
    }
    let step = nice_step(x_max.max(0.001));
    let mut t = 0.0;
    while t <= x_max + 1e-9 {
        let label = if unit == "%" { format!("{t:.0} %") } else if step < 1.0 { format!("{t:.1} s") } else { format!("{t:.0} s") };
        let _ = write!(s, "<text x=\"{:.1}\" y=\"{:.1}\" font-size=\"11\" text-anchor=\"middle\" fill=\"var(--text-secondary)\">{label}</text>", x(t), height - 8.0);
        t += step;
    }
    let _ = write!(s, "<line x1=\"{L}\" x2=\"{:.1}\" y1=\"{:.1}\" y2=\"{:.1}\" stroke=\"var(--axis)\" stroke-width=\"1\"/>", W - R, y(0.0), y(0.0));
    for se in series {
        if !se.band.is_empty() {
            let mut pts: Vec<String> = se.band.iter().map(|(bx, _, hi)| format!("{:.1},{:.1}", x(*bx), y(*hi))).collect();
            pts.extend(se.band.iter().rev().map(|(bx, lo, _)| format!("{:.1},{:.1}", x(*bx), y(*lo))));
            let _ = write!(s, "<polygon points=\"{}\" fill=\"{}\" fill-opacity=\"0.16\" stroke=\"none\"/>", pts.join(" "), se.color);
        }
        let pts: Vec<String> = se.points.iter().map(|(px, py)| format!("{:.1},{:.1}", x(*px), y(*py))).collect();
        let _ = write!(s, "<polyline points=\"{}\" fill=\"none\" stroke=\"{}\" stroke-width=\"2\" stroke-linejoin=\"round\" stroke-linecap=\"round\"/>", pts.join(" "), se.color);
    }
    // Direct end labels, nudged apart so they don't collide.
    let mut ends: Vec<(f64, &Series)> = series.iter().filter_map(|se| se.points.last().map(|p| (y(p.1), se))).collect();
    ends.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut last = f64::MIN;
    for (ey, se) in ends {
        let ly = ey.max(last + 13.0);
        last = ly;
        let _ = write!(
            s,
            "<line x1=\"{:.1}\" x2=\"{:.1}\" y1=\"{ly:.1}\" y2=\"{ly:.1}\" stroke=\"{}\" stroke-width=\"2\"/><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"11\" fill=\"var(--text-primary)\">{}</text>",
            W - R + 6.0,
            W - R + 16.0,
            se.color,
            W - R + 20.0,
            ly + 4.0,
            escape(&se.name)
        );
    }
    let _ = write!(s, "<line class=\"cross\" x1=\"0\" x2=\"0\" y1=\"{TOP}\" y2=\"{:.1}\" stroke=\"var(--text-secondary)\" stroke-width=\"1\" visibility=\"hidden\"/></svg>", TOP + ph);

    let xs: Vec<String> = series.first().map(|se| se.points.iter().map(|p| format!("{:.4}", p.0)).collect()).unwrap_or_default();
    let ser_json: Vec<String> = series
        .iter()
        .map(|se| format!("{{\"name\":\"{}\",\"color\":\"{}\",\"values\":[{}]}}", se.name, se.color, se.points.iter().map(|p| format!("{:.2}", p.1)).collect::<Vec<_>>().join(",")))
        .collect();
    let legend: String = series.iter().map(|se| format!("<span><i style=\"background:{}\"></i>{}</span>", se.color, escape(&se.name))).collect();
    format!(
        "<div class=\"legend\">{legend}</div><div class=\"chart\" data-x=\"[{}]\" data-series=\"{}\" data-l=\"{L}\" data-r=\"{R}\" data-w=\"{W}\" data-xmax=\"{x_max}\" data-unit=\"{unit}\">{s}<div class=\"tip\"></div></div>",
        xs.join(","),
        escape(&format!("[{}]", ser_json.join(",")))
    )
}

/// The engines worth drawing: those that reach at least 0.1 %.
fn active_engines(bins: &[Bin]) -> Vec<Engine> {
    let v: Vec<Engine> = Engine::ALL.into_iter().filter(|e| bins.iter().any(|b| value(b, *e) >= 0.1 || b.p95[*e as usize] >= 0.1)).collect();
    if v.is_empty() { vec![Engine::ThreeD] } else { v }
}

fn engine_series(bins: &[Bin], bin_us: i64) -> Vec<Series> {
    active_engines(bins)
        .into_iter()
        .map(|e| {
            let i = e as usize;
            let cx = |b: &Bin| (b.start_us + bin_us / 2) as f64 / 1e6;
            Series {
                name: e.name().to_string(),
                color: engine_color(e),
                points: bins.iter().map(|b| (cx(b), value(b, e) as f64)).collect(),
                band: bins.iter().map(|b| (cx(b), value(b, e) as f64, (b.p95[i] + b.dwm_attr[i]).max(value(b, e)) as f64)).collect(),
            }
        })
        .collect()
}

/// Compressed frame sizes as bars, keyframe ticks above, scene changes below.
fn frames_chart(p: &VideoProfile, duration_us: i64) -> String {
    let h = 120.0;
    let (top, bottom) = (16.0, 30.0);
    let pw = W - L - R;
    let ph = h - top - bottom;
    let dur = duration_us.max(1) as f64;
    let buckets = 300usize;
    let mut maxes = vec![0u32; buckets];
    for f in &p.frames {
        let i = ((f.pts_us.max(0) as f64 / dur) * buckets as f64) as usize;
        let i = i.min(buckets - 1);
        maxes[i] = maxes[i].max(f.bytes);
    }
    let peak = maxes.iter().copied().max().unwrap_or(1).max(1) as f64;
    let bw = pw / buckets as f64;
    let mut s = format!("<svg viewBox=\"0 0 {W} {h}\" role=\"img\" aria-label=\"Compressed frame sizes, keyframes and scene changes\">");
    for (i, m) in maxes.iter().enumerate().filter(|(_, m)| **m > 0) {
        let bh = (*m as f64 / peak) * ph;
        let _ = write!(s, "<rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.2}\" height=\"{bh:.1}\" fill=\"var(--series-1)\" fill-opacity=\"0.55\"/>", L + i as f64 * bw, top + ph - bh, (bw - 0.6).max(0.4));
    }
    for f in p.frames.iter().filter(|f| f.keyframe) {
        let fx = L + f.pts_us.max(0) as f64 / dur * pw;
        let _ = write!(s, "<line x1=\"{fx:.1}\" x2=\"{fx:.1}\" y1=\"2\" y2=\"{:.1}\" stroke=\"var(--text-primary)\" stroke-width=\"2\"/>", top - 4.0);
    }
    for (t, sc) in p.scene.iter().filter(|(_, sc)| *sc >= 0.25) {
        let fx = L + (*t).max(0) as f64 / dur * pw;
        let _ = write!(s, "<path d=\"M{:.1},{:.1} l4,7 h-8 z\" fill=\"var(--text-secondary)\"><title>scene change {:.2}</title></path>", fx, top + ph + 2.0, sc);
    }
    let _ = write!(
        s,
        "<line x1=\"{L}\" x2=\"{:.1}\" y1=\"{:.1}\" y2=\"{:.1}\" stroke=\"var(--axis)\"/><text x=\"{:.1}\" y=\"{:.1}\" font-size=\"11\" text-anchor=\"end\" fill=\"var(--text-secondary)\">{:.0} KB</text></svg>",
        W - R,
        top + ph,
        top + ph,
        L - 6.0,
        top + 8.0,
        peak / 1024.0
    );
    format!(
        "<div class=\"legend\"><span><i style=\"background:var(--series-1);opacity:.55;height:8px\"></i>compressed frame size (largest per slice)</span><span><i style=\"background:var(--text-primary);width:2px;height:10px\"></i>keyframe</span><span>▲ scene change</span></div><div class=\"chart\">{s}</div>"
    )
}

// ---------------------------------------------------------------- report

fn fmt_s(us: i64) -> String {
    format!("{:.2} s", us as f64 / 1e6)
}

fn total(arr: &[f32; ENGINE_COUNT]) -> f32 {
    arr.iter().sum()
}

fn summary_html(sum: &Summary, header: &Header) -> String {
    let mut s = String::from("<div class=\"cards\">");
    let card = |s: &mut String, v: String, label: &str| {
        let _ = write!(s, "<div class=\"card\"><b>{}</b><span>{}</span></div>", escape(&v), escape(label));
    };
    card(&mut s, format!("{:.1} %", total(&sum.ours) + total(&sum.dwm_attr)), "GPU, Livepaper + compositor");
    card(&mut s, format!("{:.1} %", total(&sum.ours)), "GPU, Livepaper process");
    card(&mut s, format!("{:.1} %", sum.cpu_pct), "CPU");
    card(&mut s, format!("{:.0} MB", sum.working_set_mb), "Memory (working set)");
    card(&mut s, format!("{:.1}", sum.presented_per_s), "Frames shown per second");
    card(&mut s, sum.dropped.to_string(), "Frames dropped");
    for (a, v) in &sum.per_adapter_total {
        let name = header.adapters.get(*a as usize).map(|x| x.name.clone()).unwrap_or_else(|| format!("GPU {a}"));
        card(&mut s, format!("{v:.1} %"), &format!("{name}, all apps (busiest engine)"));
    }
    s.push_str("</div><table><tr><th>Engine</th><th class=\"num\">Livepaper %</th><th class=\"num\">Compositor (ours) %</th><th class=\"num\">Total %</th></tr>");
    for e in Engine::ALL {
        let i = e as usize;
        let _ = write!(
            s,
            "<tr><td>{}</td><td class=\"num\">{:.2}</td><td class=\"num\">{:.2}</td><td class=\"num\">{:.2}</td></tr>",
            e.name(),
            sum.ours[i],
            sum.dwm_attr[i],
            sum.ours[i] + sum.dwm_attr[i]
        );
    }
    s.push_str("</table>");
    s
}

fn notes_html(notes: &[String]) -> String {
    if notes.is_empty() {
        return String::new();
    }
    format!("<ul class=\"notes\">{}</ul>", notes.iter().map(|n| format!("<li>{}</li>", escape(n))).collect::<String>())
}

fn mode_text(h: &Header) -> String {
    match h.mode {
        RecordMode::All => "all monitors".to_string(),
        RecordMode::Only { monitor_index } => {
            let n = h.monitors.iter().find(|m| m.index == monitor_index).map(|m| m.number).unwrap_or(monitor_index as u32 + 1);
            format!("monitor {n} only (others paused)")
        }
    }
}

pub fn render_report(model: &ReportModel) -> String {
    let h = &model.header;
    let mut b = String::new();
    let _ = write!(
        b,
        "<h1>Livepaper GPU report</h1><div class=\"meta\">Recorded {} · every {} ms · {} monitor(s) · {}</div>",
        escape(&mode_text(h)),
        h.interval_ms,
        h.monitors.len(),
        escape(&h.adapters.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", "))
    );
    b.push_str(&notes_html(&model.notes));
    if model.groups.is_empty() {
        b.push_str("<p class=\"muted\">No playback was recorded (every monitor was paused or had no video).</p>");
    }
    for g in &model.groups {
        let _ = write!(b, "<h2>{}{}</h2>", escape(&g.label), if g.mixed { format!("<span class=\"badge\">{NOTE_MIXED}</span>") } else { String::new() });
        if let Some(p) = &g.profile {
            let _ = write!(b, "<div class=\"meta\">{} · {}×{} · {:.2} fps · {} · {} frames</div>", escape(&p.codec), p.width, p.height, p.fps, fmt_s(p.duration_us), p.frames.len());
        }
        let mut notes = g.notes.clone();
        if g.mixed {
            notes.push(format!("{NOTE_MIXED}: another video played on the same GPU at the same time, so these curves include its cost."));
        }
        b.push_str(&notes_html(&notes));
        b.push_str(&summary_html(&g.summary, h));
        b.push_str("<h3>GPU use across the video (mean of all loops; band = 95th percentile; shaded = spikes)</h3>");
        let shades: Vec<(f64, f64)> = g.segments.iter().map(|r| (r.segment.start_us as f64 / 1e6, r.segment.end_us as f64 / 1e6)).collect();
        b.push_str(&line_chart(&engine_series(&g.bins, g.bin_us), g.duration_us as f64 / 1e6, "s", &shades, 260.0));
        if let Some(p) = &g.profile {
            b.push_str("<h3>The video file</h3>");
            b.push_str(&frames_chart(p, g.duration_us));
        }
        b.push_str("<h3>Spikes, highest first</h3>");
        if g.segments.is_empty() {
            b.push_str("<p class=\"muted\">No spikes: GPU use is even across the video.</p>");
        } else {
            b.push_str("<table><tr><th>#</th><th>Time</th><th>Engines</th><th class=\"num\">Peak %</th><th class=\"num\">Mean %</th><th>Likely causes</th><th>What to try</th></tr>");
            for (i, r) in g.segments.iter().enumerate() {
                let engines = r.segment.engines.iter().map(|e| e.name()).collect::<Vec<_>>().join(", ");
                let causes = if r.causes.is_empty() { "—".to_string() } else { r.causes.iter().map(|c| c.label()).collect::<Vec<_>>().join(", ") };
                let tips = r.suggestions.iter().map(|t| escape(t)).collect::<Vec<_>>().join("<br>");
                let _ = write!(
                    b,
                    "<tr class=\"seg\"><td>{}</td><td>{}–{}</td><td>{}</td><td class=\"num\">{:.1}</td><td class=\"num\">{:.1}</td><td>{}</td><td>{}</td></tr>",
                    i + 1,
                    fmt_s(r.segment.start_us),
                    fmt_s(r.segment.end_us),
                    escape(&engines),
                    r.segment.peak,
                    r.segment.mean,
                    escape(&causes),
                    tips
                );
            }
            b.push_str("</table>");
        }
        if !g.file_suggestions.is_empty() {
            b.push_str("<h3>For this file</h3><ul>");
            for s in &g.file_suggestions {
                let _ = write!(b, "<li>{}</li>", escape(s));
            }
            b.push_str("</ul>");
        }
    }
    page("Livepaper GPU report", &b)
}

// ---------------------------------------------------------------- compare

fn total_series(name: &str, color: &'static str, bins: &[Bin], bin_us: i64, duration_us: i64, normalized: bool) -> Series {
    let points = bins
        .iter()
        .map(|b| {
            let cx = (b.start_us + bin_us / 2) as f64;
            let xv = if normalized { cx / duration_us.max(1) as f64 * 100.0 } else { cx / 1e6 };
            (xv, Engine::ALL.iter().map(|e| value(b, *e) as f64).sum())
        })
        .collect();
    Series { name: name.into(), color, points, band: Vec::new() }
}

pub fn render_compare(model: &CompareModel) -> String {
    let mut b = String::from("<h1>Livepaper GPU comparison</h1>");
    let _ = write!(b, "<div class=\"meta\">Before: {} · After: {}</div>", escape(&mode_text(&model.before)), escape(&mode_text(&model.after)));
    b.push_str(&notes_html(&model.notes));
    if model.pairs.is_empty() {
        b.push_str("<p class=\"muted\">No monitors could be paired. Use --pair N=M to choose them.</p>");
    }
    for p in &model.pairs {
        let _ = write!(b, "<h2>{}</h2>", escape(&p.label));
        b.push_str("<table><tr><th>Engine (Livepaper + compositor)</th><th class=\"num\">Before %</th><th class=\"num\">After %</th><th class=\"num\">Change</th></tr>");
        let row = |b: &mut String, name: &str, x: f32, y: f32| {
            let _ = write!(b, "<tr><td>{}</td><td class=\"num\">{x:.2}</td><td class=\"num\">{y:.2}</td><td class=\"num\">{:+.2}</td></tr>", escape(name), y - x);
        };
        for e in Engine::ALL {
            let i = e as usize;
            row(&mut b, e.name(), p.before.ours[i] + p.before.dwm_attr[i], p.after.ours[i] + p.after.dwm_attr[i]);
        }
        row(&mut b, "All engines", total(&p.before.ours) + total(&p.before.dwm_attr), total(&p.after.ours) + total(&p.after.dwm_attr));
        row(&mut b, "CPU", p.before.cpu_pct, p.after.cpu_pct);
        b.push_str("</table>");
        let dmax = p.before_duration_us.max(p.after_duration_us) as f64 / 1e6;
        b.push_str("<h3>Total GPU across the video (seconds)</h3>");
        let s = [
            total_series("Before", "var(--series-1)", &p.before_bins, p.bin_us, p.before_duration_us, false),
            total_series("After", "var(--series-2)", &p.after_bins, p.bin_us, p.after_duration_us, false),
        ];
        b.push_str(&line_chart(&s, dmax, "s", &[], 240.0));
        if crate::compare::needs_normalized(p.before_duration_us, p.after_duration_us) {
            b.push_str("<h3>Same, on a 0–100 % timeline (approximate: the clips have different lengths)</h3>");
            let s = [
                total_series("Before", "var(--series-1)", &p.before_bins, p.bin_us, p.before_duration_us, true),
                total_series("After", "var(--series-2)", &p.after_bins, p.bin_us, p.after_duration_us, true),
            ];
            b.push_str(&line_chart(&s, 100.0, "%", &[], 240.0));
        }
    }
    page("Livepaper GPU comparison", &b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::causes::Cause;
    use crate::compare::Summary;
    use crate::fold::Bin;
    use crate::spikes::Segment;
    use livepaper_core::telemetry::{Engine, Header, RecordMode};

    fn header() -> Header {
        Header { version: 1, interval_ms: 100, started_unix_ms: 0, mode: RecordMode::All, our_pid: 1, adapters: vec![], monitors: vec![] }
    }

    fn group(profile: Option<crate::profile::VideoProfile>) -> GroupReport {
        let bins: Vec<Bin> = (0..20)
            .map(|i| {
                let mut b = Bin { start_us: i * 250_000, n: 3, presented: 9, ..Default::default() };
                b.mean[0] = if i == 8 { 40.0 } else { 10.0 };
                b.p95[0] = b.mean[0] + 2.0;
                b
            })
            .collect();
        let seg = |s: i64| SegmentRow {
            segment: Segment { start_us: s, end_us: s + 250_000, engines: vec![Engine::ThreeD], peak: 40.0, mean: 40.0 },
            causes: vec![Cause::Keyframe],
            suggestions: vec!["Re-encode <safely> & well".into()],
        };
        GroupReport {
            label: "Monitor 1 — clip.mp4".into(),
            bins,
            bin_us: 250_000,
            duration_us: 5_000_000,
            segments: vec![seg(2_000_000), seg(4_000_000)],
            profile,
            summary: Summary::default(),
            file_suggestions: vec![],
            mixed: false,
            notes: vec![],
        }
    }

    #[test]
    fn escape_html() {
        assert_eq!(escape("a&b<c>"), "a&amp;b&lt;c&gt;");
        assert_eq!(escape("\"q'"), "&quot;q&#39;");
    }

    #[test]
    fn report_is_self_contained() {
        let html = render_report(&ReportModel { header: header(), groups: vec![group(None)], notes: vec![] });
        assert!(html.starts_with("<!DOCTYPE html>"));
        assert!(html.contains("<svg"));
        assert!(!html.contains("http://") && !html.contains("https://"));
        assert_eq!(html.matches("<tr class=\"seg\"").count(), 2);
        assert!(html.contains("Re-encode &lt;safely&gt; &amp; well"));
    }

    #[test]
    fn report_without_video_file() {
        let mut g = group(None);
        g.notes.push(NOTE_NO_VIDEO.into());
        let html = render_report(&ReportModel { header: header(), groups: vec![g], notes: vec![NOTE_NO_BASELINE.into()] });
        assert!(html.contains("Video file not found; profile-based causes unavailable."));
        assert!(html.contains("No idle baseline; dwm shown in full."));
    }

    #[test]
    fn mixed_group_is_labelled() {
        let mut g = group(None);
        g.mixed = true;
        let html = render_report(&ReportModel { header: header(), groups: vec![g], notes: vec![] });
        assert!(html.contains("Mixed — not attributable"));
    }

    #[test]
    fn compare_renders_both_and_normalized() {
        let g = group(None);
        let pair = ComparePair {
            label: "Monitor 1".into(),
            before: Summary::default(),
            after: Summary::default(),
            before_bins: g.bins.clone(),
            after_bins: g.bins.clone(),
            before_duration_us: 5_000_000,
            after_duration_us: 6_000_000,
            bin_us: 250_000,
        };
        let html = render_compare(&CompareModel { before: header(), after: header(), pairs: vec![pair], notes: vec![] });
        assert!(html.contains("<svg"));
        assert!(html.contains("approximate"));
        assert!(!html.contains("http://") && !html.contains("https://"));
    }
}
