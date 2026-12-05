//! From the calibrated model to quiet fan curves. Pure computation.
#![allow(dead_code)] // until calibration uses it

use crate::{
    config::{Drive, Profile, Role},
    model::{self, FanModel, Model, Thermal},
};
use std::collections::BTreeMap;

/// Idle and full heat, in the units that the cooling runs used.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Heat {
    pub cpu: [f32; 2],
    pub gpu: [f32; 2],
    /// The highest temperatures that rpm allows, `Snapshot::limit`. Ageing counts from there.
    pub limit: [f32; 2],
}

/// The best speeds found for one heat level.
#[derive(Clone, Debug, PartialEq)]
pub struct Point {
    pub p_cpu: f32,
    pub p_gpu: f32,
    /// In the order of `Model::fans`. 0 for a stopped fan.
    pub percent: Vec<f32>,
    /// Predicted.
    pub cpu: f32,
    pub gpu: f32,
    /// `model::cost` in dB.
    pub cost: f32,
    /// False: even the best speeds exceed the budget.
    pub ok: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Solution {
    /// A `Drive::Curve` for every fan of the model, by fan id. 0% means stopped; for a GPU fan, handed to the card.
    pub drives: BTreeMap<String, Drive>,
    /// CPU-only, GPU-only and combined loads from idle to full. For a flat profile only the hardest ones.
    pub points: Vec<Point>,
}

/// How much noise in dB less wear is worth. Chips age about twice as fast for every 10 °C (Arrhenius with 0.7 eV),
/// so going from 10 to 20 °C below the limit is worth a quarter of this. Without it the search would stay right at the
/// ceiling even where faster fans cannot be heard.
const WEAR_DB: f64 = 12.0;
/// Wear below this part of that at the limit (about 23 °C cooler) is not worth any noise, so an idle PC stays quiet.
const WEAR_FREE: f64 = 0.2;
/// Margin kept below each ceiling, in °C.
const MARGIN: f32 = 1.5;
/// Lowest percent for fans that never stop (CPU, pump, unknown), and for GPU fans.
const MIN_PCT: f32 = 20.0;
const MIN_GPU_PCT: f32 = 30.0;
/// Steepest curve slope allowed, percent per °C.
const MAX_SLOPE: f32 = 4.0;
/// The bend of a flat profile starts this far below the ceiling, and ends this far above the limit. Case fans hardly
/// cool more when they turn faster, so they go up only part of the way.
const BEND_FROM_C: f32 = 4.0;
const BEND_TO_C: f32 = 2.0;
const BEND_CASE: f32 = 0.6;
/// All its fans together may be this much over the quiet room when the PC has little to do. Where full load needs more,
/// the speeds get there over this many °C.
const QUIET_DB: f32 = 3.0;
const RISE_C: f32 = 20.0;
/// Its GPU fan is off below the first and at its speed from the second on.
const GPU_OFF_C: [f32; 2] = [48.0, 52.0];
/// Load levels per family, idle to full in steps of 0.2.
const LEVELS: usize = 6;
/// Up to this many fans the search is exact; above it, coordinate descent.
const EXACT_FANS: usize = 6;
/// Weights and energy sum of `model::cost`. Private there, so copied here; a test checks they agree.
const W_TONE: f64 = 0.5;
const W_BEAT: f64 = 2.0;

/// Quietest curves that keep the temperature budget of `p`. Only `cpu_ceiling`, `gpu_ceiling`, `gamma`,
/// `stop_case` and `stop_gpu` of the profile are used.
pub fn solve(m: &Model, p: &Profile, heat: Heat) -> Result<Solution, String> {
    check_model(m)?;
    if p.flat {
        return flat(m, p, heat);
    }
    let sets = sets_of(m, p)?;
    let (idle, cap) = idle_and_cap(m, p, heat, &sets);

    // Families: 0 CPU-only, 1 GPU-only, 2 both. Each level is one search.
    let mut points = Vec::with_capacity(3 * LEVELS);
    for family in 0..3 {
        for li in 0..LEVELS {
            let load = li as f32 / (LEVELS - 1) as f32;
            let (pc, pg) = loads(heat, family, load);
            let b = [budget(idle[0], cap[0], load, p.gamma), budget(idle[1], cap[1], load, p.gamma)];
            let (opts, ov) = optimise(m, &sets, [f64::from(pc), f64::from(pg)], b, heat.limit);
            points.push(point(m, pc, pg, &opts, ov == 0.0));
        }
    }

    // Curves: CPU-only points give the CPU curve, GPU-only points the GPU curve. The role decides which a fan gets.
    let mut drives = BTreeMap::new();
    for (i, f) in m.fans.iter().enumerate() {
        let lo = sets[i].lo;
        let curve = |pts: &[Point], temp: fn(&Point) -> f32| {
            let mut c: Vec<[f32; 2]> = pts.iter().map(|q| [temp(q), q.percent[i]]).collect();
            tidy(&mut c, f, lo);
            c
        };
        let cpu = curve(&points[..LEVELS], |q| q.cpu);
        let gpu = curve(&points[LEVELS..2 * LEVELS], |q| q.gpu);
        // Unknown fans move case air, so they get both curves like case fans. Pumps do not move air.
        let d = match f.role {
            Role::Case | Role::Unknown => Drive::Curve { cpu, gpu },
            Role::Cpu | Role::Pump => Drive::Curve { cpu, gpu: vec![] },
            Role::Gpu => Drive::Curve { cpu: vec![], gpu },
        };
        drives.insert(f.id.clone(), d);
    }

    // Settle every level and raise the curves where it runs hot. If the fans cannot settle, see `unstop`.
    let fits = match fit_curves(m, p, heat, &sets, &mut drives) {
        Ok(fits) => fits,
        Err(_) => {
            unstop(m, &sets, &mut drives);
            fit_curves(m, p, heat, &sets, &mut drives)?
        }
    };
    for (pt, fit) in points.iter_mut().zip(fits) {
        pt.ok &= fit;
    }
    Ok(Solution { drives, points })
}

/// One speed per fan for every load: the quietest that keeps the ceilings under full load. So nothing ramps in normal use.
/// Near the limits, in a hot room or when few cores do all the work, the fans go up in a smooth bend. A PC that
/// is hard to cool would be loud all the time, so there the speeds start at what can hardly be heard and rise with the heat.
fn flat(m: &Model, p: &Profile, heat: Heat) -> Result<Solution, String> {
    let mut sets = sets_of(m, &Profile { stop_case: false, stop_gpu: false, ..p.clone() })?;
    for (s, f) in sets.iter_mut().zip(&m.fans) {
        // `stop` is where it still turned once. In `control` too, a case fan stays 1 % above.
        if f.role == Role::Case {
            s.opts[0] = opt(f, (s.lo + 1.0).min(100.0));
        }
    }
    let (pc, pg) = (heat.cpu[1], heat.gpu[1]);
    let cap = [p.cpu_ceiling - MARGIN, p.gpu_ceiling - MARGIN].map(f64::from);
    // Far limits, so that wear counts nothing: this profile is as quiet as the ceilings allow.
    let (opts, over) = optimise(m, &sets, [f64::from(pc), f64::from(pg)], cap, [1e3; 2]);
    let base: Vec<f32> = opts.iter().map(|o| o.pct.ceil().min(100.0)).collect();
    let points = vec![point(m, pc, pg, &opts, over == 0.0)];
    // From the lowest speeds (0) to those that full load needs (1), as far as it stays quiet.
    let part = |x: f32| -> Vec<f32> { sets.iter().zip(&base).map(|(s, b)| s.opts[0].pct + (b - s.opts[0].pct) * x).collect() };
    let share = (0..=20).rev().map(|i| i as f32 / 20.0);
    let quiet = part(share.into_iter().find(|&x| m.level(&part(x)) - m.room_db <= QUIET_DB).unwrap_or(0.0));
    let bend = |low: f32, base: f32, ceiling: f32, limit: f32, share: f32| -> Vec<[f32; 2]> {
        let (from, to) = ((ceiling - BEND_FROM_C).max(GPU_OFF_C[1] + 2.0), limit + BEND_TO_C);
        let start = (from - RISE_C).max(GPU_OFF_C[1] + 1.0);
        let rise = [0.0, 0.5].map(|x| [start + (from - start) * x, low + (base - low) * x * x]);
        let up = (0..=5).map(|i| i as f32 / 5.0);
        let up = up.map(|x| [from + (to - from) * x, base + (100.0 - base) * share * x * x]);
        rise.into_iter().chain(up).collect()
    };
    let drives = m.fans.iter().zip(quiet.iter().zip(&base)).map(|(f, (&q, &b))| {
        let share = if f.role == Role::Case { BEND_CASE } else { 1.0 };
        let cpu = bend(q.min(b), b, p.cpu_ceiling, heat.limit[0], share);
        let mut gpu = bend(q.min(b), b, p.gpu_ceiling, heat.limit[1], share);
        let d = match f.role {
            Role::Case | Role::Unknown => Drive::Curve { cpu, gpu },
            Role::Cpu | Role::Pump => Drive::Curve { cpu, gpu: vec![] },
            Role::Gpu => {
                if p.stop_gpu {
                    gpu.splice(..0, [[GPU_OFF_C[0], 0.0], [GPU_OFF_C[1], q.min(b)]]);
                }
                Drive::Curve { cpu: vec![], gpu }
            }
        };
        (f.id.clone(), d)
    });
    Ok(Solution { drives: drives.collect(), points })
}

/// Settles every level with the curves and raises the upper halves while a ceiling is exceeded. Returns, per level,
/// whether the ceilings hold. The plan asks for combined loads; the test also checks single loads, so all are checked.
fn fit_curves(
    m: &Model,
    p: &Profile,
    heat: Heat,
    sets: &[FanSet],
    drives: &mut BTreeMap<String, Drive>,
) -> Result<Vec<bool>, String> {
    let mut fits = Vec::with_capacity(3 * LEVELS);
    for k in 0..3 * LEVELS {
        let (pc, pg) = loads(heat, k / LEVELS, (k % LEVELS) as f32 / (LEVELS - 1) as f32);
        let fit = loop {
            let Some((ct, gt, _)) = settle(m, drives, pc, pg) else {
                return Err(format!("fan curves do not settle at {pc} W CPU and {pg} W GPU"));
            };
            let (over_c, over_g) = (ct > p.cpu_ceiling, gt > p.gpu_ceiling);
            if !over_c && !over_g {
                break true;
            }
            let mut moved = false;
            for (i, f) in m.fans.iter().enumerate() {
                let raise_c = over_c && matches!(f.role, Role::Case | Role::Unknown | Role::Cpu | Role::Pump);
                let raise_g = over_g && matches!(f.role, Role::Case | Role::Unknown | Role::Gpu);
                if let Some(Drive::Curve { cpu, gpu }) = drives.get_mut(&f.id) {
                    if raise_c {
                        moved |= raise_upper(cpu);
                        tidy(cpu, f, sets[i].lo);
                    }
                    if raise_g {
                        moved |= raise_upper(gpu);
                        tidy(gpu, f, sets[i].lo);
                    }
                }
            }
            // Everything that could rise is at 100%: report it as not ok.
            if !moved {
                break false;
            }
        };
        fits.push(fit);
    }
    Ok(fits)
}

/// A stopped fan can cliff: turning it on drops the temperature past its own threshold, so the fans hunt and
/// `settle` gives up. Raising every stopped value to the fan's lowest speed removes the cliff, at the cost of
/// never stopping that fan. Only raises, so cooling stays no worse than solved.
fn unstop(m: &Model, sets: &[FanSet], drives: &mut BTreeMap<String, Drive>) {
    for (i, f) in m.fans.iter().enumerate() {
        let lo = sets[i].lo;
        if let Some(Drive::Curve { cpu, gpu }) = drives.get_mut(&f.id) {
            for c in [cpu, gpu] {
                for p in c.iter_mut() {
                    if p[1] == 0.0 {
                        p[1] = lo;
                    }
                }
                tidy(c, f, lo);
            }
        }
    }
}

/// What the curves do at a steady heat: settled CPU and GPU temperature and percent per fan, found by
/// iterating model and curves until they agree. `None` if they never settle, which means that the fans would hunt.
/// It warms up from a cold PC, and a fan that has started keeps turning: the control loop's run time and stop
/// hysteresis do the same. Otherwise every stopping fan would look like hunting, as starting it cools its sensor.
pub fn settle(m: &Model, drives: &BTreeMap<String, Drive>, p_cpu: f32, p_gpu: f32) -> Option<(f32, f32, Vec<f32>)> {
    // Damped by half: a loop gain up to 3 still settles, and a fixed point is the same either way. Steep curves at low
    // speeds have more, so then in smaller steps. The control loop's are smaller still: 1 s against coolers of 20 s or more.
    let room = m.thermal.room;
    let mut t = (room, room);
    let mut on = vec![false; m.fans.len()];
    for k in 0..500 {
        let step = if k < 100 { 0.5 } else { 0.1 };
        let mut pcts = Vec::with_capacity(m.fans.len());
        for (f, on) in m.fans.iter().zip(&mut on) {
            let own = |d: &Drive| match d {
                Drive::Curve { cpu, gpu } => Some(interp(cpu, t.0).max(interp(gpu, t.1))),
                Drive::Manual(v) => Some(*v),
                // Nobody knows what the firmware does.
                Drive::Firmware | Drive::Same { .. } => None,
            };
            let want = match drives.get(&f.id)? {
                Drive::Same { fan, offset } => own(drives.get(fan)?)? + offset,
                d => own(d)?,
            };
            // A fixed speed is obeyed, if need be with the lowest one that turns the fan.
            let want = if matches!(drives[&f.id], Drive::Manual(v) if v > 0.0) { want.max(lowest(f)) } else { want };
            *on |= want >= lowest(f);
            // Below its lowest speed a fan is stopped, whatever the curve says between its points.
            pcts.push(if *on { want.max(lowest(f)) } else { 0.0 });
        }
        let speeds: Vec<f32> = m.fans.iter().zip(&pcts).map(|(f, &p)| f.rpm(p) / f.max_rpm()).collect();
        let (nc, ng) = m.thermal.temps(p_cpu, p_gpu, &speeds);
        if (nc - t.0).abs().max((ng - t.1).abs()) < 0.2 {
            return Some((nc, ng, pcts));
        }
        t = (t.0 + (nc - t.0) * step, t.1 + (ng - t.1) * step);
    }
    None
}

/// What a profile does at a steady load.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Forecast {
    /// dB above the quiet room.
    pub db: f32,
    pub cpu: f32,
    pub gpu: f32,
}

/// Watts of a typical PC, idle and full, for models that do not have them.
const HEAT: [[f32; 2]; 2] = [[45.0, 100.0], [15.0, 115.0]];

/// `load` of the CPU and of the GPU: 0 is idle and 1 as in the calibration. `None` if a fan is left to the firmware, or if the fans would hunt.
// ponytail: ignores the Min and Max of the fan's Info box. Pass the config's fans if people really use them.
pub fn forecast(m: &Model, drives: &BTreeMap<String, Drive>, load: [f32; 2]) -> Option<Forecast> {
    check_model(m).ok()?;
    let heat = m.heat.unwrap_or(HEAT);
    let [pc, pg] = [0, 1].map(|i| heat[i][0] + (heat[i][1] - heat[i][0]) * load[i]);
    let (cpu, gpu, pcts) = settle(m, drives, pc, pg)?;
    Some(Forecast { db: m.level(&pcts) - m.room_db, cpu, gpu })
}

/// Rejects models the search cannot use, so that no index or division goes wrong.
pub fn check_model(m: &Model) -> Result<(), String> {
    let n = m.fans.len();
    let t = &m.thermal;
    if n == 0 || t.c.len() != n || t.cpu_fan >= n || t.gpu_fan >= n {
        return Err("model does not match its fans".into());
    }
    for f in &m.fans {
        let max_ok = f.max_rpm() > 0.0; // false for NaN too
        if f.map.len() < 2 || !max_ok || !(0.0..=100.0).contains(&f.stop) {
            return Err(format!("{}: needs a fan map with two points and a stop between 0 and 100", f.id));
        }
    }
    Ok(())
}

/// Lowest percent at which the fan may turn.
fn lowest(f: &FanModel) -> f32 {
    match f.role {
        Role::Case => f.stop,
        Role::Gpu => f.stop.max(MIN_GPU_PCT),
        Role::Cpu | Role::Pump | Role::Unknown => f.stop.max(MIN_PCT),
    }
}

/// Only case and GPU fans may stop, and only if the profile lets them.
fn may_stop(f: &FanModel, p: &Profile) -> bool {
    match f.role {
        Role::Case => p.stop_case,
        Role::Gpu => p.stop_gpu,
        Role::Cpu | Role::Pump | Role::Unknown => false,
    }
}

/// One speed a fan may take, with what the search needs precomputed.
#[derive(Clone, Copy)]
struct Opt {
    pct: f32,
    rpm: f32,
    /// Fraction of the maximum RPM, as `Thermal::temps` takes it.
    speed: f64,
    /// Acoustic energy, 0 when stopped.
    energy: f64,
    db: Option<f32>,
    tone: f32,
}

/// The speeds one fan may take. `lo` is its lowest allowed percent; `opts` ascend in percent.
#[derive(Clone)]
struct FanSet {
    lo: f32,
    opts: Vec<Opt>,
}

/// Running totals of a choice of speeds, enough for `model::cost` and the temperatures.
#[derive(Clone, Copy)]
struct Acc {
    /// Sum of c_i * speed_i over the fans.
    flow: f64,
    energy: f64,
    tone: f32,
    beats: u32,
}

/// Best choice so far, ordered by overshoot first and then by cost.
struct Best {
    ov: f64,
    cost: f32,
    chosen: Vec<usize>,
}

struct Ctx<'a> {
    m: &'a Model,
    sets: &'a [FanSet],
    pc: f64,
    pg: f64,
    /// Highest CPU and GPU temperature allowed.
    budget: [f64; 2],
    limit: [f32; 2],
    room_e: f64,
    /// Lowest acoustic energy the fans `i..` can still add: a lower bound for pruning.
    rest: Vec<f64>,
}

/// Value on the points of a profile, in the spirit of `model::lerp`: linear between points, flat outside.
pub fn interp(c: &[[f32; 2]], t: f32) -> f32 {
    let (Some(first), Some(last)) = (c.first(), c.last()) else { return 0.0 };
    if t <= first[0] {
        return first[1];
    }
    if t >= last[0] {
        return last[1];
    }
    c.windows(2).find(|w| t <= w[1][0]).map_or(last[1], |w| {
        let span = w[1][0] - w[0][0];
        if span > 0.0 { w[0][1] + (t - w[0][0]) / span * (w[1][1] - w[0][1]) } else { w[1][1] }
    })
}

/// Upper edge of the avoid band that `rpm` lies in.
fn band_top(f: &FanModel, rpm: f32) -> Option<f32> {
    f.band(rpm).map(|b| b[1])
}

/// Same interpolation as `model::cost` uses for tones: 0 outside the table and for a stopped fan.
fn tone_at(tones: &[[f32; 2]], rpm: f32) -> f32 {
    let (Some(first), Some(last)) = (tones.first(), tones.last()) else { return 0.0 };
    if rpm <= 0.0 || !(first[0]..=last[0]).contains(&rpm) {
        return 0.0;
    }
    match tones.windows(2).find(|w| rpm <= w[1][0]) {
        Some(w) => {
            let span = w[1][0] - w[0][0];
            if span > 0.0 { w[0][1] + (rpm - w[0][0]) / span * (w[1][1] - w[0][1]) } else { w[1][1] }
        }
        None => last[1],
    }
}

/// Same rule as `model::cost`: two running same-role fans with equal known blade counts, 0.5-10 Hz apart in blade
/// pass, within 6 dB of each other.
fn beat(a: &FanModel, x: &Opt, b: &FanModel, y: &Opt) -> bool {
    let (Some(na), Some(nb)) = (a.blades, b.blades) else { return false };
    if a.role != b.role || na != nb {
        return false;
    }
    let df = (f64::from(na) * f64::from(x.rpm - y.rpm) / 60.0).abs();
    if !(0.5..=10.0).contains(&df) {
        return false;
    }
    match (x.db, y.db) {
        (Some(p), Some(q)) => (p - q).abs() <= 6.0,
        _ => false,
    }
}

/// `model::cost` from running totals, in the same arithmetic.
fn cost_of(energy: f64, tone: f32, beats: u32) -> f32 {
    (10.0 * energy.log10() + W_TONE * f64::from(tone) + W_BEAT * f64::from(beats)) as f32
}

/// `Thermal::temps` (section 5.5) with the flow already summed. A stopped fan counts as 10%, as in the model.
fn eq55(th: &Thermal, flow: f64, pc: f64, pg: f64, n_cpu: f64, n_gpu: f64) -> (f64, f64) {
    let air = (pc + pg) / (f64::from(th.c0) + flow);
    let room = f64::from(th.room);
    let cpu = room + air + pc * (f64::from(th.a_cpu) + f64::from(th.b_cpu) / n_cpu.max(0.1).powf(0.8));
    let gpu =
        room + f64::from(th.w_gpu) * air + pg * (f64::from(th.a_gpu) + f64::from(th.b_gpu) / n_gpu.max(0.1).powf(0.8));
    (cpu, gpu)
}

/// What the ageing at these temperatures counts in the search, in dB.
fn wear(temps: [f64; 2], limit: [f32; 2]) -> f64 {
    let one = |(t, l): (f64, f32)| (2f64.powf((t - f64::from(l)) / 10.0) - WEAR_FREE).max(0.0);
    WEAR_DB * temps.into_iter().zip(limit).map(one).sum::<f64>()
}

/// Heat of one family at load `load`: 0 CPU-only (GPU idle), 1 GPU-only (CPU idle), 2 both.
fn loads(h: Heat, family: usize, load: f32) -> (f32, f32) {
    let at = |r: [f32; 2]| r[0] + (r[1] - r[0]) * load;
    let cpu = if family == 1 { h.cpu[0] } else { at(h.cpu) };
    let gpu = if family == 0 { h.gpu[0] } else { at(h.gpu) };
    (cpu, gpu)
}

/// Section 5.7: the budget rises from the idle temperature to the cap as load^gamma.
fn budget(idle: f32, cap: f32, load: f32, gamma: f32) -> f64 {
    f64::from(idle) + f64::from(cap - idle) * f64::from(load).powf(f64::from(gamma))
}

/// Idle temperatures and caps (ceiling less the margin). The idle temperature is what the quietest speeds give
/// at idle heat, capped at the cap. Both components use the family's load level for their budget: the idle
/// component is still heated by the other load through the case air, so its budget must rise with that load.
/// Using its own level (0) would pin it to the idle temperature and force fans up for no reason.
fn idle_and_cap(m: &Model, p: &Profile, heat: Heat, sets: &[FanSet]) -> ([f32; 2], [f32; 2]) {
    let quiet: Vec<f32> = sets.iter().map(|s| s.opts[0].speed as f32).collect();
    let (cpu, gpu) = m.thermal.temps(heat.cpu[0], heat.gpu[0], &quiet);
    let cap = [p.cpu_ceiling - MARGIN, p.gpu_ceiling - MARGIN];
    ([cpu.min(cap[0]), gpu.min(cap[1])], cap)
}

fn opt(f: &FanModel, pct: f32) -> Opt {
    let rpm = f.rpm(pct);
    let db = f.db(rpm);
    Opt {
        pct,
        rpm,
        speed: f64::from(rpm / f.max_rpm()),
        energy: db.map_or(0.0, |d| 10f64.powf(f64::from(d) / 10.0)),
        db,
        tone: tone_at(&f.tones, rpm),
    }
}

/// Allowed speeds per fan: 9 levels from the lowest allowed percent to 100, plus 0 if the profile lets the role
/// stop. Levels in an avoid band are dropped; a stopped fan is never in a band.
fn sets_of(m: &Model, p: &Profile) -> Result<Vec<FanSet>, String> {
    m.fans
        .iter()
        .map(|f| {
            let lo = lowest(f);
            let mut pcts: Vec<f32> = (0..9).map(|i| lo + (100.0 - lo) * i as f32 / 8.0).collect();
            if may_stop(f, p) && lo > 0.0 {
                pcts.insert(0, 0.0);
            }
            let opts: Vec<Opt> = pcts.into_iter().map(|v| opt(f, v)).filter(|o| band_top(f, o.rpm).is_none()).collect();
            if opts.is_empty() {
                return Err(format!("{}: no allowed speed", f.id));
            }
            Ok(FanSet { lo, opts })
        })
        .collect()
}

/// Makes a curve valid by raising percents only. Sorts by temperature and merges equal temperatures (higher percent
/// kept), keeps it monotone, out of avoid bands, and at most `MAX_SLOPE` per °C. Values between 0 and `lo` are
/// raised to `lo`: the runtime reads them as stopped, so they are meaningless, and a slow ramp out of 0 would run
/// the fan through a long stretch of them. Raising instead of lowering keeps cooling no worse than solved.
fn tidy(pts: &mut Vec<[f32; 2]>, f: &FanModel, lo: f32) {
    pts.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let mut merged: Vec<[f32; 2]> = Vec::with_capacity(pts.len());
    for p in pts.drain(..) {
        match merged.last_mut() {
            Some(last) if p[0] <= last[0] => last[1] = last[1].max(p[1]),
            _ => merged.push(p),
        }
    }
    *pts = merged;
    // Each pass only raises, so the loop ends. The cap is a guard.
    for _ in 0..100 {
        let before = pts.clone();
        for p in pts.iter_mut() {
            if let Some(top) = band_top(f, f.rpm(p[1])) {
                p[1] = p[1].max(f.percent(top) + 0.01).min(100.0);
            }
        }
        for i in 1..pts.len() {
            pts[i][1] = pts[i][1].max(pts[i - 1][1]);
        }
        for p in pts.iter_mut() {
            if p[1] > 0.0 && p[1] < lo {
                p[1] = lo;
            }
        }
        // Right to left, so each raise is seen by the points before it.
        for i in (0..pts.len().saturating_sub(1)).rev() {
            let need = pts[i + 1][1] - MAX_SLOPE * (pts[i + 1][0] - pts[i][0]);
            // Starting a fan is a step from 0 to `lo`, not a slope. Without this no fan could ever stop.
            if pts[i][1] > 0.0 || need > lo {
                pts[i][1] = pts[i][1].max(need);
            }
        }
        if *pts == before {
            break;
        }
    }
}

/// Raises the upper half of a curve by 1% for the settle check. True if anything moved.
fn raise_upper(c: &mut [[f32; 2]]) -> bool {
    let mut moved = false;
    let half = c.len() / 2;
    for p in &mut c[half..] {
        if p[1] < 100.0 {
            p[1] = (p[1] + 1.0).min(100.0);
            moved = true;
        }
    }
    moved
}

fn point(m: &Model, pc: f32, pg: f32, opts: &[Opt], ok: bool) -> Point {
    let rpm: Vec<f32> = opts.iter().map(|o| o.rpm).collect();
    let speeds: Vec<f32> = opts.iter().map(|o| o.speed as f32).collect();
    let (cpu, gpu) = m.thermal.temps(pc, pg, &speeds);
    Point {
        p_cpu: pc,
        p_gpu: pg,
        percent: opts.iter().map(|o| o.pct).collect(),
        cpu,
        gpu,
        cost: model::cost(m, &rpm),
        ok,
    }
}

/// Best speeds for one heat and budget, with the total overshoot (0 when within budget). Up to `EXACT_FANS` the
/// search is exact, then a finer pass around the result. Above, coordinate descent from all fans at top speed.
fn optimise(m: &Model, sets: &[FanSet], heat: [f64; 2], budget: [f64; 2], limit: [f32; 2]) -> (Vec<Opt>, f64) {
    let pick =
        |sets: &[FanSet], chosen: &[usize]| -> Vec<Opt> { chosen.iter().zip(sets).map(|(&j, s)| s.opts[j]).collect() };
    let ctx = Ctx::new(m, sets, heat, budget, limit);
    if sets.len() <= EXACT_FANS {
        let coarse = best_of(&ctx);
        let refined = refine(m, sets, &pick(sets, &coarse.chosen));
        let fine = best_of(&Ctx::new(m, &refined, heat, budget, limit));
        (pick(&refined, &fine.chosen), fine.ov)
    } else {
        let chosen = descend(&ctx);
        let (ov, _) = ctx.key(&chosen);
        (pick(sets, &chosen), ov)
    }
}

/// Finer options around the coarse choice: 5 values spaced a quarter of a coarse step apart. A stopped fan stays
/// stopped. The coarse choice itself is always among them, so the second pass can only do as well.
fn refine(m: &Model, sets: &[FanSet], coarse: &[Opt]) -> Vec<FanSet> {
    m.fans
        .iter()
        .zip(sets)
        .zip(coarse)
        .map(|((f, s), o)| {
            let mut opts: Vec<Opt> = if o.pct == 0.0 {
                vec![*o]
            } else {
                let q = (100.0 - s.lo) / 32.0;
                (-2..=2)
                    .map(|k| (o.pct + k as f32 * q).max(s.lo).min(100.0))
                    .filter(|&v| band_top(f, f.rpm(v)).is_none())
                    .map(|v| opt(f, v))
                    .collect()
            };
            opts.sort_by(|a, b| a.pct.total_cmp(&b.pct));
            opts.dedup_by(|a, b| a.pct == b.pct);
            FanSet { lo: s.lo, opts }
        })
        .collect()
}

/// Coordinate descent for more than `EXACT_FANS` fans: from all fans at top speed, take the best single or pair move
/// while it lowers the key. Starting feasible, it stays feasible, because an infeasible move has a larger overshoot.
fn descend(c: &Ctx) -> Vec<usize> {
    let n = c.sets.len();
    let mut cur: Vec<usize> = c.sets.iter().map(|s| s.opts.len() - 1).collect();
    let mut key = c.key(&cur);
    loop {
        let mut moves: Vec<Vec<usize>> = Vec::new();
        for i in 0..n {
            for j in 0..c.sets[i].opts.len() {
                let mut x = cur.clone();
                x[i] = j;
                moves.push(x);
            }
        }
        for i in 0..n {
            for k in i + 1..n {
                for j in 0..c.sets[i].opts.len() {
                    for jk in 0..c.sets[k].opts.len() {
                        let mut x = cur.clone();
                        x[i] = j;
                        x[k] = jk;
                        moves.push(x);
                    }
                }
            }
        }
        let mut best: Option<((f64, f32), Vec<usize>)> = None;
        for x in moves {
            let kx = c.key(&x);
            if better(kx, best.as_ref().map_or(key, |b| b.0)) {
                best = Some((kx, x));
            }
        }
        match best {
            Some((kx, x)) => {
                key = kx;
                cur = x;
            }
            None => return cur,
        }
    }
}

/// Lexicographic: lower overshoot first, then lower cost.
fn better(a: (f64, f32), b: (f64, f32)) -> bool {
    a.0 < b.0 || (a.0 == b.0 && a.1 < b.1)
}

/// Exact search over the options (branch and bound on the same key as `descend`).
fn best_of(c: &Ctx) -> Best {
    let n = c.sets.len();
    let top: Vec<f64> = c.sets.iter().map(|s| s.opts[s.opts.len() - 1].speed).collect();
    let flow: f64 = (0..n).map(|i| f64::from(c.m.thermal.c[i]) * top[i]).sum();
    let a = Acc { flow, energy: c.room_e, tone: 0.0, beats: 0 };
    let mut best = Best { ov: f64::INFINITY, cost: f32::INFINITY, chosen: vec![0; n] };
    c.dfs(0, a, &mut top.clone(), &mut vec![0; n], &mut best);
    best
}

impl<'a> Ctx<'a> {
    fn new(m: &'a Model, sets: &'a [FanSet], [pc, pg]: [f64; 2], budget: [f64; 2], limit: [f32; 2]) -> Self {
        let mut rest = vec![0.0; sets.len() + 1];
        for i in (0..sets.len()).rev() {
            rest[i] = rest[i + 1] + sets[i].opts[0].energy;
        }
        Self { m, sets, pc, pg, budget, limit, room_e: 10f64.powf(f64::from(m.room_db) / 10.0), rest }
    }

    /// Adds fan `i` at option `o`. Fans before `i` are at `chosen`. `prev` is the speed fan `i` had in `a`.
    fn assign(&self, a: Acc, chosen: &[usize], i: usize, o: &Opt, prev: f64) -> Acc {
        let fans = &self.m.fans;
        let new_beats = (0..i).filter(|&k| beat(&fans[k], &self.sets[k].opts[chosen[k]], &fans[i], o)).count();
        Acc {
            flow: a.flow + f64::from(self.m.thermal.c[i]) * (o.speed - prev),
            energy: a.energy + o.energy,
            tone: a.tone.max(o.tone),
            beats: a.beats + new_beats as u32,
        }
    }

    /// Overshoot over budget (never below 0) and cost. Unassigned fans sit at their top speed, which gives the
    /// lowest temperatures and so a lower bound for any completion.
    fn bound(&self, a: &Acc, speeds: &[f64], rest: f64) -> (f64, f32) {
        let th = &self.m.thermal;
        let (tc, tg) = eq55(th, a.flow, self.pc, self.pg, speeds[th.cpu_fan], speeds[th.gpu_fan]);
        let ov = (tc - self.budget[0]).max(tg - self.budget[1]).max(0.0);
        (ov, cost_of(a.energy + rest, a.tone, a.beats) + wear([tc, tg], self.limit) as f32)
    }

    fn dfs(&self, i: usize, a: Acc, speeds: &mut [f64], chosen: &mut [usize], best: &mut Best) {
        let (ov, cost) = self.bound(&a, speeds, self.rest[i]);
        if ov > best.ov || (ov == best.ov && cost >= best.cost) {
            return;
        }
        if i == self.sets.len() {
            best.ov = ov;
            best.cost = cost;
            best.chosen.copy_from_slice(chosen);
            return;
        }
        let prev = speeds[i];
        // Highest speed first, so a feasible point is found early and prunes the rest.
        for j in (0..self.sets[i].opts.len()).rev() {
            let o = self.sets[i].opts[j];
            let next = self.assign(a, chosen, i, &o, prev);
            speeds[i] = o.speed;
            chosen[i] = j;
            self.dfs(i + 1, next, speeds, chosen, best);
        }
        speeds[i] = prev;
    }

    /// Temperatures and cost of a complete choice, from scratch.
    fn evaluate(&self, chosen: &[usize]) -> (f64, f64, f32) {
        let n = self.sets.len();
        let mut a = Acc { flow: 0.0, energy: self.room_e, tone: 0.0, beats: 0 };
        let mut speeds = vec![0.0; n];
        for i in 0..n {
            let o = &self.sets[i].opts[chosen[i]];
            a = self.assign(a, chosen, i, o, 0.0);
            speeds[i] = o.speed;
        }
        let th = &self.m.thermal;
        let (tc, tg) = eq55(th, a.flow, self.pc, self.pg, speeds[th.cpu_fan], speeds[th.gpu_fan]);
        (tc, tg, cost_of(a.energy, a.tone, a.beats))
    }

    fn key(&self, chosen: &[usize]) -> (f64, f32) {
        let (tc, tg, cost) = self.evaluate(chosen);
        ((tc - self.budget[0]).max(tg - self.budget[1]).max(0.0), cost + wear([tc, tg], self.limit) as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use std::time::Instant;

    /// Small seeded generator, enough for random PCs.
    struct Rng(u64);
    impl Rng {
        fn unit(&mut self) -> f64 {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
        fn uniform(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.unit()
        }
    }

    const HEAT: Heat = Heat { cpu: [30.0, 75.0], gpu: [10.0, 105.0], limit: [90.0, 83.0] };

    fn profile(i: usize) -> Profile {
        Config::default().profiles.swap_remove(i)
    }

    /// A simulated PC: a CPU fan, case fans and a GPU fan.
    fn random_model(rng: &mut Rng, fans: usize) -> Model {
        let mut list = Vec::new();
        for i in 0..fans {
            let role = if i == 0 {
                Role::Cpu
            } else if i == fans - 1 {
                Role::Gpu
            } else {
                Role::Case
            };
            let max = rng.uniform(1200.0, 2200.0);
            let k = rng.uniform(45.0, 60.0);
            let level = rng.uniform(36.0, 44.0);
            list.push(FanModel {
                id: format!("test/{i}"),
                role,
                map: vec![[0.0, 300.0], [100.0, max as f32]],
                start: 25.0,
                stop: if role == Role::Case { 16.0 } else { 20.0 },
                noise: model::NoiseLaw { a: (level - k * max.log10()) as f32, k: k as f32 },
                tones: if i % 2 == 1 { vec![[500.0, 0.0], [1800.0, 4.0]] } else { vec![] },
                avoid: vec![],
                blades: if role == Role::Case { Some(7) } else { None },
            });
        }
        let c = list.iter().map(|f| if f.role == Role::Case { rng.uniform(6.0, 10.0) as f32 } else { 0.0 }).collect();
        let thermal = Thermal {
            room: rng.uniform(21.0, 27.0) as f32,
            c0: rng.uniform(4.0, 8.0) as f32,
            c,
            a_cpu: rng.uniform(0.2, 0.5) as f32,
            b_cpu: rng.uniform(0.1, 0.25) as f32,
            w_gpu: rng.uniform(0.7, 1.2) as f32,
            a_gpu: rng.uniform(0.08, 0.16) as f32,
            b_gpu: rng.uniform(0.07, 0.15) as f32,
            cpu_fan: 0,
            gpu_fan: fans - 1,
        };
        Model { room_db: 30.0, heat: None, fans: list, thermal }
    }

    /// Curve rules of config::check_drive, and the plan's slope and no-meaningless-values rules.
    fn check_curve(c: &[[f32; 2]], lo: f32, stop_ok: bool) {
        assert!(!c.is_empty() && c.len() <= 6, "{c:?}");
        for p in c {
            assert!((0.0..=120.0).contains(&p[0]) && (0.0..=100.0).contains(&p[1]), "{p:?}");
            assert!(p[1] >= lo - 1e-3 || (p[1] == 0.0 && stop_ok), "value {p:?} between 0 and stop in {c:?}");
        }
        for w in c.windows(2) {
            let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
            assert!(dx > 0.0 && dy >= 0.0, "not rising or not monotone: {c:?}");
            let step = if w[0][1] == 0.0 { lo } else { 0.0 };
            assert!(dy <= step + MAX_SLOPE * dx + 1e-3, "slope above {MAX_SLOPE} per C: {c:?}");
        }
    }

    #[test]
    fn fast_evaluation_matches_model() {
        let mut rng = Rng(11);
        for n in [6, 7] {
            let m = random_model(&mut rng, n);
            let sets = sets_of(&m, &profile(0)).unwrap();
            let ctx = Ctx::new(&m, &sets, [75.0, 105.0], [0.0, 0.0], HEAT.limit);
            for _ in 0..200 {
                let chosen: Vec<usize> = sets.iter().map(|s| (rng.unit() * s.opts.len() as f64) as usize).collect();
                let rpm: Vec<f32> = chosen.iter().zip(&sets).map(|(&j, s)| s.opts[j].rpm).collect();
                let speeds: Vec<f32> = chosen.iter().zip(&sets).map(|(&j, s)| s.opts[j].speed as f32).collect();
                let (tc, tg, cost) = ctx.evaluate(&chosen);
                assert!((cost - model::cost(&m, &rpm)).abs() < 1e-3, "cost {cost} vs {}", model::cost(&m, &rpm));
                let (mc, mg) = m.thermal.temps(75.0, 105.0, &speeds);
                assert!((tc as f32 - mc).abs() < 1e-3 && (tg as f32 - mg).abs() < 1e-3, "temps {tc} {tg} vs {mc} {mg}");
            }
        }
    }

    #[test]
    fn solutions_meet_budgets_curve_rules_and_stop_flags() {
        let mut rng = Rng(5);
        let mut times = Vec::new();
        for i in 0..12 {
            let m = random_model(&mut rng, if i % 3 == 2 { 7 } else { 6 });
            for p in [profile(0), profile(1)] {
                let t0 = Instant::now();
                let sol = solve(&m, &p, HEAT).unwrap();
                times.push(t0.elapsed().as_secs_f64() * 1e3);
                let sets = sets_of(&m, &p).unwrap();
                let (idle, cap) = idle_and_cap(&m, &p, HEAT, &sets);
                for (k, pt) in sol.points.iter().enumerate() {
                    let load = (k % LEVELS) as f32 / (LEVELS - 1) as f32;
                    if pt.ok {
                        let b = [budget(idle[0], cap[0], load, p.gamma), budget(idle[1], cap[1], load, p.gamma)];
                        assert!(
                            f64::from(pt.cpu) <= b[0] + 1e-3 && f64::from(pt.gpu) <= b[1] + 1e-3,
                            "point {k}: {} {} vs {b:?}",
                            pt.cpu,
                            pt.gpu
                        );
                    }
                    for ((f, s), &pct) in m.fans.iter().zip(&sets).zip(&pt.percent) {
                        assert!((pct == 0.0 && may_stop(f, &p)) || pct >= s.lo - 1e-3, "{} at {pct}", f.id);
                    }
                }
                for (f, s) in m.fans.iter().zip(&sets) {
                    let Drive::Curve { cpu, gpu } = &sol.drives[&f.id] else { panic!("{} is not a curve", f.id) };
                    assert!(!cpu.is_empty() || !gpu.is_empty());
                    match f.role {
                        Role::Cpu | Role::Pump => assert!(gpu.is_empty()),
                        Role::Gpu => assert!(cpu.is_empty()),
                        Role::Case | Role::Unknown => {}
                    }
                    for c in [cpu, gpu] {
                        if !c.is_empty() {
                            check_curve(c, s.lo, may_stop(f, &p));
                        }
                    }
                }
            }
        }
        let max = times.iter().copied().fold(0.0, f64::max);
        println!("solve time in dev: max {max:.0} ms, mean {:.0} ms", times.iter().sum::<f64>() / times.len() as f64);
    }

    #[test]
    fn settle_converges_and_holds_ceilings() {
        let mut rng = Rng(9);
        let p = profile(1);
        for i in 0..12 {
            let m = random_model(&mut rng, 6);
            let sol = solve(&m, &p, HEAT).unwrap();
            let all_full = vec![1.0; m.fans.len()];
            for (k, pt) in sol.points.iter().enumerate() {
                let (ct, gt, _) = settle(&m, &sol.drives, pt.p_cpu, pt.p_gpu)
                    .unwrap_or_else(|| panic!("model {i} point {k} does not settle"));
                if k % LEVELS == LEVELS - 1 {
                    let (fc, fg) = m.thermal.temps(pt.p_cpu, pt.p_gpu, &all_full);
                    if fc <= p.cpu_ceiling && fg <= p.gpu_ceiling {
                        assert!(
                            ct <= p.cpu_ceiling + 0.5 && gt <= p.gpu_ceiling + 0.5,
                            "model {i} point {k}: {ct} {gt}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn forecast_follows_the_fans() {
        let m = random_model(&mut Rng(3), 6);
        let fixed =
            |v: f32| -> BTreeMap<String, Drive> { m.fans.iter().map(|f| (f.id.clone(), Drive::Manual(v))).collect() };
        let at = |d: &BTreeMap<String, Drive>, load| forecast(&m, d, [load; 2]).unwrap();
        let (slow, fast) = (at(&fixed(40.0), 1.0), at(&fixed(80.0), 1.0));
        assert!(fast.db > slow.db + 5.0 && fast.cpu < slow.cpu && fast.gpu < slow.gpu, "{slow:?} {fast:?}");
        assert!(at(&fixed(40.0), 0.0).cpu < slow.cpu);
        // A follower does what its leader does.
        let mut same = fixed(40.0);
        same.insert("test/2".into(), Drive::Same { fan: "test/1".into(), offset: 0.0 });
        assert_eq!(at(&same, 1.0), slow);
        same.insert("test/1".into(), Drive::Firmware);
        assert_eq!(forecast(&m, &same, [1.0; 2]), None);
    }

    #[test]
    fn optimised_is_no_worse_than_equal_speed() {
        let mut rng = Rng(21);
        let p = profile(1);
        let mut gains = Vec::new();
        for _ in 0..12 {
            let m = random_model(&mut rng, 6);
            let sol = solve(&m, &p, HEAT).unwrap();
            let pt = &sol.points[3 * LEVELS - 1];
            let (_, _, pcts) = settle(&m, &sol.drives, pt.p_cpu, pt.p_gpu).unwrap();
            let rpm: Vec<f32> = m.fans.iter().zip(&pcts).map(|(f, &q)| f.rpm(q)).collect();
            let opt_cost = model::cost(&m, &rpm);
            // Lowest equal percent for every fan that meets the ceilings at full combined heat, in 0.5% steps.
            for step in 0..=200 {
                let q = step as f32 * 0.5;
                let rpm: Vec<f32> = m.fans.iter().map(|f| f.rpm(q)).collect();
                let speeds: Vec<f32> = m.fans.iter().zip(&rpm).map(|(f, r)| r / f.max_rpm()).collect();
                let (c, g) = m.thermal.temps(pt.p_cpu, pt.p_gpu, &speeds);
                if c <= p.cpu_ceiling && g <= p.gpu_ceiling {
                    gains.push(model::cost(&m, &rpm) - opt_cost);
                    break;
                }
            }
        }
        gains.sort_by(|a, b| a.total_cmp(b));
        let mean = gains.iter().sum::<f32>() / gains.len() as f32;
        println!(
            "cost below the best equal speed in dB, penalties included, {} cases: median {:.2}, mean {mean:.2}",
            gains.len(),
            gains[gains.len() / 2]
        );
        assert!(mean >= 0.0, "mean gain {mean}");
    }

    #[test]
    fn exact_search_matches_brute_force() {
        let mut rng = Rng(51);
        for _ in 0..4 {
            let m = random_model(&mut rng, 3);
            let sets = sets_of(&m, &profile(0)).unwrap();
            for budget in [[60.0, 50.0], [75.0, 60.0], [30.0, 30.0]] {
                let ctx = Ctx::new(&m, &sets, [75.0, 105.0], budget, HEAT.limit);
                let found = best_of(&ctx);
                // Every combination, with the same key.
                let mut best = (f64::INFINITY, f32::INFINITY);
                let mut idx = vec![0usize; sets.len()];
                loop {
                    let k = ctx.key(&idx);
                    if better(k, best) {
                        best = k;
                    }
                    let mut i = 0;
                    while i < idx.len() {
                        idx[i] += 1;
                        if idx[i] < sets[i].opts.len() {
                            break;
                        }
                        idx[i] = 0;
                        i += 1;
                    }
                    if i == idx.len() {
                        break;
                    }
                }
                assert!(
                    (found.ov - best.0).abs() < 1e-6 && (found.cost - best.1).abs() < 1e-3,
                    "{budget:?}: search {} {} vs brute force {} {}",
                    found.ov,
                    found.cost,
                    best.0,
                    best.1
                );
            }
        }
    }

    #[test]
    fn impossible_ceiling_gives_not_ok_and_full_speed() {
        let mut rng = Rng(31);
        let m = random_model(&mut rng, 6);
        let mut p = profile(1);
        p.cpu_ceiling = 50.0;
        p.gpu_ceiling = 50.0;
        let sol = solve(&m, &p, HEAT).unwrap();
        let full = &sol.points[3 * LEVELS - 1];
        assert!(!full.ok);
        // Case fans cool both components, so the best overshoot keeps them at top speed.
        for (f, &pct) in m.fans.iter().zip(&full.percent) {
            if f.role == Role::Case {
                assert!(pct >= 99.0, "{} at {pct}", f.id);
            }
        }
    }

    #[test]
    fn avoid_bands_are_respected() {
        let mut rng = Rng(41);
        let mut m = random_model(&mut rng, 6);
        for i in [1, 2] {
            m.fans[i].avoid = vec![[700.0, 1100.0]];
        }
        let p = profile(1);
        let sol = solve(&m, &p, HEAT).unwrap();
        for pt in &sol.points {
            for (f, &pct) in m.fans.iter().zip(&pt.percent) {
                assert!(band_top(f, f.rpm(pct)).is_none(), "{} at {pct} is in a band", f.id);
            }
        }
        for f in &m.fans {
            let Drive::Curve { cpu, gpu } = &sol.drives[&f.id] else { panic!() };
            for &[_, y] in cpu.iter().chain(gpu.iter()) {
                assert!(band_top(f, f.rpm(y)).is_none(), "{} curve point {y} is in a band", f.id);
            }
        }
    }

    /// Balanced lets the GPU fan stop. An idle GPU must really get that, and case fans must not stop.
    #[test]
    fn one_curve_is_steady_and_holds_every_load() {
        let mut rng = Rng(11);
        let mut quiet = 0;
        for _ in 0..40 {
            let m = random_model(&mut rng, 6);
            let p = Profile::one_curve();
            let sol = solve(&m, &p, HEAT).unwrap();
            let (c, g, full) = settle(&m, &sol.drives, HEAT.cpu[1], HEAT.gpu[1]).unwrap();
            let (_, _, idle) = settle(&m, &sol.drives, HEAT.cpu[0], HEAT.gpu[0]).unwrap();
            if !sol.points.iter().all(|p| p.ok) {
                continue;
            }
            quiet += 1;
            assert!(c <= p.cpu_ceiling && g <= p.gpu_ceiling, "{c} {g}");
            // Quiet at idle, and where full load is quiet too, only the bend may add a little.
            let over = |p: &[f32]| m.level(p) - m.room_db;
            let low: Vec<f32> = m.fans.iter().map(|f| lowest(f) + 1.0).collect();
            assert!(over(&idle) <= QUIET_DB.max(over(&low)) + 0.5, "{} dB at idle", over(&idle));
            for ((f, a), b) in m.fans.iter().zip(&full).zip(&idle) {
                assert!(*b >= lowest(f) || f.role == Role::Gpu && *b == 0.0, "{b}");
                assert!(over(&full) > QUIET_DB || *b == 0.0 || a - b < 12.0, "{:?}: {b} idle, {a} full", f.role);
            }
            let mut cfg = Config { profiles: vec![Profile { fans: sol.drives, ..p }], ..Config::default() };
            cfg.active = cfg.profiles[0].name.clone();
            cfg.check().unwrap();
        }
        assert!(quiet > 20, "{quiet}");
    }

    #[test]
    fn idle_gpu_fan_stays_stopped_in_balanced() {
        let mut rng = Rng(77);
        for _ in 0..20 {
            let m = random_model(&mut rng, 6);
            let sol = solve(&m, &profile(1), HEAT).unwrap();
            let (_, _, pct) = settle(&m, &sol.drives, HEAT.cpu[0], HEAT.gpu[0]).unwrap();
            assert_eq!(pct[5], 0.0);
            assert!(pct[..5].iter().all(|&p| p > 0.0), "{pct:?}");
        }
    }
}
