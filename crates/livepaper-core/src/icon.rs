//! The Livepaper icon, drawn in code so it is sharp at every tray size.
//!
//! No dependencies: the exe's build script includes this file too.
//!
//! The design (48 units square): a sheet of paper with its top-right corner
//! folded, and a play mark on it that morphs into a pause mark.

/// Colours: `ink` for the lines; `paper` fills the sheet (the exe icon),
/// `None` leaves it see-through (the tray icon).
pub struct Style {
    pub ink: [u8; 3],
    pub paper: Option<[u8; 3]>,
}

/// How long the play ↔ pause morph takes.
pub const MORPH_MS: u32 = 240;

type P = (f32, f32);

/// The sheet, clockwise from its bottom-left corner. The corner between
/// (28, 6) and (38, 16) is folded.
const SHEET: [P; 5] = [(10.0, 42.0), (10.0, 6.0), (28.0, 6.0), (38.0, 16.0), (38.0, 42.0)];
/// The play triangle as two quads (left and right halves), so each can morph
/// into one pause bar. Corners: top left, top right, bottom right, bottom left.
const PLAY: [[P; 4]; 2] = [[(19.0, 17.0), (25.0, 21.0), (25.0, 29.0), (19.0, 33.0)], [(25.0, 21.0), (31.0, 25.0), (31.0, 25.0), (25.0, 29.0)]];
const PAUSE: [[P; 4]; 2] = [[(17.5, 17.0), (22.0, 17.0), (22.0, 33.0), (17.5, 33.0)], [(26.0, 17.0), (30.5, 17.0), (30.5, 33.0), (26.0, 33.0)]];

fn seg_dist(p: P, a: P, b: P) -> f32 {
    let (ex, ey) = (b.0 - a.0, b.1 - a.1);
    let len2 = ex * ex + ey * ey;
    let t = if len2 > 0.0 { (((p.0 - a.0) * ex + (p.1 - a.1) * ey) / len2).clamp(0.0, 1.0) } else { 0.0 };
    ((p.0 - a.0 - ex * t).powi(2) + (p.1 - a.1 - ey * t).powi(2)).sqrt()
}

fn polyline_dist(p: P, pts: &[P]) -> f32 {
    pts.windows(2).map(|w| seg_dist(p, w[0], w[1])).fold(f32::MAX, f32::min)
}

/// Signed distance to a convex polygon (negative inside). Zero-length edges are skipped.
fn convex_sd(p: P, pts: &[P]) -> f32 {
    let n = pts.len() as f32;
    let c = (pts.iter().map(|q| q.0).sum::<f32>() / n, pts.iter().map(|q| q.1).sum::<f32>() / n);
    let mut d = f32::MIN;
    for i in 0..pts.len() {
        let (a, b) = (pts[i], pts[(i + 1) % pts.len()]);
        let (ex, ey) = (b.0 - a.0, b.1 - a.1);
        let len = (ex * ex + ey * ey).sqrt();
        if len < 1e-4 {
            continue;
        }
        let (mut nx, mut ny) = (ey / len, -ex / len);
        if (c.0 - a.0) * nx + (c.1 - a.1) * ny > 0.0 {
            (nx, ny) = (-nx, -ny);
        }
        d = d.max((p.0 - a.0) * nx + (p.1 - a.1) * ny);
    }
    d
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    if t < 0.5 { 2.0 * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(2) / 2.0 }
}

/// Draws the icon at `size` × `size` pixels. `paused` runs from 0 (play mark) to
/// 1 (pause mark); values between are frames of the morph. Returns straight-alpha
/// pixels, 0xAARRGGBB, top row first.
pub fn render(size: u32, paused: f32, style: &Style) -> Vec<u32> {
    let scale = size as f32 / 48.0;
    // Lines 2.6 units wide, never thinner than 1.2 px. At tray sizes (32 px and
    // under) they are rounded to whole pixels so they can sit on the pixel grid.
    let small = size <= 32;
    let w_px = (1.2 / scale).max(2.6) * scale;
    let w = if small { w_px.round().max(1.0) } else { w_px } / scale;
    let cov = |d: f32| (0.5 - d * scale).clamp(0.0, 1.0);
    let e = ease(paused);
    // At tray sizes the pause bars end on whole pixels, so they are solid, not grey.
    let grid = |v: f32| if small { (v * scale).round() / scale } else { v };
    let glyph: Vec<[P; 4]> = (0..2)
        .map(|i| {
            std::array::from_fn(|j| {
                let (a, b) = (PLAY[i][j], (grid(PAUSE[i][j].0), grid(PAUSE[i][j].1)));
                (a.0 + (b.0 - a.0) * e, a.1 + (b.1 - a.1) * e)
            })
        })
        .collect();
    // At tray sizes, put the sheet's straight edges on the pixel grid, so each line
    // is solid instead of a grey blur across two pixels: an odd width centres on
    // pixel centres, an even one on pixel boundaries.
    let odd = (w * scale).round() as i32 % 2 == 1;
    let snap = |v: f32| match (small, odd) {
        (false, _) => v,
        (true, true) => ((v * scale).floor() + 0.5) / scale,
        (true, false) => (v * scale).round() / scale,
    };
    let sheet: Vec<P> = SHEET.iter().map(|&(x, y)| (snap(x), snap(y))).collect();
    let outline: Vec<P> = sheet.iter().chain(&sheet[..1]).copied().collect();
    // The folded corner's crease: down from the fold's top, round, across to its side.
    let (fx, fy, right) = (sheet[2].0, sheet[3].1, sheet[3].0);
    let mut fold = vec![sheet[2]];
    fold.extend((0..=8).map(|i| {
        let a = std::f32::consts::PI * (1.0 - i as f32 / 16.0);
        (fx + 3.0 + 3.0 * a.cos(), fy - 3.0 + 3.0 * a.sin())
    }));
    fold.push((right, fy));

    let mut out = Vec::with_capacity((size * size) as usize);
    for y in 0..size {
        for x in 0..size {
            let p = ((x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale);
            let mut d = polyline_dist(p, &outline).min(polyline_dist(p, &fold)) - w / 2.0;
            for q in &glyph {
                // Slightly rounded corners, except where they would blur whole-pixel bars.
                d = d.min(convex_sd(p, q) - if small { 0.0 } else { w * 0.175 });
            }
            let ci = cov(d);
            let cf = match style.paper {
                Some(_) => cov(convex_sd(p, &sheet) - w / 2.0),
                None => 0.0,
            };
            let a = ci + cf * (1.0 - ci);
            if a <= 0.0 {
                out.push(0);
                continue;
            }
            let paper = style.paper.unwrap_or(style.ink);
            let ch = |k: usize| ((style.ink[k] as f32 * ci + paper[k] as f32 * cf * (1.0 - ci)) / a + 0.5) as u32;
            out.push(((a * 255.0 + 0.5) as u32) << 24 | ch(0) << 16 | ch(1) << 8 | ch(2));
        }
    }
    out
}

/// The tray icon's play ↔ pause animation. It runs only while changing, so a
/// steady state costs no timer wake-ups.
pub struct Morph {
    pos: f32,
    target: f32,
}

impl Morph {
    pub fn new(paused: bool) -> Morph {
        let t = if paused { 1.0 } else { 0.0 };
        Morph { pos: t, target: t }
    }

    /// Returns true if the icon now needs animating.
    pub fn set_paused(&mut self, paused: bool) -> bool {
        self.target = if paused { 1.0 } else { 0.0 };
        self.pos != self.target
    }

    /// Advances by `ms`. Returns true while there is more to animate.
    pub fn step(&mut self, ms: u32) -> bool {
        let d = ms as f32 / MORPH_MS as f32;
        self.pos = if self.target > self.pos { (self.pos + d).min(self.target) } else { (self.pos - d).max(self.target) };
        self.pos != self.target
    }

    /// 0 = play mark, 1 = pause mark: pass to [`render`].
    pub fn pos(&self) -> f32 {
        self.pos
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINE: Style = Style { ink: [255, 255, 255], paper: None };
    const FILLED: Style = Style { ink: [32, 32, 32], paper: Some([255, 255, 255]) };

    /// Alpha of pixel (x, y) in a 48 px render (one design unit = one pixel).
    fn alpha(px: &[u32], x: usize, y: usize) -> u32 {
        px[y * 48 + x] >> 24
    }

    #[test]
    fn renders_one_pixel_per_size_squared() {
        for s in [16, 20, 24, 32, 256] {
            assert_eq!(render(s, 0.0, &LINE).len(), (s * s) as usize);
        }
    }

    #[test]
    fn draws_the_sheet_outline_and_leaves_it_open() {
        let px = render(48, 0.0, &LINE);
        assert_eq!(alpha(&px, 9, 20), 255, "left edge");
        assert_eq!(alpha(&px, 24, 42), 255, "bottom edge");
        assert_eq!(alpha(&px, 34, 34), 0, "inside the sheet");
        assert_eq!(alpha(&px, 45, 3), 0, "outside");
    }

    /// At tray sizes the sheet's straight edges must land on whole pixels: a line
    /// split across two pixels shows as a grey blur.
    #[test]
    fn sheet_edges_are_crisp_at_tray_sizes() {
        for size in [16u32, 20, 24, 32] {
            let px = render(size, 0.0, &LINE);
            let at = |u: f32| (u * size as f32 / 48.0) as u32;
            // A column crossing only the top and bottom edges, and a row crossing only
            // the left and right edges (clear of the play mark and the fold).
            let col = (0..size).map(|y| px[(y * size + at(14.0)) as usize] >> 24);
            let row = (0..size).map(|x| px[(at(38.0) * size + x) as usize] >> 24);
            for a in col.chain(row) {
                assert!(!(40..=215).contains(&a), "size {size}: half-covered pixel, alpha {a}");
            }
        }
    }

    #[test]
    fn pause_bars_are_crisp_at_tray_sizes() {
        for size in [16u32, 20, 24, 32] {
            let px = render(size, 1.0, &LINE);
            let y = (25.0 * size as f32 / 48.0) as u32;
            for x in 0..size {
                let a = px[(y * size + x) as usize] >> 24;
                assert!(!(40..=215).contains(&a), "size {size}: half-covered pixel at x {x}, alpha {a}");
            }
        }
    }

    #[test]
    fn plain_sheet_has_no_roll() {
        let px = render(48, 0.0, &LINE);
        for (x, y) in [(3, 37), (4, 43), (2, 30)] {
            assert_eq!(alpha(&px, x, y), 0, "({x}, {y}) is where the roll was");
        }
    }

    #[test]
    fn play_morphs_into_pause() {
        let play = render(48, 0.0, &LINE);
        let pause = render(48, 1.0, &LINE);
        // Between the pause bars, inside the play triangle.
        assert_eq!(alpha(&play, 23, 24), 255);
        assert_eq!(alpha(&pause, 23, 24), 0);
        // Inside the right pause bar, above the triangle.
        assert_eq!(alpha(&play, 28, 18), 0);
        assert_eq!(alpha(&pause, 28, 18), 255);
    }

    #[test]
    fn filled_style_paints_the_paper() {
        let px = render(48, 0.0, &FILLED);
        assert_eq!(px[34 * 48 + 34], 0xFFFF_FFFF, "white paper inside");
        assert_eq!(px[20 * 48 + 9], 0xFF20_2020, "dark ink on the edge");
        assert_eq!(alpha(&px, 45, 3), 0, "outside stays clear");
    }

    #[test]
    fn morph_runs_for_its_length_then_stops() {
        let mut m = Morph::new(false);
        assert_eq!(m.pos(), 0.0);
        assert!(m.set_paused(true), "a change starts the animation");
        assert!(m.step(MORPH_MS / 2));
        assert!((m.pos() - 0.5).abs() < 1e-3);
        assert!(!m.step(MORPH_MS), "reaches the end and stops");
        assert_eq!(m.pos(), 1.0);
        assert!(!m.set_paused(true), "no change, no animation");
    }

    #[test]
    fn morph_reverses_from_where_it_is() {
        let mut m = Morph::new(false);
        m.set_paused(true);
        m.step(MORPH_MS / 4);
        assert!(m.set_paused(false));
        assert!(!m.step(MORPH_MS / 4));
        assert_eq!(m.pos(), 0.0);
    }
}
