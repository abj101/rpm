//! The airflow sketch of the My Rig tab (docs/MY-RIG.md). Not physics: the speeds are guesses, and nothing here reaches
//! the model or the curves. Ported from the approved mockup, `docs/mockups/my-rig.html`.

use crate::rig::{Place, Rig, Side, V3};
use std::f32::consts::TAU;

/// Pieces of air at most, and at most this many per intake fan.
const MAX_AIR: usize = 70;
const PER_INTAKE: usize = 15;
const TRAIL: usize = 26;
/// Air stays this far from the walls.
const MARGIN: f32 = 8.0;
/// Air may be this far outside the case, but only near a wall fan that turns.
const REACH: f32 = 120.0;
/// Below this flow a fan stands still.
const TURN: f32 = 0.05;
/// Speed of air pushed by a fan, in mm/s.
const PUSH: f32 = 110.0;

#[derive(Clone, Debug)]
struct Puff {
    p: V3,
    trail: Vec<V3>,
    age: f32,
    /// Seconds until it ends. Set when it leaves through an exhaust, so that it ends soon after.
    life: f32,
    /// Where it is pushed while `left` is above zero, or while it `leaving`.
    go: V3,
    /// mm still to go straight on, after entering, or after passing the cooler or the card.
    left: f32,
    leaving: bool,
    hot: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Air {
    puffs: Vec<Puff>,
    seed: u32,
}

impl Air {
    /// Moves the sketch on by `dt` seconds. `fans`: every place from `Rig::places`, with its flow: 0 stands still,
    /// 1 is a fan at about 1100 rpm.
    pub fn step(&mut self, rig: &Rig, fans: &[(Place, f32)], dt: f32) {
        // NaN is not a time either: a bad step does nothing.
        let dt = if dt.is_finite() { dt.clamp(0.0, 0.1) } else { 0.0 };
        // A flow that is not a number counts as standing still.
        let turning: Vec<(&Place, f32)> =
            fans.iter().filter(|(f, q)| f.on && q.is_finite() && *q >= TURN).map(|(f, q)| (f, (*q).min(1.4))).collect();
        let intakes: Vec<&Place> = turning.iter().map(|t| t.0).filter(|f| is_intake(f)).collect();
        let want = (PER_INTAKE * intakes.len()).min(MAX_AIR);
        if !intakes.is_empty() && self.puffs.len() < want && self.rand() < dt * 70.0 {
            let n = intakes.len();
            let f = intakes[((self.rand() * n as f32) as usize).min(n - 1)];
            // The air starts 75 mm outside the fan, somewhere on a disc of 52 mm.
            let k = (0..3).find(|&i| f.dir[i] != 0.0).unwrap_or(0);
            let (a, r) = (self.rand() * TAU, self.rand().sqrt() * 52.0);
            let mut p = axpy(f.pos, f.dir, -75.0);
            p[(k + 1) % 3] += r * a.cos();
            p[(k + 2) % 3] += r * a.sin();
            let life = 3.5 + 5.5 * self.rand();
            let (go, left) = (f.dir, 90.0);
            self.puffs.push(Puff { p, trail: Vec::new(), age: 0.0, life, go, left, leaving: false, hot: false });
        }

        // The card's body, and the walls, as the air must stay out of or inside.
        let card = rig.parts().card;
        let h = rig.case.dims().map(|v| v / 2.0);
        let inner = h.map(|v| v - MARGIN);
        for a in &mut self.puffs {
            a.age += dt;
            let v = if a.left > 0.0 {
                a.left -= PUSH * dt;
                scale(a.go, PUSH)
            } else if a.leaving {
                scale(a.go, 120.0)
            } else {
                let v = wind(a.p, &turning);
                for &(f, _) in &turning {
                    let (d, across) = along_and_across(axpy(a.p, f.pos, -1.0), f.dir);
                    if d.abs() >= 16.0 || across >= f.size * 0.47 {
                        continue;
                    }
                    match f.slot.side {
                        Side::Cooler => {
                            a.go = f.dir;
                            a.left = 70.0;
                            a.hot = true;
                        }
                        Side::Card => {
                            // The card's fans blow up over its body, so the air is moved above it.
                            if let Some([_, top]) = card {
                                a.p = [a.p[0], top[1] + 10.0, top[2] + 10.0];
                            }
                            a.trail.clear();
                            a.go = [0.0, 0.9, 0.25];
                            a.left = 45.0;
                            a.hot = true;
                        }
                        _ if d < 14.0 && dot(f.pos, f.dir) > 0.0 => {
                            // An exhaust takes the air out, and it ends a little later.
                            a.go = f.dir;
                            a.leaving = true;
                            a.life = a.age + 0.75;
                        }
                        _ => {}
                    }
                }
                v
            };
            a.trail.push(a.p);
            if a.trail.len() > TRAIL {
                a.trail.remove(0);
            }
            a.p = axpy(a.p, v, dt);
            if !a.leaving && a.left <= 0.0 {
                a.p = std::array::from_fn(|i| a.p[i].clamp(-inner[i], inner[i]));
                // Not through the card: pushed out above or below its body.
                if let Some(c) = card.filter(|c| in_box(a.p, *c, 6.0)) {
                    let mid = (c[0][1] + c[1][1]) / 2.0;
                    a.p[1] = if a.p[1] > mid { c[1][1] + 10.0 } else { c[0][1] - 10.0 };
                }
            }
        }

        // Air outside the case is only kept while a turning wall fan is near it. Otherwise it came from a fan that
        // stopped, or from a case that shrank, and it goes.
        let ok = |q: V3| inside(q, h) || turning.iter().any(|(f, _)| is_wall(f) && len(axpy(q, f.pos, -1.0)) <= REACH);
        self.puffs.retain(|a| a.age < a.life && a.trail.iter().chain([&a.p]).all(|&q| ok(q)));
    }

    pub fn clear(&mut self) {
        self.puffs.clear();
    }

    /// The trail of each bit of air, oldest point first, and whether it was warmed by the cooler or the card.
    pub fn lines(&self) -> Vec<(&[V3], bool)> {
        self.puffs.iter().map(|a| (a.trail.as_slice(), a.hot)).collect()
    }

    /// xorshift32. Zero would stay zero, so it starts from a fixed constant instead.
    fn rand(&mut self) -> f32 {
        if self.seed == 0 {
            self.seed = 0x9E37_79B9;
        }
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        (self.seed >> 8) as f32 / (1 << 24) as f32
    }
}

/// Blowing towards the middle of the case. A wall fan that blows out has its direction pointing away from the middle.
fn is_intake(f: &Place) -> bool {
    is_wall(f) && dot(f.pos, f.dir) < 0.0
}

fn is_wall(f: &Place) -> bool {
    !matches!(f.slot.side, Side::Cooler | Side::Card)
}

/// The push at `p` from every turning fan: a jet in front of a fan, suction behind it.
fn wind(p: V3, fans: &[(&Place, f32)]) -> V3 {
    let mut v = [0.0; 3];
    for &(f, q) in fans {
        let r = axpy(p, f.pos, -1.0);
        let (d, across) = along_and_across(r, f.dir);
        let radius = f.size / 2.0;
        if d > 0.0 {
            let w = (radius * (0.8 + d / 260.0)).max(1.0);
            v = axpy(v, f.dir, q * 150.0 * (-(across / w).powi(2)).exp() / (1.0 + d / 150.0));
        } else {
            let l = len(r).max(30.0);
            v = axpy(v, r, -q * 150.0 * (radius / l).powi(2).min(1.0) / l);
        }
    }
    // Where the fans do little, the air still drifts up and back a bit, as in the mockup.
    if len(v) < 14.0 {
        v[0] -= 6.0;
        v[1] += 10.0;
    }
    v
}

/// How far `r` lies along `dir`, and how far from the line through the fan.
fn along_and_across(r: V3, dir: V3) -> (f32, f32) {
    let d = dot(r, dir);
    (d, (dot(r, r) - d * d).max(0.0).sqrt())
}

fn axpy(a: V3, b: V3, k: f32) -> V3 {
    [a[0] + b[0] * k, a[1] + b[1] * k, a[2] + b[2] * k]
}

fn scale(a: V3, k: f32) -> V3 {
    [a[0] * k, a[1] * k, a[2] * k]
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn len(a: V3) -> f32 {
    dot(a, a).sqrt()
}

/// `h` is half the case in each direction.
fn inside(p: V3, h: V3) -> bool {
    (0..3).all(|i| p[i].abs() <= h[i])
}

fn in_box(p: V3, b: [V3; 2], m: f32) -> bool {
    (0..3).all(|i| p[i] >= b[0][i] - m && p[i] <= b[1][i] + m)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rig::{Case, Slot};

    const FRAME: f32 = 1.0 / 30.0;

    fn case_rig(case: Case) -> Rig {
        let mut r = Rig { case, ..Rig::default() };
        r.set_count(Side::Top, 2);
        r.set_count(Side::Bottom, 2);
        r
    }

    fn place_flows(rig: &Rig, flow: impl Fn(&Place) -> f32) -> Vec<(Place, f32)> {
        rig.places("card").into_iter().map(|p| (p.clone(), flow(&p))).collect()
    }

    /// Layouts: all turning, front in and rear out, top out and bottom in, and all stopped.
    fn layouts() -> [fn(&Place) -> f32; 4] {
        [
            |_| 1.0,
            |p| match p.slot.side {
                Side::Front | Side::Rear | Side::Cooler => 1.0,
                _ => 0.0,
            },
            |p| if matches!(p.slot.side, Side::Top | Side::Bottom) { 0.6 } else { 0.0 },
            |_| 0.0,
        ]
    }

    /// The invariants, checked after every frame.
    fn assert_sane(rig: &Rig, fans: &[(Place, f32)], air: &Air) {
        let h = rig.case.dims().map(|v| v / 2.0);
        let lines = air.lines();
        assert!(lines.len() <= MAX_AIR);
        for (trail, _) in lines {
            assert!(trail.len() <= TRAIL);
            for &q in trail {
                assert!(q.iter().all(|v| v.is_finite()), "{q:?}");
                let near = fans
                    .iter()
                    .any(|(f, flow)| is_wall(f) && f.on && *flow >= TURN && len(axpy(q, f.pos, -1.0)) <= REACH);
                assert!(inside(q, h) || near, "{:?}: {q:?} is outside", rig.case);
            }
        }
    }

    /// Runs `secs` seconds at 30 frames a second. Returns the most lines seen at once.
    fn run(rig: &Rig, secs: u32, flow: impl Fn(&Place) -> f32, mut each: impl FnMut(&Air, &[(Place, f32)])) -> usize {
        let fans = place_flows(rig, flow);
        let mut air = Air::default();
        let mut most = 0;
        for _ in 0..secs * 30 {
            air.step(rig, &fans, FRAME);
            assert_sane(rig, &fans, &air);
            each(&air, &fans);
            most = most.max(air.lines().len());
        }
        most
    }

    #[test]
    fn bounded_inside_and_moving_for_a_minute() {
        for case in Case::ALL {
            let rig = case_rig(case);
            for (i, flow) in layouts().into_iter().enumerate() {
                let most = run(&rig, 60, flow, |_, _| {});
                assert_eq!(most > 0, i == 0 || i == 1 || i == 2, "{case:?} layout {i}: {most} lines");
            }
        }
    }

    #[test]
    fn no_air_when_every_intake_stops() {
        for case in Case::ALL {
            let rig = case_rig(case);
            let flow =
                |p: &Place| if matches!(p.slot.side, Side::Cooler | Side::Card | Side::Rear) { 1.0 } else { 0.0 };
            assert_eq!(run(&rig, 60, flow, |_, _| {}), 0, "{case:?}");
        }
    }

    #[test]
    fn no_air_comes_from_a_stopped_fan() {
        let rig = case_rig(Case::Atx);
        let first = Slot::new(Side::Front, 0);
        let mut born = 0;
        let flow = |p: &Place| if p.slot == first { 1.0 } else { 0.0 };
        run(&rig, 20, flow, |air, fans| {
            let from = fans.iter().find(|(p, _)| p.slot == first).unwrap().0.pos;
            for (trail, _) in air.lines() {
                // Only just born: its first point is where it came from.
                if let [p] = trail {
                    born += 1;
                    assert!(len(axpy(*p, from, -1.0)) < 100.0, "{p:?}");
                }
            }
        });
        assert!(born > 0);
    }

    #[test]
    fn the_cooler_warms_air_and_a_stopped_cooler_and_card_do_not() {
        for case in Case::ALL {
            let rig = case_rig(case);
            let mut warm = false;
            let flow =
                |p: &Place| if matches!(p.slot.side, Side::Front | Side::Rear | Side::Cooler) { 1.0 } else { 0.0 };
            run(&rig, 60, flow, |air, _| warm |= air.lines().iter().any(|l| l.1));
            assert!(warm, "{case:?}");

            let mut warm = false;
            let flow = |p: &Place| if matches!(p.slot.side, Side::Front | Side::Rear) { 1.0 } else { 0.0 };
            run(&rig, 60, flow, |air, _| warm |= air.lines().iter().any(|l| l.1));
            assert!(!warm, "{case:?}");
        }
    }

    #[test]
    fn front_intake_pulls_in_then_an_exhaust_lets_out() {
        let mut rig = case_rig(Case::Atx);
        let (front, rear) = (Slot::new(Side::Front, 0), Slot::new(Side::Rear, 0));
        // Just after entering, air moves in -x. Its first two points are still on the straight part of the push.
        let mut moved = 0;
        let flow = |p: &Place| if p.slot == front { 1.0 } else { 0.0 };
        run(&rig, 20, flow, |air, _| {
            for (trail, _) in air.lines() {
                if let [a, b] = trail {
                    moved += 1;
                    assert!(b[0] < a[0], "{a:?} {b:?}");
                }
            }
        });
        assert!(moved > 0);

        // Now the front fan is an exhaust and the rear fan an intake: air crosses the front wall in +x.
        rig.slots.get_mut(&front).unwrap().out = true;
        rig.slots.get_mut(&rear).unwrap().out = false;
        let wall = rig.case.dims()[0] / 2.0;
        let mut out = false;
        let flow = |p: &Place| if p.slot == front || p.slot == rear { 1.0 } else { 0.0 };
        run(&rig, 60, flow, |air, _| {
            out |= air.lines().iter().any(|(t, _)| t.windows(2).any(|w| w[1][0] > wall && w[1][0] > w[0][0]));
        });
        assert!(out);
    }

    #[test]
    fn a_shrinking_case_keeps_the_air_inside() {
        let mut air = Air::default();
        let big = case_rig(Case::Atx);
        let fans = place_flows(&big, |_| 1.0);
        for _ in 0..600 {
            air.step(&big, &fans, FRAME);
        }
        let small = case_rig(Case::Itx);
        let fans = place_flows(&small, |_| 1.0);
        air.step(&small, &fans, FRAME);
        assert_sane(&small, &fans, &air);
    }

    #[test]
    fn odd_input_does_not_panic() {
        let rig = case_rig(Case::Itx);
        let mut air = Air::default();
        let good = place_flows(&rig, |_| 1.0);
        for dt in [0.0, -1.0, 1e9, f32::NAN, f32::INFINITY] {
            air.step(&rig, &good, dt);
        }
        air.step(&rig, &[], FRAME);
        for flow in [f32::NAN, -1.0, f32::INFINITY, 1e9] {
            let odd = place_flows(&rig, |_| flow);
            for _ in 0..30 {
                air.step(&rig, &odd, FRAME);
                assert_sane(&rig, &odd, &air);
            }
        }
        air.clear();
        assert!(air.lines().is_empty());
    }
}
