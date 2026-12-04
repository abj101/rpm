//! The PC of My Rig in 3D, in one bit like the rest of the window. Ported from docs/mockups/my-rig.html, which the user
//! approved. Orthographic, with a depth and an id buffer, so that a click finds the fan in front. Only a picture:
//! nothing here reaches the model or the curves (docs/MY-RIG.md).

use super::draw::{Canvas, Ink, Rect, lit};
use crate::rig::{HALF, Place, Rig, Side, Slot, V3};
use std::f32::consts::TAU;

/// What to draw besides the PC itself.
pub struct Look<'a> {
    pub rig: &'a Rig,
    pub places: &'a [Place],         // from Rig::places
    pub turns: &'a [f32],            // angle of each place's fan in revolutions, same length
    pub lit: &'a [bool],             // selected: drawn inverted, same length
    pub arrows: &'a [bool],          // show where it blows, same length
    pub hover: Option<Slot>,         // the free slot under the mouse
    pub plus: bool,                  // show free slots (dotted 3D outline and a round + on top of everything)
    pub air: &'a [(&'a [V3], bool)], // trails, oldest point first; true is warm
}

/// The view, and what the last `draw` left for `pick` and `on_screen`. Buffers are kept between draws.
pub struct Scene {
    yaw: f32,
    pitch: f32,
    /// Rows of the view matrix: `dot(m[0], p)` is the sideways position of a point, `m[1]` the height, `m[2]` the
    /// depth (larger is nearer the viewer).
    m: [V3; 3],
    /// Canvas pixels per mm, and the canvas pixel of the middle of the PC.
    scale: f32,
    centre: (f32, f32),
    /// The area, clipped to the canvas. The buffers below have one entry per pixel of it.
    stage: Rect,
    depth: Vec<f32>,
    /// Index into `hits` plus one, 0 for nothing.
    id: Vec<u16>,
    /// Black or white, copied to the canvas at the end.
    ink: Vec<bool>,
    hits: Vec<Slot>,
    /// Free slots and the canvas pixel of their +.
    marks: Vec<(Slot, (i32, i32))>,
    /// Everything that does not move: the buffers after `still`, and what they show. It is a third of the work.
    kept: Option<(Rig, V3, V3, Rect)>,
    kept_depth: Vec<f32>,
    kept_id: Vec<u16>,
    kept_ink: Vec<bool>,
}

/// How a line is drawn. It shows if it is at most `bias` mm behind what is there, so that lines on a face show.
/// `dots` 0 is solid, else every `dots`th pixel.
#[derive(Clone, Copy)]
struct Pen {
    bias: f32,
    dots: usize,
    black: bool,
}

const EDGE: Pen = Pen { bias: 3.0, dots: 0, black: true };

fn add(a: V3, b: V3, k: f32) -> V3 {
    [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k]
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}

/// The two axes of a fan's face, for a fan that blows along `n`.
fn basis(n: V3) -> (V3, V3) {
    if n[0] != 0.0 {
        ([0.0, 0.0, 1.0], [0.0, 1.0, 0.0])
    } else if n[1] != 0.0 {
        ([1.0, 0.0, 0.0], [0.0, 0.0, 1.0])
    } else {
        ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0])
    }
}

/// The angle of (u, v) in turns, as `atan2(v, u) / TAU`, but a polynomial: 9 samples a pixel make `atan2` the
/// slow part of a draw. Its error is about 1e-5 of a turn, far less than a pixel of a blade's edge.
fn turns(u: f32, v: f32) -> f32 {
    let (ax, ay) = (u.abs(), v.abs());
    let (lo, hi) = (ax.min(ay), ax.max(ay));
    let t = if hi == 0.0 { 0.0 } else { lo / hi };
    let s = t * t;
    let a = t * (0.999_866 + s * (-0.330_299_5 + s * (0.180_141 + s * (-0.085_133 + s * 0.020_835_1))));
    let a = if ay > ax { std::f32::consts::FRAC_PI_2 - a } else { a };
    let a = if u < 0.0 { std::f32::consts::PI - a } else { a };
    (if v < 0.0 { -a } else { a }) / TAU
}

/// Whether a blade covers (u, v), from -1 to 1 across the face. As `Canvas::fan`, but the face that looks out
/// (`back`) has struts and a hub instead of blades.
fn blade(u: f32, v: f32, turn: f32, back: bool) -> bool {
    let d = (u * u + v * v).sqrt();
    if d > 0.94 {
        // The frame, which is only dots at the corners of the square.
        return (u.abs() - 0.84).hypot(v.abs() - 0.84) < 0.075;
    }
    if d > 0.9 {
        return true;
    }
    if back {
        if d < 0.36 {
            return d > 0.3 || d < 0.08;
        }
        let a = (u.abs() - v.abs()).abs() * 0.707;
        if a < 0.05 {
            return false;
        }
        if a < 0.1 {
            return true;
        }
    }
    if d < 0.28 {
        return d < 0.1;
    }
    if d < 0.35 {
        return true;
    }
    // Tips trail the roots, and blades get wider outwards.
    let o = (d - 0.28) / 0.62;
    let a = (turns(u, v) - turn + 0.11 * o) * 7.0;
    // Fraction of a blade. `rem_euclid` would be slower: it is a float remainder.
    a - a.floor() > 0.6 + 0.06 * o
}

/// Dark stripes of the cooler's fins, across the face.
fn stripe(v: f32) -> bool {
    (v * 20.0) % 1.0 < 0.45
}

impl Default for Scene {
    fn default() -> Self {
        Self::new()
    }
}

impl Scene {
    pub fn new() -> Self {
        Self {
            yaw: -0.62,
            pitch: 0.3,
            m: [[0.0; 3]; 3],
            scale: 0.0,
            centre: (0.0, 0.0),
            stage: Rect::new(0, 0, 0, 0),
            depth: Vec::new(),
            id: Vec::new(),
            ink: Vec::new(),
            hits: Vec::new(),
            marks: Vec::new(),
            kept: None,
            kept_depth: Vec::new(),
            kept_id: Vec::new(),
            kept_ink: Vec::new(),
        }
    }

    /// Turns the view by a drag, within the limits of docs/MY-RIG.md: 69 degrees to each side, 54 up and down.
    pub fn turn(&mut self, yaw: f32, pitch: f32) {
        self.yaw = (self.yaw + yaw).clamp(-1.2, 1.2);
        self.pitch = (self.pitch + pitch).clamp(-0.95, 0.95);
    }

    pub fn angles(&self) -> (f32, f32) {
        (self.yaw, self.pitch)
    }

    /// Draws into `area`, clipped to the canvas. Everything is drawn into the buffers first, so the canvas is only
    /// touched inside `area`.
    pub fn draw(&mut self, c: &mut Canvas, area: Rect, look: &Look) {
        let x0 = area.x.max(0);
        let y0 = area.y.max(0);
        let x1 = area.x.saturating_add(area.w).min(c.w);
        let y1 = area.y.saturating_add(area.h).min(c.h);
        self.stage = Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0));
        self.marks.clear();

        // The same for every case, so that a 120 mm fan is as big in each.
        let rig = look.rig;
        let dims = rig.case.dims();
        self.scale = (area.h as f32 - 34.0) / 650.0;
        self.centre = (area.x as f32 + area.w as f32 / 2.0 + 8.5, area.y as f32 + area.h as f32 / 2.0 + 2.0);
        let (ca, sa) = (self.yaw.cos(), self.yaw.sin());
        let (cb, sb) = (self.pitch.cos(), self.pitch.sin());
        self.m = [[ca, 0.0, sa], [sa * sb, cb, -ca * sb], [-sa * cb, sb, ca * cb]];
        // The bodies of the cooler and the card are the first two, whether there is a card or not.
        self.hits = vec![Slot::new(Side::Cooler, 0), Slot::new(Side::Card, 0)];
        if self.stage.w == 0 || self.stage.h == 0 {
            return;
        }
        let key = (rig.clone(), self.m[0], self.m[1], area);
        if self.kept.as_ref() == Some(&key) {
            self.depth.copy_from_slice(&self.kept_depth);
            self.id.copy_from_slice(&self.kept_id);
            self.ink.copy_from_slice(&self.kept_ink);
        } else {
            self.still(rig);
            self.kept = Some(key);
            self.kept_depth.clone_from(&self.depth);
            self.kept_id.clone_from(&self.id);
            self.kept_ink.clone_from(&self.ink);
        }

        for (i, p) in look.places.iter().enumerate().filter(|(_, p)| p.on) {
            let id = self.hit(p.slot);
            let turn = look.turns.get(i).copied().unwrap_or(0.0);
            let sel = look.lit.get(i).copied().unwrap_or(false);
            if p.slot.side == Side::Card {
                self.card_fan(p, turn, id, sel);
            } else {
                self.fan(p.pos, p.dir, p.size, turn, id, sel);
            }
        }

        // Its fans are below, so a selected card is black itself.
        if look.places.iter().zip(look.lit).any(|(p, &lit)| lit && p.slot.side == Side::Card) {
            self.ink.iter_mut().zip(&self.id).filter(|(_, id)| **id == 2).for_each(|(ink, _)| *ink = !*ink);
        }

        if look.plus {
            for p in look.places.iter().filter(|p| !p.on) {
                self.free_slot(p, look.hover == Some(p.slot));
                let at = self.on_screen(p.pos);
                self.marks.push((p.slot, at));
            }
        }
        let [l, h, w] = dims.map(|v| v / 2.0);
        self.case([l, h, w]);

        for trail in look.air {
            self.trail(trail.0, trail.1);
        }

        // Arrows and the + go over everything, so they are drawn last. Each arrow is only shown for the fans it marks.
        for (i, p) in look.places.iter().enumerate() {
            if p.on && look.arrows.get(i) == Some(&true) {
                self.arrow(p);
            }
        }
        if look.plus {
            for k in 0..self.marks.len() {
                let (slot, at) = self.marks[k];
                self.badge(at, look.hover == Some(slot));
            }
        }

        let (w, sw) = (c.w as usize, self.stage.w as usize);
        for (y, row) in self.ink.chunks(sw).enumerate() {
            let at = (self.stage.y as usize + y) * w + self.stage.x as usize;
            for (dst, &black) in c.px[at..at + sw].iter_mut().zip(row) {
                *dst = black as u8;
            }
        }
    }

    /// The PC without its fans and its edges.
    fn still(&mut self, rig: &Rig) {
        let n = (self.stage.w * self.stage.h) as usize;
        self.depth.clear();
        self.depth.resize(n, f32::MIN);
        self.id.clear();
        self.id.resize(n, 0);
        self.ink.clear();
        self.ink.resize(n, false);

        let dims = rig.case.dims();
        let [l, h, w] = dims.map(|v| v / 2.0);
        let parts = rig.parts();
        let [board_lo, board_hi] = parts.board;
        let top = board_hi[1];
        let bw = board_hi[0] - board_lo[0];
        let gy = rig.card_y();
        let iy = top - 158.0;
        let white = |_: u8, _: f32, _: f32, _: i32, _: i32| false;

        // Floor shadow, the back of the tray, and the bottom of the case, which shows from above.
        if self.pitch > 0.0 {
            self.quad(
                [-l - 25.0, -h - 15.0, -w - 25.0],
                [2.0 * l + 50.0, 0.0, 0.0],
                [0.0, 0.0, 2.0 * w + 50.0],
                0,
                |_, _, x, y, _| lit(Ink::Grey, x, y),
            );
        }
        self.quad([-l, -h, -w], [2.0 * l, 0.0, 0.0], [0.0, 2.0 * h, 0.0], 0, |_, _, x, y, _| lit(Ink::Light, x, y));
        // The mesh of the back and the top, each lighter than the tray and a bit different. Only their insides: from
        // outside they are see-through.
        const MESH: u16 = u16::MAX;
        if self.m[2][0] > 0.0 {
            self.quad([-l, -h, -w], [0.0, 2.0 * h, 0.0], [0.0, 0.0, 2.0 * w], MESH, |_, _, x, y, _| {
                y % 2 == 0 && (x + y) % 4 == 0
            });
        }
        if self.pitch < 0.0 {
            self.quad([-l, h, -w], [2.0 * l, 0.0, 0.0], [0.0, 0.0, 2.0 * w], MESH, |_, _, x, y, _| {
                y % 4 == 0 && x % 2 == 0
            });
        }
        // It hides nothing, so that the air that leaves still shows behind it.
        for (id, depth) in self.id.iter_mut().zip(&mut self.depth).filter(|(id, _)| **id == MESH) {
            (*id, *depth) = (0, f32::MIN);
        }
        // The feet go first and stay below the bottom, which then covers them from above.
        for x in [-l + 22.0, l - 54.0] {
            for z in [-w + 20.0, w - 20.0] {
                self.foot([x, -h - 1.0, z]);
            }
        }
        if self.pitch > 0.0 {
            self.quad([-l, -h, -w], [2.0 * l, 0.0, 0.0], [0.0, 0.0, 2.0 * w], 0, |_, _, _, _, _| false);
        }

        // Motherboard, with the memory sticks. They start beside the cooler, not under it.
        self.cube(board_lo, board_hi, 0, white);
        let (sticks, x0) = if bw > 200.0 { (4, 176.0) } else { (2, 150.0) };
        for i in 0..sticks {
            let x = board_lo[0] + x0 + i as f32 * 10.0;
            self.cube([x, top - 143.0, board_hi[2]], [x + 5.0, top - 10.0, board_hi[2] + 32.0], 0, |_, _, v, _, _| {
                v > 0.8
            });
        }

        // The card's slot, which the card hides. Then the SSD: a label, and a gold edge.
        let x = board_lo[0] + 60.0;
        self.cube([x, gy - 4.0, board_hi[2]], [x + 89.0, gy + 4.0, board_hi[2] + 11.0], 0, |_, _, _, _, _| true);
        self.cube(parts.ssd[0], parts.ssd[1], 0, |f, u, v, _, _| {
            f == 0 && (u < 0.06 || ((0.2..0.45).contains(&u) || (0.55..0.8).contains(&u)) && (0.2..0.8).contains(&v))
        });

        // The back. The cover is always there. The ports in their shield only when the back faces the viewer.
        self.cube([-l + 6.0, iy, -w + 10.0], [-l + 46.0, top - 3.0, -w + 54.0], 0, white);
        if self.m[2][0] < 0.0 {
            let x = -l - 1.0;
            self.port([x, iy, -w + 4.0], top - 3.0 - iy, 54.0, false);
            // Two wide ones, three pairs of USB, and the sound.
            let step = (top - 3.0 - iy - 8.0) / 6.0;
            for i in 0..6 {
                let y = iy + 8.0 + i as f32 * step;
                let z = -w + 12.0;
                match i {
                    0 => (0..3).for_each(|k| self.port([x, y + 2.0, z + 13.5 * k as f32], 10.0, 10.0, true)),
                    2 | 5 => self.port([x, y, z], step - 8.0, 37.0, false),
                    _ => (0..2).for_each(|k| self.port([x, y, z + 20.0 * k as f32], step - 8.0, 17.0, true)),
                }
            }
            if let Some([lo, _]) = parts.card {
                // One bracket with four ports above and a grille below, joined to the card right behind it.
                let (y, z) = (gy - 27.0, lo[2]);
                self.port([x, y, z], 36.0, 112.0, false);
                for i in 0..4 {
                    self.port([x - 1.0, y + 22.0, z + 7.0 + 26.0 * i as f32], 10.0, 19.0, true);
                }
                self.quad([x - 1.0, y + 4.0, z + 8.0], [0.0, 13.0, 0.0], [0.0, 0.0, 96.0], 0, |_, v, _, _, _| {
                    (v * 12.0) % 1.0 < 0.5
                });
            }
        }

        // Cooler, from the board up: the socket, the flat CPU, the cold plate, four heat pipes, and the fins in a box of
        // the cooler's size. The pipes end in the top fin. Clicking the fins selects the cooler.
        let [cool_lo, cool_hi] = parts.cooler;
        let (kx, ky) = ((cool_lo[0] + cool_hi[0]) / 2.0, (cool_lo[1] + cool_hi[1]) / 2.0);
        let mut z = board_hi[2];
        for (half, thick, black) in [(36.0, 3.0, false), (27.0, 4.0, true), (22.0, 9.0, false)] {
            self.cube([kx - half, ky - half, z], [kx + half, ky + half, z + thick], 0, |_, _, _, _, _| black);
            z += thick;
        }
        for i in 0..4 {
            let y = ky - 18.0 + 12.0 * i as f32;
            self.cube([kx - 4.0, y - 3.0, z], [kx + 4.0, y + 3.0, cool_lo[2]], 0, white);
        }
        // Fins are flat plates, one above the other. From the side they are lines, from above one plate.
        self.cube(cool_lo, cool_hi, 1, |f, u, v, _, _| match f {
            0 => (0..4).any(|i| (u - 0.5).hypot((v - 0.2 - 0.2 * i as f32) * 2.5) < 0.1),
            _ => stripe(v),
        });

        if let Some([lo, hi]) = parts.card {
            // Below the backplate is the shroud. Its long side has two dark openings. The far end of the
            // backplate is open above the last fan.
            let len = hi[0] - lo[0];
            self.cube(lo, hi, 2, |f, u, v, x, y| match f {
                0 if v > 0.86 => true,
                0 => {
                    // Slanted ends, mirrored about the middle.
                    let at = (u - 0.5).abs() * len + (v - 0.5) * 24.0;
                    (0.22..0.62).contains(&v) && at > 22.0 && at < len / 2.0 - 14.0 && lit(Ink::Grey, x, y)
                }
                1 => false,
                _ if u > 0.74 && u < 0.95 && v > 0.14 && v < 0.86 => (u * len / 7.0) % 1.0 < 0.5,
                _ => (0.05..0.7).contains(&u) && (0.12..0.88).contains(&v) && lit(Ink::Grey, x, y),
            });
            // Power socket.
            let x = lo[0] + 0.62 * len;
            self.cube([x, hi[1] - 12.0, hi[2]], [x + 18.0, hi[1] - 2.0, hi[2] + 5.0], 2, |_, _, _, _, _| true);
        }
    }

    /// What was drawn at this canvas pixel in the last `draw`. A free slot's + or middle first, then a fan or a body.
    pub fn pick(&self, x: i32, y: i32) -> Option<Slot> {
        let d2 = |(u, v): (i32, i32)| (u - x).pow(2) + (v - y).pow(2);
        if let Some(&(slot, _)) = self.marks.iter().find(|m| d2(m.1) < 81) {
            return Some(slot);
        }
        if self.stage.contains(x, y) {
            let id = self.id[self.at(x, y)];
            if id > 0 {
                return Some(self.hits[id as usize - 1]);
            }
        }
        self.marks.iter().filter(|m| d2(m.1) < 400).min_by_key(|m| d2(m.1)).map(|m| m.0)
    }

    fn pr(&self, p: V3) -> V3 {
        [
            self.centre.0 + self.scale * dot(self.m[0], p),
            self.centre.1 - self.scale * dot(self.m[1], p),
            dot(self.m[2], p),
        ]
    }

    /// Where a point of the PC was in the last `draw`, in canvas pixels.
    pub fn on_screen(&self, p: V3) -> (i32, i32) {
        let q = self.pr(p);
        (q[0].floor() as i32, q[1].floor() as i32)
    }

    fn at(&self, x: i32, y: i32) -> usize {
        ((y - self.stage.y) * self.stage.w + x - self.stage.x) as usize
    }

    fn hit(&mut self, slot: Slot) -> u16 {
        self.hits.push(slot);
        self.hits.len() as u16
    }

    fn put(&mut self, x: i32, y: i32, black: bool) {
        if self.stage.contains(x, y) {
            let at = self.at(x, y);
            self.ink[at] = black;
        }
    }

    /// A parallelogram from `o` along `eu` and `ev`. `shade(u, v, x, y, g)` gives black or not, where u and v run from
    /// 0 to 1 along the edges, and `g` is how they change per pixel (du/dx, dv/dx, du/dy, dv/dy).
    fn quad(&mut self, o: V3, eu: V3, ev: V3, id: u16, shade: impl Fn(f32, f32, i32, i32, [f32; 4]) -> bool) {
        let a = self.pr(o);
        let b = self.pr(add(o, eu, 1.0));
        let c = self.pr(add(o, ev, 1.0));
        let (ux, uy, vx, vy) = (b[0] - a[0], b[1] - a[1], c[0] - a[0], c[1] - a[1]);
        let det = ux * vy - uy * vx;
        if det.abs() < 2.0 {
            return;
        }
        let inv = 1.0 / det;
        let xs = [a[0], b[0], c[0], b[0] + vx];
        let ys = [a[1], b[1], c[1], b[1] + vy];
        let xa = (xs.into_iter().fold(f32::INFINITY, f32::min).floor() as i32).max(self.stage.x);
        let xb = (xs.into_iter().fold(f32::NEG_INFINITY, f32::max) as i32).min(self.stage.x + self.stage.w - 1);
        let ya = (ys.into_iter().fold(f32::INFINITY, f32::min).floor() as i32).max(self.stage.y);
        let yb = (ys.into_iter().fold(f32::NEG_INFINITY, f32::max) as i32).min(self.stage.y + self.stage.h - 1);
        for y in ya..=yb {
            for x in xa..=xb {
                let (dx, dy) = (x as f32 + 0.5 - a[0], y as f32 + 0.5 - a[1]);
                let u = (dx * vy - dy * vx) * inv;
                let v = (dy * ux - dx * uy) * inv;
                if !(0.0..1.0).contains(&u) || !(0.0..1.0).contains(&v) {
                    continue;
                }
                let z = a[2] + u * (b[2] - a[2]) + v * (c[2] - a[2]);
                let at = self.at(x, y);
                // Nearer is larger, so a face behind what is drawn is not shaded.
                if z < self.depth[at] {
                    continue;
                }
                self.depth[at] = z;
                self.id[at] = id;
                self.ink[at] = shade(u, v, x, y, [vy * inv, -uy * inv, -vx * inv, ux * inv]);
            }
        }
    }

    /// One line, `(dx, dy)` pixels off, so that a halo can be drawn around one.
    fn stroke(&mut self, a: V3, b: V3, pen: Pen, (dx, dy): (i32, i32)) {
        let (p, q) = (self.pr(a), self.pr(b));
        let n = (p[0] - q[0]).abs().max((p[1] - q[1]).abs()).round().max(1.0) as i32;
        for i in 0..=n {
            if pen.dots > 0 && !(i as usize).is_multiple_of(pen.dots) {
                continue;
            }
            let t = i as f32 / n as f32;
            let x = (p[0] + (q[0] - p[0]) * t).floor() as i32 + dx;
            let y = (p[1] + (q[1] - p[1]) * t).floor() as i32 + dy;
            let z = p[2] + (q[2] - p[2]) * t + pen.bias;
            if self.stage.contains(x, y) {
                let at = self.at(x, y);
                if z >= self.depth[at] {
                    self.ink[at] = pen.black;
                }
            }
        }
    }

    fn line(&mut self, a: V3, b: V3) {
        self.stroke(a, b, EDGE, (0, 0));
    }

    /// White one pixel out in each direction, so that a line shows on a dark PC.
    fn halo(&mut self, a: V3, b: V3, bias: f32) {
        for off in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
            self.stroke(a, b, Pen { bias, dots: 0, black: false }, off);
        }
    }

    /// The edges of the case. The three at its far corner are dotted: with all alike, the eye may take the far corner
    /// for the near one, and the case seems to turn inside out.
    fn case(&mut self, half: V3) {
        for k in 0..3 {
            let (i, j) = ((k + 1) % 3, (k + 2) % 3);
            for (si, sj) in [(-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)] {
                let mut a = half;
                a[i] *= si;
                a[j] *= sj;
                let mut b = a;
                b[k] = -b[k];
                // Both faces that meet here look away from the viewer.
                let far = self.m[2][i] * si < 0.0 && self.m[2][j] * sj < 0.0;
                self.stroke(a, b, Pen { dots: if far { 3 } else { 0 }, ..EDGE }, (0, 0));
            }
        }
    }

    /// A box with its edges black. `shade(face, u, v, x, y)`: face 0 is across z, 1 across x, 2 across y.
    fn cube(&mut self, lo: V3, hi: V3, id: u16, shade: impl Fn(u8, f32, f32, i32, i32) -> bool) {
        let [a, b, c] = lo;
        let [d, e, f] = hi;
        let (dx, dy, dz) = ([d - a, 0.0, 0.0], [0.0, e - b, 0.0], [0.0, 0.0, f - c]);
        let z = |u, v, x, y, _| shade(0, u, v, x, y);
        let s = |u, v, x, y, _| shade(1, u, v, x, y);
        let t = |u, v, x, y, _| shade(2, u, v, x, y);
        self.quad([a, b, c], dx, dy, id, z);
        self.quad([a, b, f], dx, dy, id, z);
        self.quad([a, b, c], dy, dz, id, s);
        self.quad([d, b, c], dy, dz, id, s);
        self.quad([a, b, c], dx, dz, id, t);
        self.quad([a, e, c], dx, dz, id, t);
        for y in [b, e] {
            for z in [c, f] {
                self.line([a, y, z], [d, y, z]);
            }
        }
        for x in [a, d] {
            for z in [c, f] {
                self.line([x, b, z], [x, e, z]);
            }
            for y in [b, e] {
                self.line([x, y, c], [x, y, f]);
            }
        }
    }

    /// A black foot, 14 mm high: a pill seen from below, with straight walls. Drawn as points closer than pixels, which
    /// is enough for something this small that is kept between draws.
    fn foot(&mut self, at: V3) {
        const LEN: i32 = 32;
        const R: i32 = 10;
        for x in -R..=LEN + R {
            for z in -R..=R {
                let end = (x - x.clamp(0, LEN)) as f32;
                if end.hypot(z as f32) > R as f32 {
                    continue;
                }
                for y in 0..=13 {
                    let q = self.pr(add(at, [x as f32, -y as f32, z as f32], 1.0));
                    let (px, py) = (q[0].floor() as i32, q[1].floor() as i32);
                    if self.stage.contains(px, py) {
                        let i = self.at(px, py);
                        self.ink[i] = true;
                        // From above, the bottom is drawn over it whatever the depths: those of points are too rough.
                        // From below, nothing is nearer.
                        if self.pitch <= 0.0 {
                            self.depth[i] = self.depth[i].max(q[2]);
                        }
                    }
                }
            }
        }
    }

    /// The back of a port, a slot in the back plate: a box seen from its open side, as a frame.
    fn port(&mut self, at: V3, h: f32, w: f32, black: bool) {
        let [x, y, z] = at;
        let q = [[y, z], [y + h, z], [y + h, z + w], [y, z + w]].map(|[a, b]| [x, a, b]);
        self.quad(q[0], [0.0, h, 0.0], [0.0, 0.0, w], 0, |_, _, _, _, _| black);
        for i in 0..4 {
            self.line(q[i], q[(i + 1) % 4]);
        }
    }

    /// A fan, 25 mm thick. Blades on the side it takes air from, struts and hub on the side it blows to. `sel` turns
    /// the face and its frame to black, so that a selected fan stands out.
    fn fan(&mut self, c: V3, n: V3, size: f32, turn: f32, id: u16, sel: bool) {
        let (u, v) = basis(n);
        let h = size / 2.0;
        let face = |s: f32| add(add(add(c, n, s * HALF), u, -h), v, -h);
        let hand = dot(cross(u, v), n).signum();
        // The face nearer the viewer is drawn first: the other one then fails the depth test and is never shaded.
        let order = if self.m[2][0] * n[0] + self.m[2][1] * n[1] + self.m[2][2] * n[2] > 0.0 {
            [1.0, -1.0]
        } else {
            [-1.0, 1.0]
        };
        for s in order {
            let back = s > 0.0;
            self.quad(face(s), u.map(|k| k * size), v.map(|k| k * size), id, |a, b, _, _, g| {
                // Nine samples a pixel, so that a blade's edge gives grey and the fan turns smoothly. Stops as soon as
                // the majority is known.
                let mut hits = 0;
                for k in 0..9 {
                    let ex = ((k % 3) as f32 - 1.0) / 3.0;
                    let ey = ((k / 3) as f32 - 1.0) / 3.0;
                    let pa = (a + ex * g[0] + ey * g[2]) * 2.0 - 1.0;
                    let pb = ((b + ex * g[1] + ey * g[3]) * 2.0 - 1.0) * hand;
                    hits += blade(pa, pb, -turn, back) as u32;
                    if hits > 4 || k as u32 + 1 - hits > 4 {
                        break;
                    }
                }
                (hits > 4) != sel
            });
        }
        let a = face(-1.0);
        let thick = n.map(|k| k * 2.0 * HALF);
        let (us, vs) = (u.map(|k| k * size), v.map(|k| k * size));
        for (p, eu, ev) in [(a, us, thick), (add(a, v, size), us, thick), (a, vs, thick), (add(a, u, size), vs, thick)]
        {
            self.quad(p, eu, ev, id, |_, _, _, _, _| sel);
        }
        let corners = |s: f32| {
            let p = face(s);
            [p, add(p, u, size), add(add(p, u, size), v, size), add(p, v, size)]
        };
        let (p, q) = (corners(-1.0), corners(1.0));
        for i in 0..4 {
            let j = (i + 1) % 4;
            self.line(p[i], p[j]);
            self.line(q[i], q[j]);
            self.line(p[i], q[i]);
        }
    }

    /// A fan of the card: only blades in a round opening of its shroud, level with the bottom.
    fn card_fan(&mut self, p: &Place, turn: f32, id: u16, sel: bool) {
        if dot(self.m[2], p.dir) >= 0.0 {
            return;
        }
        let (u, v) = basis(p.dir);
        let half = p.size / 2.0;
        let o = add(add(add(p.pos, p.dir, -HALF), u, -half), v, -half);
        let hand = dot(cross(u, v), p.dir).signum();
        self.quad(o, u.map(|k| k * p.size), v.map(|k| k * p.size), id, |a, b, x, y, _| {
            let (a, b) = (a * 2.0 - 1.0, (b * 2.0 - 1.0) * hand);
            let black = if a.hypot(b) > 0.94 { lit(Ink::Grey, x, y) } else { blade(a, b, -turn, false) };
            black != sel
        });
    }

    /// A free slot: a dotted outline, solid when hovered. Its + is drawn over everything, later.
    fn free_slot(&mut self, p: &Place, hover: bool) {
        let (u, v) = basis(p.dir);
        let r = p.size / 2.0 - 2.0;
        let corner = |t: f32, i: usize| {
            let (a, b) = [(-r, -r), (r, -r), (r, r), (-r, r)][i];
            add(add(add(p.pos, p.dir, t), u, a), v, b)
        };
        let pen = Pen { bias: 4.0, dots: if hover { 0 } else { 2 }, black: true };
        for i in 0..4 {
            let j = (i + 1) % 4;
            let (a, b) = (corner(-12.0, i), corner(12.0, i));
            self.stroke(a, corner(-12.0, j), pen, (0, 0));
            self.stroke(b, corner(12.0, j), pen, (0, 0));
            self.stroke(a, b, pen, (0, 0));
        }
    }

    /// A round + with a black ring: white on black when hovered.
    fn badge(&mut self, (x, y): (i32, i32), on: bool) {
        for j in -7i32..=7 {
            for i in -7i32..=7 {
                let d = i * i + j * j;
                if d < 56 {
                    let plus = (i.abs() < 4 && j == 0) || (j.abs() < 4 && i == 0);
                    self.put(x + i, y + j, d > 38 || (on ^ plus));
                }
            }
        }
    }

    /// Where a fan blows: a thick arrow with a white halo, seen over everything.
    fn arrow(&mut self, p: &Place) {
        let (u, _) = basis(p.dir);
        let n = p.dir;
        // The card's fans blow into it, so their arrows end where the air goes in.
        let from = if p.slot.side == Side::Card { -82.0 } else { 16.0 };
        let (a, b) = (add(p.pos, n, from), add(p.pos, n, from + 66.0));
        let wing = add(b, n, -24.0);
        let heads = [(a, b), (b, add(wing, u, 16.0)), (b, add(wing, u, -16.0))];
        let pen = Pen { bias: 400.0, dots: 0, black: true };
        for (s, e) in heads {
            for k in [-5.0, 0.0, 5.0] {
                self.halo(add(s, u, k), add(e, u, k), 400.0);
            }
        }
        for k in [-2.0, 0.0, 2.0] {
            self.stroke(add(a, u, k), add(b, u, k), pen, (0, 0));
        }
        for k in [-1.0, 1.0] {
            for w in 0..3 {
                self.stroke(b, add(add(b, n, -22.0 - w as f32), u, k * 16.0), pen, (0, 0));
            }
        }
    }

    /// Air as a sketch: a line with a halo that thins out towards its end. Warm air is dashed.
    fn trail(&mut self, t: &[V3], warm: bool) {
        for s in t.windows(2) {
            self.halo(s[0], s[1], 1.0);
        }
        let n = t.len();
        for (i, s) in t.windows(2).enumerate() {
            // Counted from the head, so that the gaps move with the air.
            let k = n - i;
            let ink = if warm { k % 5 > 1 } else { k * 3 < n * 2 || k.is_multiple_of(2) };
            if ink {
                self.stroke(s[0], s[1], Pen { bias: 1.0, ..EDGE }, (0, 0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::draw::write_bmp;
    use super::*;
    use crate::rig::Case;
    use std::time::Instant;

    /// A PC with `walls` fans on each wall, `cooler` on the cooler and `card` on the graphics card.
    fn rig(case: Case, walls: u8, cooler: u8, card: u8) -> Rig {
        let mut r = Rig { case, ..Rig::default() };
        r.set_case(case);
        for s in Side::WALLS {
            r.set_count(s, walls);
        }
        r.set_count(Side::Cooler, cooler);
        r.set_count(Side::Card, card);
        r
    }

    /// Everything one picture needs, as the window gives it.
    struct Pic {
        rig: Rig,
        places: Vec<Place>,
        turns: Vec<f32>,
        lit: Vec<bool>,
        arrows: Vec<bool>,
        hover: Option<Slot>,
        plus: bool,
        air: Vec<(Vec<V3>, bool)>,
    }

    impl Pic {
        fn new(rig: Rig) -> Self {
            let places = rig.places("card");
            let n = places.len();
            Self {
                rig,
                turns: (0..n).map(|i| i as f32 * 0.07).collect(),
                lit: vec![false; n],
                arrows: vec![false; n],
                hover: None,
                plus: false,
                air: Vec::new(),
                places,
            }
        }
    }

    fn draw(s: &mut Scene, c: &mut Canvas, area: Rect, p: &Pic) {
        let air: Vec<(&[V3], bool)> = p.air.iter().map(|(t, warm)| (t.as_slice(), *warm)).collect();
        let look = Look {
            rig: &p.rig,
            places: &p.places,
            turns: &p.turns,
            lit: &p.lit,
            arrows: &p.arrows,
            hover: p.hover,
            plus: p.plus,
            air: &air,
        };
        s.draw(c, area, &look);
    }

    /// Turns to an absolute view, as far as the limits allow.
    fn view(s: &mut Scene, yaw: f32, pitch: f32) {
        let (y, p) = s.angles();
        s.turn(yaw - y, pitch - p);
    }

    fn free_slots(p: &Pic) -> Vec<Place> {
        p.places.iter().filter(|q| !q.on).cloned().collect()
    }

    #[test]
    fn nothing_is_painted_outside_the_area() {
        let area = Rect::new(1, 144, 510, 300);
        for case in Case::ALL {
            let mut layouts =
                [Pic::new(rig(case, 3, 2, 3)), Pic::new(rig(case, 0, 1, 0)), Pic::new(rig(case, 1, 1, 1))];
            layouts[0].plus = true;
            layouts[0].hover = free_slots(&layouts[0]).first().map(|p| p.slot);
            layouts[0].lit[0] = true;
            layouts[0].arrows[0] = true;
            layouts[0].air = vec![(vec![[0.0, 0.0, 0.0], [40.0, 20.0, -20.0], [90.0, 30.0, -30.0]], true)];
            layouts[1].plus = true;
            layouts[2].air = vec![(vec![[-100.0, -40.0, 0.0], [-60.0, 0.0, 30.0], [-20.0, 40.0, 60.0]], false)];
            for pic in &layouts {
                let mut c = Canvas::new(512, 472);
                let mut s = Scene::new();
                for i in 0..200 {
                    let yaw = -1.2 + 2.4 * (i % 10) as f32 / 9.0;
                    let pitch = -0.95 + 1.9 * (i / 10) as f32 / 19.0;
                    view(&mut s, yaw, pitch);
                    for (k, px) in c.px.iter_mut().enumerate() {
                        *px = (k % 3 == 0) as u8;
                    }
                    let before = c.px.clone();
                    draw(&mut s, &mut c, area, pic);
                    for y in 0..c.h {
                        for x in 0..c.w {
                            let at = (y * c.w + x) as usize;
                            assert!(area.contains(x, y) || c.px[at] == before[at], "{case:?} {yaw} {pitch}: {x},{y}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn odd_areas_and_short_slices_do_not_panic() {
        let areas = [
            Rect::new(0, 0, 0, 0),
            Rect::new(10, 10, -5, -5),
            Rect::new(5, 5, 1, 1),
            Rect::new(-100, 400, 300, 300),
            Rect::new(500, 460, 100, 100),
            Rect::new(100, 100, 510, 190),
            Rect::new(-50, -50, 40, 40),
        ];
        let mut s = Scene::new();
        let pic = Pic::new(rig(Case::Matx, 3, 2, 3));
        for area in areas {
            let mut c = Canvas::new(512, 472);
            let before = c.px.clone();
            draw(&mut s, &mut c, area, &pic);
            for (k, px) in c.px.iter().enumerate() {
                let (x, y) = (k as i32 % c.w, k as i32 / c.w);
                assert!(area.contains(x, y) || *px == before[k], "{area:?}: {x},{y}");
            }
        }
        // Short slices: the missing entries count as no, no turn and no arrow.
        let r = rig(Case::Atx, 3, 2, 3);
        let places = r.places("card");
        let look = Look {
            rig: &r,
            places: &places,
            turns: &[],
            lit: &[true],
            arrows: &[],
            hover: None,
            plus: true,
            air: &[(&[], true)],
        };
        let mut c = Canvas::new(512, 472);
        s.draw(&mut c, Rect::new(1, 144, 510, 300), &look);
        assert!(s.pick(0, 0).is_none());
    }

    #[test]
    fn pick_finds_the_fan_in_front() {
        let mut s = Scene::new();
        let pic = Pic::new(rig(Case::Atx, 3, 2, 3));
        let mut c = Canvas::new(512, 472);
        let area = Rect::new(1, 144, 510, 300);
        draw(&mut s, &mut c, area, &pic);
        let depth = |s: &Scene, p: V3| s.pr(p)[2];
        let nearest = pic.places.iter().filter(|p| p.on).max_by(|a, b| depth(&s, a.pos).total_cmp(&depth(&s, b.pos)));
        let nearest = nearest.expect("a fan");
        let (x, y) = s.on_screen(nearest.pos);
        assert_eq!(s.pick(x, y), Some(nearest.slot));
    }

    #[test]
    fn a_fan_behind_another_is_not_picked_through_it() {
        // Two fans facing the viewer, one in front of the other: the middle of the back one is under the front one.
        let fan = |x: f32, i: u8| Place {
            slot: Slot::new(Side::Front, i),
            pos: [x, 0.0, 0.0],
            dir: [-1.0, 0.0, 0.0],
            size: 120.0,
            on: true,
            fan: String::new(),
        };
        let places = [fan(30.0, 0), fan(0.0, 1)];
        let rig = Rig { card_fans: 0, ..Rig::default() };
        let look =
            Look { rig: &rig, places: &places, turns: &[], lit: &[], arrows: &[], hover: None, plus: false, air: &[] };
        let mut s = Scene::new();
        s.draw(&mut Canvas::new(512, 472), Rect::new(1, 144, 510, 300), &look);
        let (x, y) = s.on_screen(places[1].pos);
        assert_eq!(s.pick(x, y), Some(places[0].slot));
        let (x, y) = s.on_screen(places[0].pos);
        assert_eq!(s.pick(x, y), Some(places[0].slot));
    }

    #[test]
    fn a_free_slot_plus_wins_over_a_fan() {
        // A free slot in front of a fan: its + is drawn over the fan.
        let place = |x: f32, slot: Slot, on: bool| Place {
            slot,
            pos: [x, 0.0, 0.0],
            dir: [-1.0, 0.0, 0.0],
            size: 120.0,
            on,
            fan: String::new(),
        };
        let places = [place(0.0, Slot::new(Side::Front, 0), true), place(30.0, Slot::new(Side::Front, 1), false)];
        let rig = Rig::default();
        let look =
            Look { rig: &rig, places: &places, turns: &[], lit: &[], arrows: &[], hover: None, plus: true, air: &[] };
        let mut s = Scene::new();
        s.draw(&mut Canvas::new(512, 472), Rect::new(1, 144, 510, 300), &look);
        let (x, y) = s.on_screen(places[1].pos);
        assert_ne!(s.id[s.at(x, y)], 0, "the + should lie over the fan");
        assert_eq!(s.pick(x, y), Some(places[1].slot));
    }

    #[test]
    fn clicking_the_cooler_and_the_card_gives_their_group() {
        let mut s = Scene::new();
        let pic = Pic::new(rig(Case::Atx, 1, 1, 1));
        let mut c = Canvas::new(512, 472);
        draw(&mut s, &mut c, Rect::new(1, 144, 510, 300), &pic);
        let parts = pic.rig.parts();
        for (lo, hi, group) in [(parts.cooler[0], parts.cooler[1], Slot::new(Side::Cooler, 0)), {
            let [lo, hi] = parts.card.expect("a card");
            (lo, hi, Slot::new(Side::Card, 0))
        }] {
            let mut hit = false;
            for i in 1..6 {
                for j in 1..6 {
                    let p = [0, 1, 2].map(|k| lo[k] + (hi[k] - lo[k]) * [i, j, 3][k] as f32 / 6.0);
                    let (x, y) = s.on_screen(p);
                    hit |= s.pick(x, y) == Some(group);
                }
            }
            assert!(hit, "{group:?}");
        }
    }

    #[test]
    fn air_trails_are_drawn() {
        let area = Rect::new(1, 144, 510, 300);
        let mut pic = Pic::new(rig(Case::Atx, 2, 1, 0));
        let mut plain = Canvas::new(512, 472);
        draw(&mut Scene::new(), &mut plain, area, &pic);
        pic.air = vec![((0..30).map(|i| [150.0 + 4.0 * i as f32, 0.0, 0.0]).collect(), false)];
        let mut with = Canvas::new(512, 472);
        let mut s = Scene::new();
        draw(&mut s, &mut with, area, &pic);
        let changed = plain.px.iter().zip(&with.px).filter(|(a, b)| a != b).count();
        println!("air changed {changed} pixels, stage {:?}", s.stage);
        assert!(changed > 20, "{changed}");
    }

    #[test]
    fn turning_stays_within_its_limits() {
        let mut s = Scene::new();
        assert_eq!(s.angles(), (-0.62, 0.3));
        s.turn(10.0, 10.0);
        assert_eq!(s.angles(), (1.2, 0.95));
        s.turn(-10.0, -10.0);
        assert_eq!(s.angles(), (-1.2, -0.95));
    }

    #[test]
    fn the_outside_of_the_front_fans_is_visible_from_the_left() {
        let pic = Pic::new(rig(Case::Atx, 3, 1, 0));
        for yaw in [-0.62, -1.0] {
            let mut s = Scene::new();
            view(&mut s, yaw, 0.3);
            let mut c = Canvas::new(512, 472);
            draw(&mut s, &mut c, Rect::new(1, 144, 510, 300), &pic);
            for p in pic.places.iter().filter(|p| p.on && p.slot.side == Side::Front) {
                // The face that looks at the viewer when yaw is negative is the outside, where the air is taken in.
                let outside = add(p.pos, p.dir, -HALF);
                let (x, y) = s.on_screen(outside);
                assert_eq!(s.pick(x, y), Some(p.slot), "yaw {yaw}");
            }
        }
    }

    /// The part that is kept between draws must not show after something changed.
    #[test]
    fn a_used_scene_draws_like_a_new_one() {
        let area = Rect::new(1, 144, 510, 300);
        let mut used = Scene::new();
        let pics =
            [(Case::Atx, 2, 0.0), (Case::Atx, 2, 0.0), (Case::Atx, 0, 0.0), (Case::Itx, 1, 0.0), (Case::Itx, 1, 0.4)];
        for (case, card, yaw) in pics {
            let pic = Pic::new(rig(case, 1, 1, card));
            let mut new = Scene::new();
            used.turn(yaw, 0.0);
            let (y, p) = used.angles();
            new.turn(y - new.angles().0, p - new.angles().1);
            let (mut a, mut b) = (Canvas::new(512, 472), Canvas::new(512, 472));
            draw(&mut used, &mut a, area, &pic);
            draw(&mut new, &mut b, area, &pic);
            assert!(a.px == b.px && used.id == new.id, "{case:?} {card} {yaw}");
        }
    }

    /// The 12 fan PC drawn many times, to measure. Run with `cargo test --release scene:: -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn draw_time_with_12_fans() {
        let mut r = Rig { case: Case::Atx, ..Rig::default() };
        r.set_case(Case::Atx);
        for s in [Side::Front, Side::Top, Side::Bottom] {
            r.set_count(s, 3);
        }
        r.set_count(Side::Rear, 1);
        r.set_count(Side::Cooler, 2);
        r.set_count(Side::Card, 0);
        let pic = Pic::new(r);
        assert_eq!(pic.places.iter().filter(|p| p.on).count(), 12);
        let mut s = Scene::new();
        let mut c = Canvas::new(512, 472);
        let area = Rect::new(1, 144, 510, 300);
        for _ in 0..10 {
            draw(&mut s, &mut c, area, &pic);
        }
        // The fastest of many, as the rest of the PC is busy too.
        let best = (0..1000)
            .map(|_| {
                let t = Instant::now();
                draw(&mut s, &mut c, area, &pic);
                t.elapsed()
            })
            .min();
        println!("draw with 12 fans: {best:?}");
    }

    #[test]
    fn the_feet_do_not_show_through_the_bottom() {
        let mut s = Scene::new();
        let pic = Pic::new(rig(Case::Atx, 0, 1, 0));
        let [l, h, w] = Case::Atx.dims().map(|v| v / 2.0);
        for k in 0..60 {
            view(&mut s, -1.2 + 2.4 * (k % 10) as f32 / 9.0, 0.08 + 0.15 * (k / 10) as f32);
            draw(&mut s, &mut Canvas::new(512, 472), Rect::new(1, 144, 510, 300), &pic);
            // Only the bottom, without the case's edges.
            s.still(&pic.rig);
            for (x, z) in [(l - 38.0, w - 20.0), (l - 38.0, 20.0 - w), (38.0 - l, w - 20.0), (l - 22.0, w - 20.0)] {
                let (px, py) = s.on_screen([x, -h, z]);
                let at = s.at(px, py);
                let floor = (s.depth[at] - s.pr([x, -h, z])[2]).abs() < 40.0;
                assert!(!floor || !s.ink[at], "{:?}: {x} {z}", s.angles());
            }
        }
    }

    #[test]
    fn the_back_and_the_top_are_meshed_only_from_inside() {
        let mut s = Scene::new();
        let r = rig(Case::Atx, 0, 1, 0);
        let pic = Pic::new(r);
        let [l, h, w] = Case::Atx.dims().map(|v| v / 2.0);
        // Near the open side and the bottom of the back, and near the open side and the front of the top: nothing else
        // is there.
        for (p, yaw, pitch, mesh) in [
            ([-l, 40.0 - h, w - 60.0], -0.8, 0.2, true),
            ([-l, 40.0 - h, w - 60.0], 1.1, 0.2, false),
            ([l - 60.0, h, w - 60.0], -0.3, -0.6, true),
        ] {
            view(&mut s, yaw, pitch);
            draw(&mut s, &mut Canvas::new(512, 472), Rect::new(1, 144, 510, 300), &pic);
            let (x, y) = s.on_screen(p);
            let black = (0..64).filter(|i| s.ink[s.at(x - 4 + i % 8, y - 4 + i / 8)]).count();
            assert_eq!(black == 8, mesh, "{p:?} at {yaw} {pitch}: {black}");
        }
    }

    /// Pictures to look at, as draw.rs does: `target/rig-*.bmp`, then convert them to PNG and look.
    #[test]
    fn writes_pictures() {
        let area = Rect::new(1, 144, 510, 300);
        let mut shots: Vec<(&str, Pic, f32, f32)> = Vec::new();
        shots.push(("default", Pic::new(Rig::default()), -0.62, 0.3));
        shots.push(("below", Pic::new(Rig::default()), -0.62, -0.8));
        shots.push(("behind", Pic::new(Rig::default()), 1.0, 0.3));
        let itx = Pic::new(rig(Case::Itx, 2, 2, 3));
        shots.push(("itx_many", itx, -0.62, 0.3));
        for (i, case) in Case::ALL.into_iter().enumerate() {
            for (j, (yaw, pitch)) in
                [(-0.62, 0.3), (1.1, 0.25), (-0.4, -0.6), (0.0, 0.0), (-0.3, 0.9), (1.2, -0.3)].into_iter().enumerate()
            {
                let name = ["itx", "matx", "atx"][i];
                let name: &'static str = format!("{name}{j}").leak();
                shots.push((name, Pic::new(rig(case, if j == 3 { 0 } else { 1 }, 1, 2 + (j as u8 % 2))), yaw, pitch));
            }
        }
        shots.push(("cooler1", Pic::new(rig(Case::Atx, 0, 1, 2)), 1.2, 0.1));
        shots.push(("cooler2", Pic::new(rig(Case::Atx, 1, 2, 2)), 1.2, 0.5));
        shots.push(("cooler3", Pic::new(rig(Case::Atx, 0, 2, 2)), 0.5, 0.2));
        let mut one = Pic::new(Rig::default());
        one.lit[0] = true;
        one.arrows[0] = true;
        shots.push(("selected", one, -0.62, 0.3));
        let mut free = Pic::new(rig(Case::Atx, 1, 1, 0));
        free.plus = true;
        free.hover = Some(Slot::new(Side::Top, 1));
        shots.push(("free", free, -0.62, 0.3));
        // The airflow after ten seconds, with the card's fans on and off.
        for (i, (yaw, pitch)) in [(-0.62, 0.3), (0.0, 0.0), (1.0, 0.3)].into_iter().enumerate() {
            for on in [true, false] {
                let mut r = Rig::default();
                r.set_count(Side::Card, 3);
                r.set_count(Side::Cooler, 2);
                r.set_count(Side::Bottom, 2);
                let mut pic = Pic::new(r);
                let flow = |p: &Place| if p.slot.side == Side::Card && !on { 0.0 } else { 1.0 };
                let fans: Vec<(Place, f32)> = pic.places.iter().map(|p| (p.clone(), flow(p))).collect();
                let mut air = super::super::air::Air::default();
                (0..300).for_each(|_| air.step(&pic.rig, &fans, 1.0 / 30.0));
                pic.air = air.lines().into_iter().map(|(t, warm)| (t.to_vec(), warm)).collect();
                shots.push((format!("air{i}{}", if on { "" } else { "off" }).leak(), pic, yaw, pitch));
            }
        }
        let mut big = Rig::default();
        big.set_count(Side::Bottom, 3);
        big.set_count(Side::Top, 2);
        for k in
            [Slot::new(Side::Front, 0), Slot::new(Side::Front, 1), Slot::new(Side::Top, 0), Slot::new(Side::Top, 1)]
        {
            big.set_size(k, 140);
        }
        shots.push(("big", Pic::new(big), -0.62, 0.3));
        for (name, pic, yaw, pitch) in shots {
            let mut s = Scene::new();
            view(&mut s, yaw, pitch);
            let mut c = Canvas::new(512, 472);
            draw(&mut s, &mut c, area, &pic);
            write_bmp(&format!("target/rig-{name}.bmp"), &c, 2);
        }
    }
}
