//! One-bit drawing in the System 6 style (docs/PLAN.md section 8). Pure code: no window, no GDI.
#![allow(dead_code)] // until the main window uses it

use super::font::{self, HEIGHT};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ink {
    Black,
    White,
    /// 50% checkerboard `AA 55`, aligned to the canvas.
    Grey,
    /// 25%
    Light,
    /// 75%
    Dark,
    /// Diagonal lines, for avoid bands.
    Hatch,
    /// Swaps black and white.
    Invert,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Align {
    Left,
    Centre,
    Right,
}

/// One byte per pixel, 0 white, 1 black. Drawing outside is clipped, never a panic.
#[derive(Clone)]
pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u8>,
    /// Show which control has the keyboard.
    pub rings: bool,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    pub fn inset(&self, d: i32) -> Self {
        Self::new(self.x + d, self.y + d, self.w - 2 * d, self.h - 2 * d)
    }
}

/// Whether the pattern puts black at this canvas pixel. Canvas-aligned so patterns tile.
fn lit(ink: Ink, x: i32, y: i32) -> bool {
    let even = x.rem_euclid(2) == 0 && y.rem_euclid(2) == 0;
    match ink {
        Ink::Black => true,
        Ink::White | Ink::Invert => false,
        Ink::Grey => (x + y).rem_euclid(2) == 0,
        Ink::Light => even,
        Ink::Dark => !even,
        Ink::Hatch => (x + y).rem_euclid(4) == 0,
    }
}

/// Corner radius 4: pixels left out at the ends of the first rows.
fn corner_gap(r: Rect, x: i32, y: i32) -> bool {
    const SKIP: [i32; 4] = [3, 1, 1, 0];
    let dx = (x - r.x).min(r.x + r.w - 1 - x);
    let dy = (y - r.y).min(r.y + r.h - 1 - y);
    if dx < 0 || dy < 0 {
        return true;
    }
    dx < 4 && dy < 4 && dx < SKIP[dy as usize]
}

impl Canvas {
    pub fn new(w: i32, h: i32) -> Self {
        let (w, h) = (w.max(0), h.max(0));
        Self { w, h, px: vec![0; w as usize * h as usize], rings: true }
    }

    /// Canvas pixels inside `r`, as half-open bounds `x0, y0, x1, y1`. Empty if none.
    fn bounds(&self, r: Rect) -> (i32, i32, i32, i32) {
        let x0 = r.x.max(0);
        let y0 = r.y.max(0);
        let x1 = (r.x as i64 + r.w as i64).min(self.w as i64).max(x0 as i64) as i32;
        let y1 = (r.y as i64 + r.h as i64).min(self.h as i64).max(y0 as i64) as i32;
        (x0, y0, x1, y1)
    }

    fn paint(&mut self, x: i32, y: i32, ink: Ink) {
        if x < 0 || y < 0 || x >= self.w || y >= self.h {
            return;
        }
        let i = y as usize * self.w as usize + x as usize;
        self.px[i] = match ink {
            Ink::Invert => self.px[i] ^ 1,
            _ => lit(ink, x, y) as u8,
        };
    }

    pub fn fill(&mut self, r: Rect, ink: Ink) {
        let (x0, y0, x1, y1) = self.bounds(r);
        for y in y0..y1 {
            for x in x0..x1 {
                self.paint(x, y, ink);
            }
        }
    }

    /// 1 px outline.
    pub fn frame(&mut self, r: Rect) {
        self.fill(Rect::new(r.x, r.y, r.w, 1), Ink::Black);
        self.fill(Rect::new(r.x, r.y + r.h - 1, r.w, 1), Ink::Black);
        self.fill(Rect::new(r.x, r.y, 1, r.h), Ink::Black);
        self.fill(Rect::new(r.x + r.w - 1, r.y, 1, r.h), Ink::Black);
    }

    pub fn line(&mut self, a: (i32, i32), b: (i32, i32)) {
        self.line_ink(a, b, Ink::Black);
    }

    /// Clips the segment to the canvas first (Liang-Barsky), so a far-off line is cheap.
    fn line_ink(&mut self, a: (i32, i32), b: (i32, i32), ink: Ink) {
        let (x0, y0) = (a.0 as f64, a.1 as f64);
        let (dx, dy) = (b.0 as f64 - x0, b.1 as f64 - y0);
        let (xmax, ymax) = ((self.w - 1) as f64, (self.h - 1) as f64);
        let (mut t0, mut t1) = (0.0f64, 1.0f64);
        for (p, q) in [(-dx, x0), (dx, xmax - x0), (-dy, y0), (dy, ymax - y0)] {
            if p == 0.0 {
                if q < 0.0 {
                    return;
                }
            } else {
                let t = q / p;
                if p < 0.0 {
                    t0 = t0.max(t);
                } else {
                    t1 = t1.min(t);
                }
            }
        }
        if t0 > t1 {
            return;
        }
        let (ax, ay) = ((x0 + t0 * dx).round() as i32, (y0 + t0 * dy).round() as i32);
        let (bx, by) = ((x0 + t1 * dx).round() as i32, (y0 + t1 * dy).round() as i32);
        // Bresenham over the clipped part.
        let (sx, sy) = (if ax < bx { 1 } else { -1 }, if ay < by { 1 } else { -1 });
        let (adx, ady) = ((bx - ax).abs(), -(by - ay).abs());
        let (mut err, mut x, mut y) = (adx + ady, ax, ay);
        loop {
            self.paint(x, y, ink);
            if x == bx && y == by {
                break;
            }
            let e2 = 2 * err;
            if e2 >= ady {
                err += ady;
                x += sx;
            }
            if e2 <= adx {
                err += adx;
                y += sy;
            }
        }
    }

    /// Draws glyphs from `(x, y)`, the top of the 16 px line. Returns the advance width.
    fn draw_str(&mut self, x: i32, y: i32, s: &str, ink: Ink, clip: Option<Rect>) -> i32 {
        let mut pen = x;
        for c in s.chars() {
            let g = font::glyph(c);
            for (row, &bits) in g.rows.iter().enumerate() {
                for col in 0..16 {
                    // Grey dots sit the same in a letter wherever it is. Else it would lose its thin strokes in some places.
                    let dot = ink != Ink::Grey || (col + row as i32) % 2 == 0;
                    if dot && bits & (1 << (15 - col)) != 0 {
                        let (px, py) = (pen + col, y + row as i32);
                        if clip.is_none_or(|r| r.contains(px, py)) {
                            self.paint(px, py, if ink == Ink::Grey { Ink::Black } else { ink });
                        }
                    }
                }
            }
            pen += g.advance;
        }
        pen - x
    }

    /// Dotted outline on the pixels of `r`'s edge, for keyboard focus.
    pub fn dotted(&mut self, r: Rect, ink: Ink) {
        if !self.rings {
            return;
        }
        let (x0, y0, x1, y1) = self.bounds(r);
        for y in y0..y1 {
            for x in x0..x1 {
                let edge = x == r.x || x == r.x + r.w - 1 || y == r.y || y == r.y + r.h - 1;
                if edge && (x + y).rem_euclid(2) == 0 {
                    self.paint(x, y, ink);
                }
            }
        }
    }

    /// Round-rect fill: corner pixels inside the corner gap are left alone.
    fn rr_fill(&mut self, r: Rect, ink: Ink) {
        let (x0, y0, x1, y1) = self.bounds(r);
        for y in y0..y1 {
            for x in x0..x1 {
                if !corner_gap(r, x, y) {
                    self.paint(x, y, ink);
                }
            }
        }
    }

    /// Round-rect 1 px black border.
    fn rr_frame(&mut self, r: Rect) {
        let (x0, y0, x1, y1) = self.bounds(r);
        for y in y0..y1 {
            for x in x0..x1 {
                let edge = [(x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)].iter().any(|&(i, j)| corner_gap(r, i, j));
                if edge && !corner_gap(r, x, y) {
                    self.paint(x, y, Ink::Black);
                }
            }
        }
    }

    /// Baseline-free: `y` is the top of the 16 px line. Returns the width.
    pub fn text(&mut self, x: i32, y: i32, s: &str) -> i32 {
        self.draw_str(x, y, s, Ink::Black, None)
    }

    /// Text of something that is switched off.
    pub fn faded(&mut self, x: i32, y: i32, s: &str) {
        self.draw_str(x, y, s, Ink::Grey, None);
    }

    /// A 120 mm case fan from the front, `n` px square, 20 or more (see `small_fan`): square frame, four screw holes
    /// (from 24 px), and swept blades around the hub, `turn` revolutions clockwise.
    pub fn fan(&mut self, x: i32, y: i32, n: i32, turn: f32) {
        const BLADES: f32 = 7.0;
        /// Samples per pixel and axis, so that the blades move smoothly although a pixel is black or white.
        const SUB: i32 = 4;
        let r = n as f32 / 2.0;
        // A pixel of frame stays between the opening and the edge.
        let (rim, tip, hub) = (r - 2.0, r - 3.2, r * 0.28);
        // Screw holes: an even number of pixels across (three would be a plus sign), whole pixels from the edge.
        let hole = 2.0 * (n as f32 * 0.0275).round().max(1.0);
        let from_centre = r - (n as f32 * 0.11 - hole / 2.0).round().max(2.0) - hole / 2.0;
        let holes = n >= 24;
        let dark = |u: f32, v: f32| {
            let d = u.hypot(v);
            if d > rim {
                return false;
            }
            if d > tip || d < hub {
                return d > tip || (n >= 40 && d < hub * 0.35);
            }
            if d < hub + (r * 0.07).max(1.2) {
                return true;
            }
            // Tips trail the roots, and blades get wider outwards.
            let out = (d - hub) / (tip - hub);
            let a = v.atan2(u) / std::f32::consts::TAU - turn + 0.11 * out;
            (a * BLADES).rem_euclid(1.0) > 0.60 + 0.06 * out
        };
        let frame = Rect::new(x, y, n, n);
        self.fill(frame, Ink::White);
        for py in 1..n - 1 {
            for px in 1..n - 1 {
                let at = |p: i32, k: i32| p as f32 + (k as f32 + 0.5) / SUB as f32 - r;
                let hits = (0..SUB * SUB).filter(|k| dark(at(px, k % SUB), at(py, k / SUB))).count() as i32;
                // By the middle of the pixel, not by samples: those would make a small hole square.
                let mid = |p: i32| (p as f32 + 0.5 - r).abs() - from_centre;
                if 2 * hits > SUB * SUB || (holes && mid(px).hypot(mid(py)) < hole / 2.0 - 0.1) {
                    self.paint(x + px, y + py, Ink::Black);
                }
            }
        }
        if n >= 32 {
            return self.rr_frame(frame);
        }
        // Only the corner pixels are off: the usual round corners would touch the holes.
        self.frame(frame);
        for (cx, cy) in [(0, 0), (n - 1, 0), (0, n - 1), (n - 1, n - 1)] {
            self.paint(x + cx, y + cy, Ink::White);
        }
    }

    /// The same in 16 px, where seven blades are mush: four, placed by hand, standing still.
    pub fn small_fan(&mut self, x: i32, y: i32) {
        // Row, first and last column of the top blade within the frame. The others are it turned by 90 degrees.
        const BLADE: [(i32, i32, i32); 5] = [(1, 4, 7), (2, 3, 7), (3, 4, 8), (4, 5, 8), (6, 6, 6)];
        self.fill(Rect::new(x, y, 16, 16), Ink::White);
        for (r, c) in BLADE.into_iter().flat_map(|(r, a, b)| (a..=b).map(move |c| (r, c))) {
            for (dx, dy) in [(c, r), (13 - r, c), (13 - c, 13 - r), (r, 13 - c)] {
                self.paint(x + 1 + dx, y + 1 + dy, Ink::Black);
            }
        }
        for (a, b) in [((1, 0), (14, 0)), ((1, 15), (14, 15)), ((0, 1), (0, 14)), ((15, 1), (15, 14))] {
            self.line((x + a.0, y + a.1), (x + b.0, y + b.1));
        }
    }

    /// Copies all of `c` to `(x, y)`.
    pub fn stamp(&mut self, x: i32, y: i32, c: &Canvas) {
        for (i, &p) in c.px.iter().enumerate() {
            self.paint(x + i as i32 % c.w, y + i as i32 / c.w, if p == 1 { Ink::Black } else { Ink::White });
        }
    }

    /// Text in `k` times the size. Returns the width.
    pub fn text_big(&mut self, x: i32, y: i32, s: &str, k: i32) -> i32 {
        let mut small = Canvas::new(text_width(s), HEIGHT);
        small.text(0, 0, s);
        for (i, _) in small.px.iter().enumerate().filter(|(_, p)| **p == 1) {
            let (px, py) = (i as i32 % small.w, i as i32 / small.w);
            self.fill(Rect::new(x + k * px, y + k * py, k, k), Ink::Black);
        }
        small.w * k
    }

    /// Vertically centred, cut with an ellipsis if too long.
    pub fn text_in(&mut self, r: Rect, s: &str, align: Align) {
        let out = if text_width(s) <= r.w {
            s.to_string()
        } else {
            // Longest prefix that still fits with the ellipsis; nothing if even that does not.
            let ell = font::glyph('…').advance;
            let chars: Vec<char> = s.chars().collect();
            (0..chars.len())
                .rev()
                .map(|n| chars[..n].iter().collect::<String>())
                .find(|p| text_width(p) + ell <= r.w)
                .map_or(String::new(), |p| p + "…")
        };
        let tw = text_width(&out);
        let x = match align {
            Align::Left => r.x,
            Align::Centre => r.x + (r.w - tw) / 2,
            Align::Right => r.x + r.w - tw,
        };
        self.draw_str(x, r.y + (r.h - HEIGHT) / 2, &out, Ink::Black, Some(r));
    }

    /// Shadow: a black rect offset 2 px, under a white body with a 1 px border.
    fn shadowed_body(&mut self, r: Rect) -> Rect {
        let body = Rect::new(r.x, r.y, r.w - 2, r.h - 2);
        self.fill(Rect::new(r.x + 2, r.y + 2, r.w - 2, r.h - 2), Ink::Black);
        self.fill(body, Ink::White);
        self.frame(body);
        body
    }

    /// White body, 1 px border, hard shadow right and below inside `r`.
    pub fn panel(&mut self, r: Rect) {
        self.shadowed_body(r);
    }

    /// Striped when active. Draws the close box, see `close_box`.
    pub fn title_bar(&mut self, r: Rect, title: &str, active: bool) {
        self.fill(r, Ink::White);
        self.frame(r);
        if active {
            // Six 1 px lines, every other row, centred in the bar.
            let top = r.y + (r.h - 11) / 2;
            for i in 0..6 {
                self.fill(Rect::new(r.x + 2, top + 2 * i, r.w - 4, 1), Ink::Black);
            }
        }
        // White box behind the title breaks the stripes.
        let tw = text_width(title);
        let tb = Rect::new(r.x + r.w / 2 - (tw + 12) / 2, r.y + 1, tw + 12, r.h - 2);
        self.fill(tb, Ink::White);
        self.draw_str(tb.x + 6, r.y + (r.h - HEIGHT) / 2, title, Ink::Black, Some(tb));
        let cb = Self::close_box(r);
        self.fill(Rect::new(cb.x - 1, cb.y, cb.w + 2, cb.h), Ink::White);
        self.frame(cb);
        for i in 2..9 {
            self.fill(Rect::new(cb.x + i, cb.y + i, 1, 1), Ink::Black);
            self.fill(Rect::new(cb.x + 10 - i, cb.y + i, 1, 1), Ink::Black);
        }
    }

    pub fn close_box(title_bar: Rect) -> Rect {
        Rect::new(title_bar.x + title_bar.w - 20, title_bar.y + (title_bar.h - 11) / 2, 11, 11)
    }

    /// Round-rect button. `default` adds the 3 px ring outside `r`, `focus` a dotted inner outline.
    pub fn button(&mut self, r: Rect, label: &str, st: Button) {
        if st.default {
            // Black ring at distance 2..=4, a white gap at distance 1.
            self.rr_fill(r.inset(-4), Ink::Black);
            self.rr_fill(r.inset(-1), Ink::White);
        }
        self.rr_fill(r, if st.pressed { Ink::Black } else { Ink::White });
        self.rr_frame(r);
        let ink = match (st.pressed, st.disabled) {
            (true, _) => Ink::White,
            (false, true) => Ink::Grey,
            _ => Ink::Black,
        };
        let tw = text_width(label);
        self.draw_str(r.x + (r.w - tw) / 2, r.y + (r.h - HEIGHT) / 2, label, ink, Some(r));
        if st.focus {
            self.dotted(r.inset(3), if st.pressed { Ink::White } else { Ink::Black });
        }
    }

    /// 13 px box with an X when on, then the label.
    pub fn check(&mut self, r: Rect, label: &str, on: bool, focus: bool) {
        let bx = Rect::new(r.x, r.y + (r.h - 13) / 2, 13, 13);
        self.fill(bx, Ink::White);
        self.frame(bx);
        if on {
            for (a, b) in [((3, 3), (9, 9)), ((9, 3), (3, 9))] {
                for dx in 0..2 {
                    self.line_ink((bx.x + a.0 + dx, bx.y + a.1), (bx.x + b.0 + dx, bx.y + b.1), Ink::Black);
                }
            }
        }
        self.draw_str(bx.x + 19, r.y + (r.h - HEIGHT) / 2, label, Ink::Black, None);
        if focus {
            self.dotted(r.inset(-2), Ink::Black);
        }
    }

    /// 13 px circle with a dot when on, then the label.
    pub fn radio(&mut self, r: Rect, label: &str, on: bool, focus: bool) {
        let bx = Rect::new(r.x, r.y + (r.h - 13) / 2, 13, 13);
        // Doubled coordinates so the circle centre is an integer: outer radius 6.5, inner 5.5, dot 2.5.
        for y in 0..13i32 {
            for x in 0..13i32 {
                let d2 = (2 * x - 12).pow(2) + (2 * y - 12).pow(2);
                let inside_ring = d2 <= 169 && d2 > 121;
                let dot = on && d2 <= 25;
                let ink = if inside_ring || dot { Ink::Black } else { Ink::White };
                self.paint(bx.x + x, bx.y + y, ink);
            }
        }
        self.draw_str(bx.x + 19, r.y + (r.h - HEIGHT) / 2, label, Ink::Black, None);
        if focus {
            self.dotted(r.inset(-2), Ink::Black);
        }
    }

    /// Closed pop-up menu with a small down arrow and shadow.
    pub fn popup(&mut self, r: Rect, value: &str, focus: bool) {
        let body = self.shadowed_body(r);
        let split = body.x + body.w - 18;
        self.fill(Rect::new(split, body.y + 1, 1, body.h - 2), Ink::Black);
        // Down arrow: 7 px wide, shrinking by 2 px per row, 4 rows.
        let (cx, y0) = (split + 9, body.y + (body.h - 4) / 2);
        for k in 0..4 {
            self.fill(Rect::new(cx - 3 + k, y0 + k, 7 - 2 * k, 1), Ink::Black);
        }
        self.text_in(Rect::new(body.x + 5, body.y + 1, split - body.x - 9, body.h - 2), value, Align::Left);
        if focus {
            self.dotted(body.inset(3), Ink::Black);
        }
    }

    /// Open menu: one 18 px row per item, `hot` inverted, `tick` marked.
    pub fn menu(&mut self, r: Rect, items: &[&str], hot: Option<usize>, tick: Option<usize>) {
        let body = self.shadowed_body(r);
        for (i, item) in items.iter().enumerate() {
            let y = body.y + 1 + 18 * i as i32;
            let row = Rect::new(body.x + 1, y, body.w - 2, 18);
            let is_hot = hot == Some(i);
            if is_hot {
                self.fill(row, Ink::Invert);
            }
            let ink = if is_hot { Ink::Invert } else { Ink::Black };
            if tick == Some(i) {
                let (tx, ty) = (body.x + 4, y + 5);
                for dy in 0..2 {
                    self.line_ink((tx, ty + 4 + dy), (tx + 3, ty + 7 + dy), ink);
                    self.line_ink((tx + 3, ty + 7 + dy), (tx + 8, ty + dy), ink);
                }
            }
            self.draw_str(body.x + 18, y + 1, item, ink, Some(row));
        }
    }

    /// Dark dither for `value`, light for the rest, as in "About the Macintosh Finder". Both 0-1.
    pub fn bar(&mut self, r: Rect, value: f32) {
        let v = if value.is_nan() { 0.0 } else { value.clamp(0.0, 1.0) };
        self.frame(r);
        let inner = r.inset(1);
        self.fill(inner, Ink::Light);
        let done = (v * inner.w as f32).round() as i32;
        self.fill(Rect::new(inner.x, inner.y, done, inner.h), Ink::Dark);
    }

    /// Horizontal slider, 0-1.
    pub fn slider(&mut self, r: Rect, value: f32, focus: bool) {
        let v = if value.is_nan() { 0.0 } else { value.clamp(0.0, 1.0) };
        let track_y = r.y + r.h / 2 - 1;
        self.fill(Rect::new(r.x + 4, track_y, r.w - 8, 2), Ink::Black);
        let thumb = Rect::new(r.x + (v * (r.w - 12).max(0) as f32).round() as i32, r.y + 1, 12, r.h - 2);
        self.fill(thumb, Ink::White);
        self.frame(thumb);
        if focus {
            self.dotted(r.inset(-2), Ink::Black);
        }
    }

    /// Text box with an optional caret after `caret` characters.
    pub fn field(&mut self, r: Rect, text: &str, caret: Option<usize>) {
        self.fill(r, Ink::White);
        self.frame(r);
        let inner = Rect::new(r.x + 4, r.y + 1, r.w - 8, r.h - 2);
        self.text_in(inner, text, Align::Left);
        if let Some(n) = caret {
            let prefix: String = text.chars().take(n).collect();
            let cx = (inner.x + text_width(&prefix)).min(inner.x + inner.w - 1);
            self.fill(Rect::new(cx, r.y + (r.h - HEIGHT) / 2, 1, HEIGHT), Ink::Black);
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Button {
    pub default: bool,
    pub focus: bool,
    pub pressed: bool,
    /// Grey label.
    pub disabled: bool,
}

pub fn text_width(s: &str) -> i32 {
    s.chars().map(|c| font::glyph(c).advance).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ink_count(c: &Canvas) -> usize {
        c.px.iter().filter(|&&p| p == 1).count()
    }

    #[test]
    fn nasty_rects_never_panic() {
        let rects = [
            Rect::new(0, 0, 0, 0),
            Rect::new(-5, -5, 3, 3),
            Rect::new(10, 10, -4, -4),
            Rect::new(500, 300, 100, 100),
            Rect::new(i32::MIN / 4, i32::MIN / 4, 10, 10),
            Rect::new(i32::MAX / 4, 0, i32::MAX / 4, 1000),
            Rect::new(0, 0, 1, 1),
            Rect::new(-1000, 20, 5000, 1),
        ];
        for r in rects {
            let mut c = Canvas::new(120, 60);
            c.fill(r, Ink::Grey);
            c.fill(r, Ink::Invert);
            c.frame(r);
            c.line((-100_000, -3), (100_000, 90));
            c.text_in(r, "Nasty text that is too long", Align::Centre);
            c.panel(r);
            c.title_bar(r, "rpm", true);
            c.button(r, "OK", Button { default: true, focus: true, pressed: false, disabled: false });
            c.check(r, "Check", true, true);
            c.radio(r, "Radio", true, true);
            c.popup(r, "Balanced", true);
            c.menu(r, &["One", "Two"], Some(1), Some(0));
            c.bar(r, f32::NAN);
            c.slider(r, 2.0, true);
            c.field(r, "text", Some(99));
            c.text(r.x, r.y, "hi");
            let _ = Canvas::close_box(r);
        }
    }

    #[test]
    fn every_glyph_fits_its_advance() {
        for c in (32u8..=126).map(char::from).chain(['°', '…', '–', '×', '\u{1F600}']) {
            let g = font::glyph(c);
            for row in g.rows {
                for x in 0..16 {
                    if row & (1 << (15 - x)) != 0 {
                        assert!(x < g.advance - 1, "{c:?} ink at column {x}, advance {}", g.advance);
                    }
                }
            }
        }
    }

    #[test]
    fn digits_have_equal_advance() {
        let w = text_width("0");
        for c in '0'..='9' {
            assert_eq!(text_width(&c.to_string()), w, "digit {c}");
        }
    }

    #[test]
    fn text_returns_text_width() {
        let mut c = Canvas::new(300, 30);
        let s = "Profile: CPU 54°  GPU 36°";
        assert_eq!(c.text(4, 4, s), text_width(s));
    }

    #[test]
    fn text_in_cuts_inside_the_rect() {
        let r = Rect::new(10, 5, 60, 20);
        let mut c = Canvas::new(120, 40);
        c.text_in(r, "A long label that cannot fit", Align::Left);
        for y in 0..c.h {
            for x in 0..c.w {
                if c.px[(y * c.w + x) as usize] == 1 {
                    assert!(r.contains(x, y), "ink at {x},{y} outside {r:?}");
                }
            }
        }
    }

    #[test]
    fn invert_twice_restores() {
        let mut c = Canvas::new(40, 40);
        c.fill(Rect::new(3, 3, 20, 20), Ink::Dark);
        let before = c.px.clone();
        c.fill(Rect::new(-5, 0, 60, 60), Ink::Invert);
        c.fill(Rect::new(-5, 0, 60, 60), Ink::Invert);
        assert_eq!(c.px, before);
        assert!(ink_count(&c) > 0);
    }

    /// Writes an uncompressed 24-bit BMP, pixels doubled by `scale`.
    fn write_bmp(path: &str, c: &Canvas, scale: usize) {
        let (w, h) = (c.w as usize * scale, c.h as usize * scale);
        let row = (w * 3 + 3) & !3;
        let size = 54 + row * h;
        let mut out = Vec::with_capacity(size);
        out.extend(b"BM");
        out.extend((size as u32).to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(54u32.to_le_bytes());
        out.extend(40u32.to_le_bytes());
        out.extend((w as i32).to_le_bytes());
        out.extend((h as i32).to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(24u16.to_le_bytes());
        out.extend([0u8; 4]); // no compression
        out.extend(((row * h) as u32).to_le_bytes());
        out.extend([0u8; 8]); // resolution
        out.extend([0u8; 8]); // palette
        for r in 0..h {
            // Bottom-up rows.
            let sy = (h - 1 - r) / scale;
            for x in 0..w {
                let v = if c.px[sy * c.w as usize + x / scale] == 1 { 0 } else { 255 };
                out.extend([v, v, v]);
            }
            out.extend(std::iter::repeat_n(0u8, row - w * 3));
        }
        std::fs::create_dir_all("target").unwrap();
        std::fs::write(path, out).unwrap();
    }

    /// The test sheet: every control, every state, the character set, and a mock main window.
    fn sheet() -> Canvas {
        let mut c = Canvas::new(1100, 640);
        c.fill(Rect::new(0, 0, 1100, 640), Ink::White);

        // Mock main window, PLAN section 8, at (8, 8).
        let (ox, oy) = (8, 8);
        let win = Rect::new(ox, oy, 512, 400);
        c.title_bar(Rect::new(ox, oy, 512, 22), "rpm", true);
        c.fill(Rect::new(ox, oy + 22, 512, 378), Ink::White);
        c.frame(win);
        c.popup(Rect::new(ox + 10, oy + 30, 150, 22), "Balanced", false);
        c.text_in(Rect::new(ox + 260, oy + 30, 240, 22), "CPU 54°  GPU 36°", Align::Right);
        c.fill(Rect::new(ox + 1, oy + 60, 510, 1), Ink::Black);
        let fans = [
            ("CPU Fan", 0.5, "850 rpm", "50%"),
            ("Front", 0.3, "616 rpm", "30%"),
            ("Rear", 0.2, "1136 rpm", "20%"),
            ("Bottom 1", 0.0, "off", "0%"),
            ("Bottom 2", 0.0, "off", "0%"),
            ("GPU", 0.0, "off", "0%"),
        ];
        for (i, (name, v, rpm, pct)) in fans.iter().enumerate() {
            let y = oy + 66 + 20 * i as i32;
            let row = Rect::new(ox + 4, y, 504, 20);
            let sel = i == 1;
            if sel {
                c.fill(row, Ink::Invert);
            }
            let ink = if sel { Ink::Invert } else { Ink::Black };
            c.draw_str(ox + 12, y + 2, name, ink, Some(row));
            c.bar(Rect::new(ox + 120, y + 4, 200, 12), *v);
            c.draw_str(ox + 340, y + 2, rpm, ink, Some(row));
            c.draw_str(ox + 452, y + 2, pct, ink, Some(row));
        }
        c.fill(Rect::new(ox + 1, oy + 190, 510, 1), Ink::Black);

        // Curve: points, a hatched avoid band between 70 and 80 C, and a polyline.
        let g = Rect::new(ox + 60, oy + 200, 340, 100);
        c.frame(g);
        c.fill(Rect::new(g.x + 200, g.y + 1, 60, g.h - 2), Ink::Hatch);
        let pts = [(0, 0.0), (60, 0.2), (120, 0.35), (180, 0.55), (240, 0.8), (300, 1.0)];
        let at = |(x, y): (i32, f32)| (g.x + x, g.y + g.h - 4 - (y * (g.h - 8) as f32) as i32);
        for w in pts.windows(2) {
            c.line(at(w[0]), at(w[1]));
        }
        for p in pts {
            let (px, py) = at(p);
            c.fill(Rect::new(px - 3, py - 3, 7, 7), Ink::White);
            c.frame(Rect::new(px - 3, py - 3, 7, 7));
        }
        for (i, label) in ["100", "0"].iter().enumerate() {
            c.text(ox + 16, if i == 0 { g.y } else { g.y + g.h - 16 }, label);
        }
        for (i, label) in ["30", "50", "70", "90 °C"].iter().enumerate() {
            c.text(g.x + 20 + 80 * i as i32, g.y + g.h + 4, label);
        }
        c.fill(Rect::new(ox + 1, oy + 318, 510, 1), Ink::Black);

        let btn = |default| Button { default, ..Button::default() };
        c.button(Rect::new(ox + 16, oy + 334, 120, 22), "Calibrate...", btn(false));
        c.button(Rect::new(ox + 250, oy + 334, 80, 22), "Revert", btn(false));
        c.button(Rect::new(ox + 400, oy + 334, 80, 22), "Save", btn(true));
        c.text(ox + 16, oy + 370, "Drag points. Double-click adds. Delete removes.");

        // Right column: every control in every state.
        let x = 540;
        c.text(x, 8, "Buttons");
        let states = [
            ("normal", Button::default()),
            ("default", Button { default: true, ..Button::default() }),
            ("focus", Button { focus: true, ..Button::default() }),
            ("pressed", Button { pressed: true, ..Button::default() }),
            ("disabled", Button { disabled: true, ..Button::default() }),
            ("def+focus", Button { default: true, focus: true, ..Button::default() }),
        ];
        for (i, (label, st)) in states.iter().enumerate() {
            let col = (i % 3) as i32;
            let row = (i / 3) as i32;
            c.button(Rect::new(x + 4 + col * 120, 30 + row * 40, 96, 22), label, *st);
        }
        c.text(x, 120, "Check / radio");
        c.check(Rect::new(x + 4, 140, 110, 18), "On", true, false);
        c.check(Rect::new(x + 124, 140, 120, 18), "Off focus", false, true);
        c.radio(Rect::new(x + 4, 162, 110, 18), "On", true, false);
        c.radio(Rect::new(x + 124, 162, 120, 18), "Off focus", false, true);

        c.text(x, 190, "Popup / menu");
        c.popup(Rect::new(x + 4, 210, 150, 22), "Balanced", false);
        c.popup(Rect::new(x + 170, 210, 150, 22), "Quieter", true);
        c.menu(Rect::new(x + 4, 240, 150, 74), &["Cooler", "Balanced", "Quieter", "Fan Info"], Some(1), Some(2));

        c.text(x + 180, 250, "Slider");
        c.slider(Rect::new(x + 180, 268, 150, 18), 0.3, false);
        c.slider(Rect::new(x + 180, 290, 150, 18), 0.8, true);

        c.text(x, 330, "Bars");
        for (i, v) in [0.0, 0.25, 0.5, 0.75, 1.0].iter().enumerate() {
            c.bar(Rect::new(x + 4, 348 + 14 * i as i32, 150, 10), *v);
        }

        c.text(x + 180, 330, "Field");
        c.field(Rect::new(x + 180, 348, 150, 22), "Balanced", Some(4));
        c.field(Rect::new(x + 180, 378, 150, 22), "A long name that is cut", None);

        // Patterns, with an inverted swatch on grey.
        c.text(x, 420, "Patterns");
        let pats = [Ink::Black, Ink::Dark, Ink::Grey, Ink::Light, Ink::Hatch, Ink::White];
        for (i, p) in pats.iter().enumerate() {
            c.fill(Rect::new(x + 4 + 40 * i as i32, 440, 36, 24), *p);
            c.frame(Rect::new(x + 4 + 40 * i as i32, 440, 36, 24));
        }
        c.fill(Rect::new(x + 4, 470, 60, 20), Ink::Grey);
        c.fill(Rect::new(x + 14, 474, 40, 12), Ink::Invert);

        // Character set and pangram.
        let all: Vec<char> = (32u8..=126).map(char::from).collect();
        for (i, chunk) in all.chunks(32).enumerate() {
            let s: String = chunk.iter().collect();
            c.text(16, 430 + 20 * i as i32, &s);
        }
        c.text(16, 500, "The quick brown fox jumps over the lazy dog 0123456789");
        c.text(16, 520, "Il1 O0 rn m WW  ° … – ×  ");
        c.text(16, 540, "Ponytail ships a dull, lazy sheet of quiet fans.");
        c.text(16, 560, "[ ] { } ( ) < > = + - _ * / \\ ^ ~ ` @ # $ % & ?");
        c
    }

    #[test]
    fn fan_turns_and_repeats_after_one_blade() {
        let at = |turn: f32| {
            let mut c = Canvas::new(25, 25);
            c.fan(0, 0, 25, turn);
            c.px
        };
        assert_ne!(at(0.0), at(0.05));
        let differ = at(0.0).iter().zip(&at(1.0 / 7.0)).filter(|(a, b)| a != b).count();
        assert!(differ < 10, "{differ} pixels");
    }

    /// The program's icon is the fan of the window. After a change: `cargo test writes_icon -- --ignored`, then see
    /// `build.rs`.
    #[test]
    #[ignore = "writes assets/rpm.ico"]
    fn writes_icon() {
        let sizes = [16, 20, 24, 32, 40, 48, 64, 128, 256];
        let images = sizes.map(|n: i32| {
            // Large ones are small ones with big pixels, as everything in the window.
            let k = if n >= 128 { n / 64 } else { 1 };
            let mut c = Canvas::new(n / k, n / k);
            match n {
                16 => c.small_fan(0, 0),
                _ => c.fan(0, 0, n / k, 0.02),
            }
            let mut b: Vec<u8> = [40, n, 2 * n].iter().flat_map(|v| v.to_le_bytes()).collect();
            b.extend([1, 0, 32, 0]);
            b.resize(40, 0);
            for y in (0..n / k).rev().flat_map(|y| std::iter::repeat_n(y, k as usize)) {
                for x in (0..n / k).flat_map(|x| std::iter::repeat_n(x, k as usize)) {
                    let v = if c.px[(y * c.w + x) as usize] == 1 { 0 } else { 255 };
                    let corner = [0, c.w - 1].contains(&x) && [0, c.h - 1].contains(&y);
                    let outside = corner || (c.w >= 32 && corner_gap(Rect::new(0, 0, c.w, c.h), x, y));
                    let a = if outside { 0 } else { 255 };
                    b.extend([v, v, v, a]);
                }
            }
            // The old 1-bit mask, unused with alpha.
            b.resize(b.len() + ((n + 31) / 32 * 4 * n) as usize, 0);
            b
        });
        let mut out = vec![0, 0, 1, 0, sizes.len() as u8, 0];
        let mut at = 6 + 16 * sizes.len();
        for (n, b) in sizes.iter().zip(&images) {
            out.extend([*n as u8, *n as u8, 0, 0, 1, 0, 32, 0]);
            out.extend((b.len() as u32).to_le_bytes());
            out.extend((at as u32).to_le_bytes());
            at += b.len();
        }
        out.extend(images.concat());
        std::fs::write("assets/rpm.ico", out).unwrap();
    }

    #[test]
    fn writes_fan_sheet() {
        let mut c = Canvas::new(330, 110);
        for i in 0..8 {
            c.fan(4 + 30 * i, 4, 25, i as f32 / 56.0);
        }
        for (x, n) in [(46, 20), (70, 24), (98, 32), (134, 48), (186, 64), (254, 65)] {
            c.fan(x, 38, n, 0.02);
        }
        c.small_fan(4, 38);
        write_bmp("target/fan-sheet.bmp", &c, 4);
    }

    #[test]
    fn writes_ui_sheets() {
        let c = sheet();
        write_bmp("target/ui-sheet-1x.bmp", &c, 1);
        write_bmp("target/ui-sheet-2x.bmp", &c, 2);
    }
}
