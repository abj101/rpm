//! The 1 Hz control loop and every safety limit.
#![allow(dead_code)] // until the app uses it

use crate::{
    config::{Config, Drive, FanCfg, Role},
    hw::{Fan, Hw, Mode, Snapshot},
    model::{FanModel, Model},
};
use std::collections::{BTreeMap, BTreeSet};

// Sensors (section 5.8, invariant 4).
const CPU_ID: &str = "cpu";
const GPU_ID: &str = crate::hw::GPU;
const VRM_ID: &str = "ite/temp4";
/// Readings outside this range count as missing.
const TEMP_MIN_C: f32 = -20.0;
const TEMP_MAX_C: f32 = 120.0;
/// Ticks without a valid reading before a sensor counts as lost (3 s).
const LOST_TICKS: u32 = 3;
/// CPU readings bit-identical for this many ticks in a row count as frozen. The GPU reports whole
/// degrees, so it is not checked this way.
const FROZEN_TICKS: u32 = 30;
/// Valid readings needed before the first write.
const NEEDED_READINGS: u32 = 3;
const RISE_TAU_S: f32 = 4.0;
const FALL_TAU_S: f32 = 20.0;
/// The same for a flat profile. A chip jumps 20 °C in 3 s and no fan can stop that, so only lasting heat counts.
const FLAT_TAU_S: [f32; 2] = [30.0, 90.0];
const HYSTERESIS_C: f32 = 3.0;
/// Fans that depend on a lost sensor run at least this.
const LOST_PERCENT: f32 = 70.0;

// Abort and override (sections 5.4 and 5.8).
/// The abort holds until the temperatures are this far below their limits.
const ABORT_MARGIN_C: f32 = 5.0;
/// It starts after this long at a limit, or at once this far above it. That is still below the maker's maximum.
const ABORT_AFTER_S: f32 = 5.0;
const ABORT_NOW_C: f32 = 3.0;
/// A profile ceiling plus this margin skips the filter and the slew for the fans that follow it.
const OVERRIDE_MARGIN_C: f32 = 5.0;

// Stopping and starting (section 5.8).
const MIN_RUN_S: f32 = 90.0;
const MIN_OFF_S: f32 = 60.0;
/// A running fan stops only when its controlling temperature is this far below its start temperature.
const STOP_BELOW_START_C: f32 = 8.0;
/// GPU fans never start from stopped below this temperature, unless the profile forbids stopping.
const GPU_START_C: f32 = 50.0;
/// Lowest duty that the card accepts, and the duty below which a GPU fan counts as stopped.
const GPU_MIN_PCT: f32 = 30.0;
/// A board fan starts at its start percent for this long.
const START_KICK_S: f32 = 2.0;
const START_KICK_PCT: f32 = 60.0;
/// For board fans whose stop and start percent were never measured.
const UNKNOWN_STOP_PCT: f32 = 20.0;
const UNKNOWN_START_PCT: f32 = 30.0;
/// Dwell timer start value: long enough that the first start or stop is never delayed.
const NEVER_S: f32 = 1.0e9;
/// Floors of fans that may not stop (section 5.8 rule 4).
const FLOOR_CPU_CASE_PCT: f32 = 20.0;
const FLOOR_PUMP_PCT: f32 = 60.0;

// Slew (section 5.8 rule 3). Loudness per second with a model, percent per second without one.
const RISE_DB_PER_S: f32 = 0.5;
const FALL_DB_PER_S: f32 = 0.2;
const RISE_PCT_PER_S: f32 = 3.0;
const FALL_PCT_PER_S: f32 = 1.0;
/// Every slew step moves at least this far, so a flat or odd map cannot stall a fan.
const MIN_STEP_PCT: f32 = 0.1;
/// A write happens when the value moved this far, or after this long without one.
const WRITE_STEP_PCT: f32 = 0.5;
const STALE_S: f32 = 10.0;
/// First write of a fan with no model and no RPM to go on.
const FIRST_WRITE_PCT: f32 = 50.0;

// Ownership and writes (invariants 7 and 9).
/// Readback this far from our last write counts as a mismatch. Covers rounding to 1/255 and to whole GPU percent.
const MISMATCH_PCT: f32 = 1.5;
/// Mismatches in a row before we give the fan back.
const MISMATCH_TICKS: u32 = 2;
/// Age of the last write before a GPU fan's reading is compared with it.
const GPU_SETTLE_S: f32 = 2.0;
/// Failed writes in a row before we release the fan and keep retrying.
const WRITE_FAILS_RELEASE: u32 = 5;
/// Used if the arithmetic ever produces a NaN. Loud, but safe.
const SAFE_PCT: f32 = 100.0;

// Stalled fans (invariant 5).
/// Time after a command to turn before a fan that reads 0 RPM counts against it.
const SPIN_UP_S: f32 = 3.0;
const STALL_S: f32 = 5.0;
const KICK_S: f32 = 2.0;
const RETRY_S: f32 = 60.0;
/// Other controlled fans run at least this while a fan is stalled.
const STALL_FLOOR_PCT: f32 = 60.0;

/// The dt given to `tick` is clamped to this range.
const DT_MIN_S: f32 = 0.1;
const DT_MAX_S: f32 = 5.0;

/// What one tick saw and did, for the window.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub snapshot: Snapshot,
    /// Percent asked for by fan id. A fan under firmware control is missing.
    pub target: BTreeMap<String, f32>,
    /// Current problems in plain words, empty when all is well. A problem stays listed as long as it lasts.
    pub alerts: Vec<String>,
}

pub struct Control {
    cfg: Config,
    model: Option<Model>,
    cpu: Sensor,
    gpu: Sensor,
    vrm: Sensor,
    fans: BTreeMap<String, FanState>,
    /// Fan ids of the last snapshot, so `release` can give back all of them.
    ids: BTreeSet<String>,
    /// Seconds at a limit without a break.
    over_s: f32,
    /// Set while an abort limit holds.
    latched: bool,
    /// Set while the watchdog reports an error.
    beat_err: Option<String>,
}

impl Control {
    /// Runs the active profile of `cfg`, which was already checked by `Config::load`.
    /// Without a model the percent-based slew limits apply and there are no avoid bands.
    pub fn new(cfg: &Config, model: Option<&Model>) -> Self {
        Self {
            cfg: cfg.clone(),
            model: model.cloned(),
            cpu: Sensor::default(),
            gpu: Sensor::default(),
            vrm: Sensor::default(),
            fans: BTreeMap::new(),
            ids: BTreeSet::new(),
            over_s: 0.0,
            latched: false,
            beat_err: None,
        }
    }

    /// New settings, for example another profile. Fans move there at the normal rate, without a jump.
    /// Also forgets that another program took a fan, so the user can retry.
    pub fn configure(&mut self, cfg: &Config, model: Option<&Model>) {
        self.cfg = cfg.clone();
        self.model = model.cloned();
        for st in self.fans.values_mut() {
            st.given_up = false;
            st.mismatch = 0;
            st.fails = 0;
        }
    }

    /// Reads the sensors, decides, writes what changed, and calls `beat`. Call it every second.
    /// `dt` is the time since the last call in seconds. Never panics and never blocks on purpose.
    pub fn tick(&mut self, hw: &mut dyn Hw, dt: f32) -> Status {
        let dt = if dt.is_finite() { dt.clamp(DT_MIN_S, DT_MAX_S) } else { DT_MIN_S };
        let snap = hw.read();
        let mut alerts = Vec::new();

        let read = |id: &str| snap.temps.iter().find(|t| t.id == id).and_then(|t| t.celsius);
        let gpu_present = snap.temps.iter().any(|t| t.id == GPU_ID);
        let vrm_present = snap.temps.iter().any(|t| t.id == VRM_ID);
        let flat = self.cfg.profiles.iter().any(|p| p.name == self.cfg.active && p.flat);
        let tau = if flat { FLAT_TAU_S } else { [RISE_TAU_S, FALL_TAU_S] };
        let cpu = self.cpu.observe(read(CPU_ID), true, tau, dt);
        let gpu = self.gpu.observe(read(GPU_ID), false, tau, dt);
        let vrm = self.vrm.observe(read(VRM_ID), false, tau, dt);

        if cpu.lost {
            let why = if cpu.frozen { "frozen" } else { "lost" };
            alerts.push(format!("CPU temperature {why}: fans that follow it run at least {LOST_PERCENT} %"));
        }
        if gpu_present && gpu.lost {
            alerts.push("GPU temperature lost: GPU fans are handed back to the card".into());
        }

        // Abort latch: trips on a valid raw reading, clears only when every limit is 5 °C lower.
        let [max_cpu, max_gpu, max_vrm] = [CPU_ID, GPU_ID, VRM_ID].map(|id| snap.limit(id));
        let above = |by: f32| {
            [(cpu.raw, max_cpu), (gpu.raw, max_gpu), (vrm.raw, max_vrm)]
                .iter()
                .any(|(t, max)| t.is_some_and(|t| t >= max + by))
        };
        self.over_s = if above(0.0) { self.over_s + dt } else { 0.0 };
        let trip = self.over_s >= ABORT_AFTER_S || above(ABORT_NOW_C);
        let cool = cpu.raw.is_some_and(|t| t < max_cpu - ABORT_MARGIN_C)
            && (!gpu_present || gpu.raw.is_some_and(|t| t < max_gpu - ABORT_MARGIN_C))
            && (!vrm_present || vrm.raw.is_some_and(|t| t < max_vrm - ABORT_MARGIN_C));
        if trip {
            self.latched = true;
        } else if cool {
            self.latched = false;
        }
        let abort = self.latched;
        if abort {
            alerts.push("Abort limit reached: every fan at 100 % until 5 °C below the limit".into());
        }

        // Nothing is written before the readings are trusted (section 5.8 rule 10).
        let ready = self.cpu.valid_seen_enough() && (!gpu_present || self.gpu.valid_seen_enough());
        self.ids = snap.fans.iter().map(|f| f.id.clone()).collect();
        let profile = self.cfg.profiles.iter().find(|p| p.name == self.cfg.active).cloned();
        let drives = profile.as_ref().map(|p| p.fans.clone()).unwrap_or_default();
        let mut target = BTreeMap::new();

        // Fans that are not listed, or listed as Firmware, are not ours.
        for fan in &snap.fans {
            if matches!(drives.get(&fan.id), None | Some(Drive::Firmware)) {
                self.free(hw, &fan.id, &fan.name, &mut alerts);
            }
        }

        if let Some(p) = profile.as_ref().filter(|_| ready) {
            let cpu_hot = cpu.raw.is_some_and(|t| t >= p.cpu_ceiling + OVERRIDE_MARGIN_C);
            let gpu_hot = gpu.raw.is_some_and(|t| t >= p.gpu_ceiling + OVERRIDE_MARGIN_C);
            let stalled: BTreeSet<String> =
                self.fans.iter().filter(|(_, s)| s.stalled).map(|(k, _)| k.clone()).collect();
            let ctx = Ctx {
                dt,
                abort,
                stop_case: p.stop_case,
                stop_gpu: p.stop_gpu,
                gpu_lost: gpu.lost,
                gpu_temp: gpu.held,
                stalled: &stalled,
            };
            // Curve and manual fans first, then the fans that follow them.
            let mut done: BTreeMap<String, f32> = BTreeMap::new();
            let mut reqs: BTreeMap<String, Req> = BTreeMap::new();
            for same_pass in [false, true] {
                for fan in &snap.fans {
                    let Some(drive) = drives.get(&fan.id) else { continue };
                    if matches!(drive, Drive::Same { .. }) != same_pass {
                        continue;
                    }
                    let req = match drive {
                        Drive::Firmware => continue,
                        Drive::Manual(v) => {
                            let floor = if cpu.lost { LOST_PERCENT } else { 0.0 };
                            Req { pct: *v, floor, fixed: true, ..Req::default() }
                        }
                        Drive::Curve { cpu: cc, gpu: gc } => curve_req(cc, gc, cpu, gpu, cpu_hot, gpu_hot),
                        Drive::Same { fan: from, offset } => {
                            // Follows the other fan's percent, and keeps that fan's sensor floor.
                            let t = reqs.get(from).copied().unwrap_or_default();
                            Req {
                                // Not driven by us right now, for example taken by another program: use what it should do.
                                pct: done.get(from).copied().unwrap_or(t.pct) + offset,
                                floor: t.floor,
                                ctrl: t.ctrl,
                                hot: t.hot,
                                curve: false,
                                fixed: t.fixed,
                            }
                        }
                    };
                    reqs.insert(fan.id.clone(), req);
                    if let Some(d) = self.drive_fan(hw, fan, req, &ctx, &mut alerts) {
                        done.insert(fan.id.clone(), d);
                        target.insert(fan.id.clone(), d);
                    }
                }
            }
        }

        // Always beat, also when something above failed. A failed beat means the watchdog gave every fan
        // back to the firmware, so the next tick writes them again.
        match hw.beat() {
            Ok(()) => self.beat_err = None,
            Err(e) => {
                for st in self.fans.values_mut() {
                    st.written = None;
                }
                self.beat_err = Some(e);
            }
        }
        if let Some(e) = &self.beat_err {
            alerts.push(format!("Watchdog: {e}; fans went back to the firmware and will be taken again"));
        }
        Status { snapshot: snap, target, alerts }
    }

    /// Gives every fan back to the firmware: before sleep, or when the user pauses rpm. The next `tick`
    /// starts afresh: it needs 3 valid readings before it writes again.
    pub fn release(&mut self, hw: &mut dyn Hw) -> Result<(), String> {
        let ids: BTreeSet<String> = self.ids.iter().chain(self.fans.keys()).cloned().collect();
        let failed: BTreeMap<String, String> =
            ids.into_iter().filter_map(|id| hw.release(&id).err().map(|e| (id, e))).collect();
        *self = Self::new(&self.cfg, self.model.as_ref());
        // Remembered as held, so that calling this again, or the next tick, tries them again.
        for id in failed.keys() {
            self.fans.insert(id.clone(), FanState { held: true, ..FanState::new(None, None) });
        }
        if failed.is_empty() { Ok(()) } else { Err(failed.iter().map(|(id, e)| format!("{id}: {e}; ")).collect()) }
    }

    /// Gives a fan back if we hold it, then forgets it. Tried again on every tick until it works.
    fn free(&mut self, hw: &mut dyn Hw, id: &str, name: &str, alerts: &mut Vec<String>) {
        let Some(st) = self.fans.get_mut(id) else { return };
        if give_back(hw, id, name, st, alerts) {
            self.fans.remove(id);
        }
    }

    /// One controlled fan for one tick. Returns the percent it is asked for, or `None` when it is with the
    /// firmware.
    fn drive_fan(&mut self, hw: &mut dyn Hw, fan: &Fan, req: Req, ctx: &Ctx, alerts: &mut Vec<String>) -> Option<f32> {
        let id = fan.id.as_str();
        let name = if fan.name.is_empty() { id } else { fan.name.as_str() };
        let cfg = self.cfg.fans.iter().find(|f| f.id == id).cloned();
        let role = cfg.as_ref().map(|c| c.role);
        let gpu = crate::hw::is_gpu(id) || role == Some(Role::Gpu);
        let may_stop = match role {
            Some(Role::Case) => ctx.stop_case,
            Some(Role::Gpu) => ctx.stop_gpu,
            _ => false,
        };
        let stop_at = if gpu { GPU_MIN_PCT } else { known(cfg.as_ref().map(|c| c.stop), UNKNOWN_STOP_PCT) };
        let start_at = if gpu { GPU_MIN_PCT } else { known(cfg.as_ref().map(|c| c.start), UNKNOWN_START_PCT) };
        let model_fan = self.model.as_ref().and_then(|m| m.fans.iter().find(|f| f.id == id));
        let st = self.fans.entry(id.to_string()).or_insert_with(|| FanState::new(fan.rpm, model_fan));
        st.since_write += ctx.dt;

        // Invariant 7: a fan we set that reads another duty, or the firmware, twice in a row is not ours any more.
        // The reading may lag one tick behind our write, so a value that matches the write before is fine.
        // The graphics driver may take longer, so a GPU fan is judged only once its last write has settled.
        if let Some(w) = st.written.filter(|_| !gpu || st.since_write >= GPU_SETTLE_S) {
            let bad = match fan.mode {
                Mode::Firmware => true,
                Mode::Software => fan.duty.is_some_and(|d| {
                    (d - w).abs() > MISMATCH_PCT && st.prev_written.is_none_or(|p| (d - p).abs() > MISMATCH_PCT)
                }),
                Mode::Unknown => false,
            };
            st.mismatch = if bad { st.mismatch + 1 } else { 0 };
            if st.mismatch >= MISMATCH_TICKS {
                st.given_up = true;
                st.mismatch = 0;
            }
        }
        if st.given_up {
            give_back(hw, id, name, st, alerts);
            alerts.push(format!("Another program controls {name}, so rpm let it go. Press Save to retry."));
            return None;
        }

        // Safety override: every controlled fan at 100 %, and it may start a stopped fan at once.
        if ctx.abort {
            if !st.running {
                st.start_temp = req.ctrl;
            }
            st.running = true;
            st.on_s = 0.0;
            st.kick_s = 0.0;
            st.cur = 100.0;
            return emit(hw, id, name, gpu, st, Some(100.0), alerts);
        }

        // Invariant 4: a GPU fan on a curve goes back to the card while the GPU sensor is lost.
        if gpu && req.curve && ctx.gpu_lost {
            st.running = false;
            st.cur = 0.0;
            st.off_s = 0.0;
            st.kick_s = 0.0;
            st.start_temp = None;
            return emit(hw, id, name, gpu, st, None, alerts);
        }

        // Limits: avoid bands first, then the fan's own range, then the safety floors.
        let mut want = req.pct;
        if let Some(m) = model_fan {
            let rpm = m.rpm(want);
            if let Some([lo, hi]) = m.band(rpm) {
                want = m.percent(if rpm - lo <= hi - rpm { lo } else { hi });
            }
        }
        if let Some(c) = &cfg {
            want = want.max(c.min).min(c.max);
        }
        // Safety floors: lost sensor, a stalled fan elsewhere, and fans that may not stop. They are hard,
        // so they hold on the written value and may start a stopped fan at once.
        let others_stalled = ctx.stalled.iter().any(|s| s.as_str() != id);
        let mut hard = req.floor;
        if others_stalled {
            hard = hard.max(STALL_FLOOR_PCT);
        }
        if !may_stop {
            hard = hard.max(floor_of(cfg.as_ref()));
        }
        want = want.max(hard);
        let forced = req.floor > 0.0 || others_stalled;

        // Stop and start (section 5.8 rule 4).
        let by_hand = req.fixed && req.pct > 0.0;
        let off_by_hand = req.fixed && !by_hand && !forced;
        let mut started = false;
        if !st.running {
            let asks = want >= start_at
                && (st.off_s >= MIN_OFF_S || req.hot || forced)
                && (!gpu || ctx.gpu_temp.is_some_and(|t| t >= GPU_START_C));
            if !may_stop || by_hand || (asks && !off_by_hand) {
                st.running = true;
                st.on_s = 0.0;
                st.start_temp = req.ctrl;
                st.cur = if gpu { want.max(GPU_MIN_PCT) } else { want.max(start_at) };
                st.kick_s = if gpu { 0.0 } else { START_KICK_S };
                st.zero_s = 0.0;
                started = true;
            } else {
                st.off_s += ctx.dt;
                return emit(hw, id, name, gpu, st, stopped_pct(gpu), alerts);
            }
        } else {
            st.on_s += ctx.dt;
            let temp_ok = match (req.ctrl, st.start_temp) {
                (Some(t), Some(s)) => t <= s - STOP_BELOW_START_C,
                _ => true,
            };
            let rest = want < stop_at && st.on_s >= MIN_RUN_S && temp_ok;
            if may_stop && !by_hand && (off_by_hand || rest) {
                st.running = false;
                st.off_s = 0.0;
                st.start_temp = None;
                st.cur = 0.0;
                st.kick_s = 0.0;
                return emit(hw, id, name, gpu, st, stopped_pct(gpu), alerts);
            }
            // A running fan stays at its minimum turning speed.
            want = want.max(stop_at);
        }

        // Slew, the start kick, or no slew at all when the safety override is on.
        let d = if st.kick_s > 0.0 {
            st.kick_s -= ctx.dt;
            // The duty that started it in the calibration does not always start it again.
            st.cur.max(START_KICK_PCT.min(cfg.as_ref().map_or(100.0, |c| c.max)))
        } else if req.hot && !started {
            st.cur = want;
            want
        } else {
            st.cur = slew(st.cur, want, ctx.dt, model_fan);
            st.cur
        };
        let d = d.max(hard);

        // Invariant 5: a fan commanded to turn that reads 0 RPM is kicked to 100 %, then retried every minute.
        let rpm = fan.rpm;
        let commanded = st.running && d >= stop_at;
        let mut d = d;
        if st.stall_kick_s > 0.0 {
            st.stall_kick_s -= ctx.dt;
            d = 100.0;
            if st.stall_kick_s <= 0.0 {
                st.stall_kick_s = 0.0;
                st.stalled = rpm == Some(0.0);
                st.retry_s = RETRY_S;
                st.zero_s = 0.0;
            }
        } else if st.stalled {
            if rpm.is_some_and(|r| r > 0.0) {
                st.stalled = false;
            } else {
                st.retry_s -= ctx.dt;
                if st.retry_s <= 0.0 {
                    st.stall_kick_s = KICK_S;
                    st.retry_s = RETRY_S;
                }
            }
        } else if commanded && rpm == Some(0.0) {
            st.zero_s += ctx.dt;
            if st.zero_s >= SPIN_UP_S + STALL_S {
                st.stall_kick_s = KICK_S;
                st.zero_s = 0.0;
                d = 100.0;
            }
        } else {
            st.zero_s = 0.0;
        }
        if st.stalled {
            alerts.push(format!(
                "{name} does not turn (0 RPM) after a kick; the other fans run at least {STALL_FLOOR_PCT} %"
            ));
        }

        emit(hw, id, name, gpu, st, Some(d), alerts)
    }
}

/// 0 means that the fan was never measured.
fn known(v: Option<f32>, default: f32) -> f32 {
    v.filter(|v| *v > 0.0).unwrap_or(default)
}

/// Percent that `stop` means for a fan: board fans get 0 %, GPU fans go back to the card.
fn stopped_pct(gpu: bool) -> Option<f32> {
    if gpu { None } else { Some(0.0) }
}

/// Lowest percent a fan may run at when it may not stop (section 5.8 rule 4).
fn floor_of(c: Option<&FanCfg>) -> f32 {
    match c {
        None => FLOOR_PUMP_PCT,
        Some(c) => {
            let role = match c.role {
                // Measured: it keeps turning just above `stop`.
                Role::Case if c.stop > 0.0 => (c.stop + 1.0).min(FLOOR_CPU_CASE_PCT),
                Role::Cpu | Role::Case => FLOOR_CPU_CASE_PCT,
                Role::Gpu => GPU_MIN_PCT,
                Role::Pump | Role::Unknown => FLOOR_PUMP_PCT,
            };
            c.min.max(c.stop).max(role)
        }
    }
}

/// Inputs of one tick that the fan rules need, shared by all fans.
struct Ctx<'a> {
    dt: f32,
    abort: bool,
    stop_case: bool,
    stop_gpu: bool,
    gpu_lost: bool,
    gpu_temp: Option<f32>,
    stalled: &'a BTreeSet<String>,
}

/// What a drive asks for in one tick, before the fan's own rules.
#[derive(Clone, Copy, Debug, Default)]
struct Req {
    pct: f32,
    /// Safety floor from a lost sensor this drive depends on.
    floor: f32,
    /// Temperature that decided the request, for the stop rule.
    ctrl: Option<f32>,
    /// A profile ceiling is exceeded by 5 °C on a sensor this drive reads.
    hot: bool,
    /// Drive is a curve, so a lost GPU sensor hands it back to the card.
    curve: bool,
    /// A speed set by hand: 0 is off and anything else turns the fan, with no waiting and no temperature rule.
    fixed: bool,
}

/// Percent asked for by a curve pair, the higher of the CPU and GPU curve (section 5.8).
fn curve_req(cc: &[[f32; 2]], gc: &[[f32; 2]], cpu: Seen, gpu: Seen, cpu_hot: bool, gpu_hot: bool) -> Req {
    let part = |points: &[[f32; 2]], s: Seen, hot: bool| -> Option<f32> {
        if points.is_empty() {
            return None;
        }
        if s.lost {
            return Some(LOST_PERCENT);
        }
        // Over the override margin the raw reading counts, not the filtered one.
        let t = if hot { s.raw } else { s.held };
        Some(t.and_then(|t| interp(points, t)).unwrap_or(LOST_PERCENT))
    };
    let c = part(cc, cpu, cpu_hot);
    let g = part(gc, gpu, gpu_hot);
    let use_gpu = match (c, g) {
        (Some(c), Some(g)) => g > c,
        (None, Some(_)) => true,
        _ => false,
    };
    Req {
        pct: c.unwrap_or(0.0).max(g.unwrap_or(0.0)),
        floor: if (c.is_some() && cpu.lost) || (g.is_some() && gpu.lost) { LOST_PERCENT } else { 0.0 },
        ctrl: match (c, g) {
            (None, None) => None,
            _ if use_gpu => gpu.held,
            _ => cpu.held,
        },
        hot: (!cc.is_empty() && cpu_hot) || (!gc.is_empty() && gpu_hot),
        curve: true,
        fixed: false,
    }
}

/// Value at `x` on `[x, y]` points sorted by x: linear between them, flat outside. `None` without points.
fn interp(p: &[[f32; 2]], x: f32) -> Option<f32> {
    let first = p.first()?;
    let last = p.last()?;
    if x <= first[0] {
        return Some(first[1]);
    }
    if x >= last[0] {
        return Some(last[1]);
    }
    for w in p.windows(2) {
        let [a, b] = w else { continue };
        if x <= b[0] {
            let span = b[0] - a[0];
            return Some(if span > 0.0 { a[1] + (x - a[0]) / span * (b[1] - a[1]) } else { b[1] });
        }
    }
    Some(last[1])
}

/// Moves `cur` towards `target`: by loudness when the fan has a model, by percent otherwise.
fn slew(cur: f32, target: f32, dt: f32, m: Option<&FanModel>) -> f32 {
    let next = m.and_then(|m| model_step(m, cur, target, dt)).unwrap_or_else(|| {
        if target > cur { (cur + RISE_PCT_PER_S * dt).min(target) } else { (cur - FALL_PCT_PER_S * dt).max(target) }
    });
    // Never so small a step that the fan gets stuck, and never past the target.
    let next =
        if (next - cur).abs() < MIN_STEP_PCT { cur + (target - cur).clamp(-MIN_STEP_PCT, MIN_STEP_PCT) } else { next };
    if target >= cur { next.min(target).max(cur) } else { next.max(target).min(cur) }
}

/// One step of loudness-limited slew. `None` when the model cannot say (stopped, or a flat noise law).
fn model_step(m: &FanModel, cur: f32, target: f32, dt: f32) -> Option<f32> {
    let k = m.noise.k;
    if !(k.is_finite() && k > 0.0) {
        return None;
    }
    let c = m.db(m.rpm(cur))?;
    let t = m.db(m.rpm(target))?;
    let db = if t > c { (c + RISE_DB_PER_S * dt).min(t) } else { (c - FALL_DB_PER_S * dt).max(t) };
    Some(m.percent(10f32.powf((db - m.noise.a) / k)))
}

/// Releases a fan to the firmware if we hold it. False if the hardware refused; call again on the next tick.
fn give_back(hw: &mut dyn Hw, id: &str, name: &str, st: &mut FanState, alerts: &mut Vec<String>) -> bool {
    st.written = None;
    if st.held {
        match hw.release(id) {
            Ok(()) => st.held = false,
            Err(e) => alerts.push(format!("{name}: could not give back to the firmware, retrying: {e}")),
        }
    }
    !st.held
}

/// Writes `want` when it moved 0.5 points or more, or went stale. `None` gives the fan back.
/// Returns the percent the fan is now at, or `None` when it is with the firmware.
fn emit(
    hw: &mut dyn Hw,
    id: &str,
    name: &str,
    gpu: bool,
    st: &mut FanState,
    want: Option<f32>,
    alerts: &mut Vec<String>,
) -> Option<f32> {
    let Some(want) = want else {
        give_back(hw, id, name, st, alerts);
        return None;
    };
    // NaN never reaches `set`. The card refuses duties below 30 %.
    let want = if want.is_finite() { want } else { SAFE_PCT };
    let lo = if gpu { GPU_MIN_PCT } else { 0.0 };
    let d = want.max(lo).min(100.0);
    let need = match st.written {
        None => true,
        Some(w) => (d - w).abs() >= WRITE_STEP_PCT || st.since_write >= STALE_S,
    };
    if need {
        // Also after an error: the write may have got half way.
        st.held = true;
        match hw.set(id, d) {
            Ok(()) => {
                st.prev_written = st.written;
                st.written = Some(d);
                st.since_write = 0.0;
                st.fails = 0;
            }
            Err(e) => {
                // Unknown now, so the next tick tries again.
                st.written = None;
                st.fails += 1;
                alerts.push(format!("{name}: write failed ({e}), retrying"));
                if st.fails == WRITE_FAILS_RELEASE {
                    give_back(hw, id, name, st, alerts);
                }
            }
        }
    }
    Some(d)
}

/// One temperature sensor between ticks: validity, filter and hysteresis (section 5.8).
#[derive(Clone, Debug, Default)]
struct Sensor {
    last: Option<f32>,
    last_bits: Option<u32>,
    /// Ticks in a row with the same bits.
    repeats: u32,
    /// Ticks in a row without a valid reading.
    missing: u32,
    /// Valid readings so far, for the start-up rule.
    valid_seen: u32,
    filtered: Option<f32>,
    held: Option<f32>,
}

/// What one tick made of a sensor.
#[derive(Clone, Copy, Debug, Default)]
struct Seen {
    /// The valid reading of this tick, unfiltered. Used for the safety override.
    raw: Option<f32>,
    /// Filtered, and held against falls of less than 3 °C. `None` while the sensor is lost.
    held: Option<f32>,
    lost: bool,
    frozen: bool,
}

impl Sensor {
    /// Applies the validity rules to one reading. `freeze` is for the CPU only.
    fn observe(&mut self, raw: Option<f32>, freeze: bool, [rise, fall]: [f32; 2], dt: f32) -> Seen {
        let raw = raw.filter(|t| t.is_finite() && (TEMP_MIN_C..=TEMP_MAX_C).contains(t));
        if let Some(t) = raw {
            self.repeats = if self.last_bits == Some(t.to_bits()) { self.repeats.saturating_add(1) } else { 0 };
            self.last_bits = Some(t.to_bits());
            self.last = Some(t);
            self.missing = 0;
            self.valid_seen = self.valid_seen.saturating_add(1);
        } else {
            self.missing = self.missing.saturating_add(1);
        }
        let frozen = freeze && self.repeats >= FROZEN_TICKS;
        let lost = self.missing >= LOST_TICKS || frozen || self.last.is_none();
        let mut held = None;
        if let (false, Some(t)) = (lost, self.last) {
            // The filter moves fast up and slow down. Any dt works, because the step is exact.
            let f = match self.filtered {
                None => t,
                Some(f) => {
                    let tau = if t > f { rise } else { fall };
                    f + (t - f) * (1.0 - (-dt / tau).exp())
                }
            };
            // Falls are followed only once they pass 3 °C; rises at once.
            let h = match self.held {
                Some(h) if !(f > h || f < h - HYSTERESIS_C) => h,
                _ => f,
            };
            self.filtered = Some(f);
            self.held = Some(h);
            held = Some(h);
        }
        Seen { raw, held, lost, frozen }
    }

    fn valid_seen_enough(&self) -> bool {
        self.valid_seen >= NEEDED_READINGS
    }
}

/// What one fan remembers between ticks.
#[derive(Clone, Debug, Default)]
struct FanState {
    /// Turning, as far as we know.
    running: bool,
    /// Percent the slew has reached, which is what we hold once written.
    cur: f32,
    /// We may have changed the fan since the last successful release. Set before the first write, and cleared
    /// only by a release that worked, so that a busy chip can never leave a fan behind in manual mode.
    held: bool,
    /// Duty last accepted by `set`. `None` when unknown.
    written: Option<f32>,
    prev_written: Option<f32>,
    /// Seconds since the last accepted write.
    since_write: f32,
    mismatch: u32,
    fails: u32,
    /// Another program took it. Only `configure` retries.
    given_up: bool,
    /// Seconds running, and seconds off.
    on_s: f32,
    off_s: f32,
    /// Controlling temperature when the fan last started.
    start_temp: Option<f32>,
    /// Seconds left of the start kick.
    kick_s: f32,
    /// Seconds commanded to turn with 0 RPM.
    zero_s: f32,
    /// Seconds left of a stall kick, and whether the last kick failed.
    stall_kick_s: f32,
    stalled: bool,
    retry_s: f32,
}

impl FanState {
    /// A fan seen for the first time, starting from the speed it already has (section 5.8 rule 10).
    fn new(rpm: Option<f32>, m: Option<&FanModel>) -> Self {
        let running = rpm.is_none_or(|r| r > 0.0);
        let cur = match rpm {
            Some(r) if r > 0.0 => m.map_or(FIRST_WRITE_PCT, |m| m.percent(r)),
            Some(_) => 0.0,
            None => FIRST_WRITE_PCT,
        };
        Self { running, cur, off_s: if running { 0.0 } else { NEVER_S }, ..Self::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Profile,
        hw::{
            Res, Snapshot,
            sim::{Fault, Sim},
        },
        model::{NoiseLaw, Thermal},
    };

    /// The simulator, with a record of every write, release and beat.
    struct Rec {
        sim: Sim,
        sets: Vec<(String, f32)>,
        releases: Vec<String>,
        beats: u32,
        beat_fails: bool,
        release_fails: bool,
    }

    impl Hw for Rec {
        fn read(&mut self) -> Snapshot {
            self.sim.read()
        }
        fn set(&mut self, fan: &str, percent: f32) -> Res<()> {
            self.sets.push((fan.into(), percent));
            self.sim.set(fan, percent)
        }
        fn release(&mut self, fan: &str) -> Res<()> {
            self.releases.push(fan.into());
            if self.release_fails { Err("bus is busy".into()) } else { self.sim.release(fan) }
        }
        fn beat(&mut self) -> Res<()> {
            self.beats += 1;
            if self.beat_fails { Err("watchdog gone".into()) } else { Ok(()) }
        }
    }

    /// What one tick did: its status, and the writes and releases it made.
    #[derive(Clone, Debug, Default)]
    struct Tick {
        status: Status,
        sets: Vec<(String, f32)>,
        releases: Vec<String>,
    }

    struct Rig {
        hw: Rec,
        ctl: Control,
        ticks: Vec<Tick>,
    }

    impl Rig {
        fn new(cfg: &Config, model: Option<&Model>, sim: Sim) -> Self {
            let hw =
                Rec { sim, sets: Vec::new(), releases: Vec::new(), beats: 0, beat_fails: false, release_fails: false };
            Self { hw, ctl: Control::new(cfg, model), ticks: Vec::new() }
        }

        /// One control tick, then one simulated second. Every write is checked as it happens.
        fn step(&mut self) -> &Tick {
            let (s0, r0) = (self.hw.sets.len(), self.hw.releases.len());
            let status = self.ctl.tick(&mut self.hw, 1.0);
            let tick = Tick {
                status,
                sets: self.hw.sets.iter().skip(s0).cloned().collect(),
                releases: self.hw.releases.iter().skip(r0).cloned().collect(),
            };
            for (id, p) in &tick.sets {
                assert!(p.is_finite() && (0.0..=100.0).contains(p), "{id} set to {p}");
                assert!(!id.starts_with("nvml") || *p >= GPU_MIN_PCT, "card set to {p}");
            }
            self.hw.sim.advance(1.0);
            self.ticks.push(tick);
            self.ticks.last().expect("a tick was just pushed")
        }

        fn run(&mut self, secs: u32) {
            for _ in 0..secs {
                self.step();
            }
        }

        fn last(&self) -> &Tick {
            self.ticks.last().expect("at least one tick")
        }
    }

    fn fan_cfgs() -> Vec<FanCfg> {
        let f = |id: &str, name: &str, role: Role, min: f32, start: f32, stop: f32| FanCfg {
            id: id.into(),
            name: name.into(),
            role,
            min,
            max: 100.0,
            start,
            stop,
        };
        vec![
            f("ite/0", "CPU Fan", Role::Cpu, 0.0, 25.0, 0.0),
            f("ite/1", "System Fan 1", Role::Case, 0.0, 15.0, 7.0),
            f("ite/2", "System Fan 2", Role::Case, 0.0, 22.0, 16.0),
            f("ite/3", "System Fan 3", Role::Case, 0.0, 22.0, 16.0),
            f("ite/4", "System Fan 4", Role::Case, 0.0, 22.0, 16.0),
            f("nvml0/0", "GPU Fan 1", Role::Gpu, 30.0, 30.0, 30.0),
            f("nvml0/1", "GPU Fan 2", Role::Gpu, 30.0, 30.0, 30.0),
        ]
    }

    fn cfg(stop_case: bool, drives: BTreeMap<String, Drive>) -> Config {
        Config {
            version: 1,
            scale: 1,
            active: "Test".into(),
            fans: fan_cfgs(),
            profiles: vec![Profile {
                name: "Test".into(),
                cpu_ceiling: 80.0,
                gpu_ceiling: 72.0,
                gamma: 0.8,
                stop_case,
                stop_gpu: true,
                flat: false,
                apps: vec![],
                fans: drives,
            }],
            ..Config::default()
        }
    }

    fn cpu_curve() -> Vec<[f32; 2]> {
        vec![[40.0, 20.0], [60.0, 40.0], [75.0, 70.0], [85.0, 100.0]]
    }

    /// Every fan on a curve, as in the Balanced profile.
    fn standard() -> BTreeMap<String, Drive> {
        let case = Drive::Curve { cpu: cpu_curve(), gpu: vec![[50.0, 20.0], [72.0, 100.0]] };
        let gpu = Drive::Curve { cpu: vec![], gpu: vec![[30.0, 0.0], [50.0, 30.0], [72.0, 100.0]] };
        let mut d = BTreeMap::new();
        d.insert("ite/0".into(), Drive::Curve { cpu: cpu_curve(), gpu: vec![] });
        for id in ["ite/1", "ite/2", "ite/3", "ite/4"] {
            d.insert(id.into(), case.clone());
        }
        for id in ["nvml0/0", "nvml0/1"] {
            d.insert(id.into(), gpu.clone());
        }
        d
    }

    /// Speed and loudness of the simulated fans, as the cooling model would see them.
    fn model() -> Model {
        let f = |id: &str, role: Role, map: &[[f32; 2]], stop: f32, a: f32| FanModel {
            id: id.into(),
            role,
            map: map.to_vec(),
            start: stop + 6.0,
            stop,
            noise: NoiseLaw { a, k: 50.0 },
            tones: vec![],
            avoid: vec![],
            blades: Some(7),
        };
        let card = [[30.0, 1000.0], [50.0, 1657.0], [100.0, 3291.0]];
        Model {
            room_db: 30.0,
            heat: None,
            fans: vec![
                f("nvml0/0", Role::Gpu, &card, 30.0, -110.0),
                f("nvml0/1", Role::Gpu, &card, 30.0, -110.0),
                f("ite/0", Role::Cpu, &[[20.0, 380.0], [50.0, 850.0], [100.0, 1500.0]], 0.0, -112.0),
                f("ite/1", Role::Case, &[[7.0, 300.0], [20.0, 1136.0], [50.0, 2064.0], [100.0, 3184.0]], 7.0, -108.0),
                f("ite/2", Role::Case, &[[16.0, 300.0], [20.0, 481.0], [50.0, 1000.0], [100.0, 1607.0]], 16.0, -112.0),
                f("ite/3", Role::Case, &[[16.0, 300.0], [20.0, 396.0], [50.0, 938.0], [100.0, 1480.0]], 16.0, -112.0),
                f("ite/4", Role::Case, &[[16.0, 300.0], [20.0, 493.0], [50.0, 1031.0], [100.0, 1658.0]], 16.0, -112.0),
            ],
            thermal: Thermal {
                room: 24.0,
                c0: 6.0,
                c: vec![0.0; 7],
                a_cpu: 0.35,
                b_cpu: 0.16,
                w_gpu: 1.0,
                a_gpu: 0.12,
                b_gpu: 0.11,
                cpu_fan: 2,
                gpu_fan: 0,
            },
        }
    }

    fn target(t: &Tick, id: &str) -> Option<f32> {
        t.status.target.get(id).copied()
    }

    fn rpm(t: &Tick, id: &str) -> Option<f32> {
        t.status.snapshot.fans.iter().find(|f| f.id == id).and_then(|f| f.rpm)
    }

    fn temp(t: &Tick, id: &str) -> Option<f32> {
        t.status.snapshot.temps.iter().find(|x| x.id == id).and_then(|x| x.celsius)
    }

    fn alert(t: &Tick, needle: &str) -> bool {
        t.status.alerts.iter().any(|a| a.contains(needle))
    }

    /// Whether this tick's sensors put a fan under the safety override, or the abort is on.
    fn override_tick(t: &Tick) -> bool {
        let cpu = temp(t, CPU_ID).unwrap_or(0.0);
        let gpu = temp(t, GPU_ID).unwrap_or(0.0);
        cpu >= 85.0 || gpu >= 77.0 || alert(t, "Abort limit")
    }

    fn starts_and_stops(ticks: &[Tick], id: &str) -> (u32, u32) {
        let (mut starts, mut stops) = (0, 0);
        for w in ticks.windows(2) {
            let (a, b) = (target(&w[0], id).unwrap_or(0.0), target(&w[1], id).unwrap_or(0.0));
            if a == 0.0 && b > 0.0 {
                starts += 1;
            }
            if a > 0.0 && b == 0.0 {
                stops += 1;
            }
        }
        (starts, stops)
    }

    #[test]
    fn idle_gpu_fans_never_start() {
        let c = cfg(false, standard());
        let mut sim = Sim::new(1);
        // Heat that idles the card at about 35.5 C on this seed.
        sim.load(30.0, 14.5);
        let mut rig = Rig::new(&c, None, sim);
        rig.run(3600 + 60);
        let ticks = &rig.ticks[60..];
        for id in ["nvml0/0", "nvml0/1"] {
            assert_eq!(starts_and_stops(ticks, id).0, 0, "{id} started while idle");
            assert!(ticks.iter().all(|t| target(t, id).is_none()), "{id} was held while idle");
            assert!(ticks.iter().all(|t| rpm(t, id).is_none_or(|r| r == 0.0)), "{id} spun while idle");
        }
        let gpu_temp: Vec<f32> = ticks.iter().filter_map(|t| temp(t, GPU_ID)).collect();
        assert!(gpu_temp.iter().all(|t| (33.0..=38.0).contains(t)), "idle GPU was not 35-36 C");
    }

    #[test]
    fn load_step_stays_inside_the_limits_and_its_loudness_rate() {
        let m = model();
        let c = cfg(false, standard());
        let mut rig = Rig::new(&c, Some(&m), Sim::new(2));
        rig.run(300);
        rig.hw.sim.load(75.0, 105.0);
        rig.run(1500);
        rig.hw.sim.load(30.0, 10.0);
        rig.run(900);

        for t in &rig.ticks {
            assert!(temp(t, CPU_ID).unwrap_or(0.0) < crate::limits::CPU, "CPU reached the abort limit");
            assert!(temp(t, GPU_ID).unwrap_or(0.0) < crate::limits::GPU, "GPU reached the abort limit");
            // Above the override margin the case fans follow their curve at the raw reading, so 100 % at 85 C.
            if temp(t, CPU_ID).is_some_and(|c| c >= 85.0) {
                for id in ["ite/2", "ite/3", "ite/4"] {
                    assert!(target(t, id).is_some_and(|p| p >= 99.0), "{id} did not go to 100 % at the ceiling +5");
                }
            }
        }
        for w in rig.ticks.windows(2) {
            let (prev, t) = (&w[0], &w[1]);
            if override_tick(t) {
                continue;
            }
            for (id, &now) in &t.status.target {
                let Some(before) = target(prev, id) else { continue };
                if before == 0.0 || now == 0.0 {
                    continue; // starts and stops are not slewed
                }
                let Some(fm) = m.fans.iter().find(|f| f.id == *id) else { continue };
                if let (Some(a), Some(b)) = (fm.db(fm.rpm(before)), fm.db(fm.rpm(now))) {
                    assert!(b - a <= 0.6, "{id} rose {:.2} dB in a second", b - a);
                    assert!(a - b <= 0.25, "{id} fell {:.2} dB in a second", a - b);
                }
            }
        }
        let peak = rig.ticks[300..1800].iter().filter_map(|t| target(t, "ite/2")).fold(0.0, f32::max);
        let hottest = rig.ticks[300..1800].iter().filter_map(|t| temp(t, CPU_ID)).fold(0.0, f32::max);
        let end = target(rig.last(), "ite/2").unwrap_or(0.0);
        assert!(hottest > 70.0, "the load did not heat the CPU: {hottest}");
        assert!(peak > 40.0 && end < peak, "peak {peak} end {end}");
    }

    #[test]
    fn cpu_fan_never_goes_below_its_floor() {
        // (drive of ite/0, FanCfg present, floor it must keep)
        let same = Drive::Same { fan: "ite/1".into(), offset: -30.0 };
        let cases: Vec<(Drive, bool, f32)> = vec![
            (Drive::Manual(0.0), true, FLOOR_CPU_CASE_PCT),
            (Drive::Curve { cpu: vec![[0.0, 0.0], [100.0, 0.0]], gpu: vec![] }, true, FLOOR_CPU_CASE_PCT),
            (same, true, FLOOR_CPU_CASE_PCT),
            (Drive::Manual(0.0), false, FLOOR_PUMP_PCT),
        ];
        for (drive, has_cfg, floor) in cases {
            let mut drives = BTreeMap::new();
            drives.insert("ite/0".into(), drive);
            drives.insert("ite/1".into(), Drive::Manual(10.0));
            let mut c = cfg(false, drives);
            if !has_cfg {
                c.fans.retain(|f| f.id != "ite/0");
            }
            let mut rig = Rig::new(&c, None, Sim::new(4));
            rig.hw.sim.load(75.0, 105.0);
            rig.run(200);
            let sets: Vec<f32> =
                rig.ticks.iter().flat_map(|t| t.sets.iter()).filter(|(id, _)| id == "ite/0").map(|s| s.1).collect();
            assert!(!sets.is_empty(), "ite/0 was never controlled");
            assert!(sets.iter().all(|p| *p >= floor), "ite/0 went below {floor}: {sets:?}");
            assert!(rig.ticks.iter().filter_map(|t| target(t, "ite/0")).all(|p| p >= floor));
        }
    }

    #[test]
    fn lost_cpu_sensor_raises_its_fans_within_four_ticks() {
        let c = cfg(false, standard());
        let mut rig = Rig::new(&c, None, Sim::new(5));
        rig.run(120);
        assert!(target(rig.last(), "ite/2").is_some_and(|p| p < LOST_PERCENT), "idle fan already high");
        rig.hw.sim.fault(Fault::SensorMissing(CPU_ID.into()));
        rig.run(6);
        let first = rig.ticks[rig.ticks.len() - 6..].iter().position(|t| alert(t, "CPU temperature lost"));
        let first = first.expect("an alert within 6 ticks");
        assert!(first <= 3, "alert after {} ticks", first + 1);
        let t = &rig.ticks[rig.ticks.len() - 6 + first];
        assert!(target(t, "ite/2").is_some_and(|p| p >= LOST_PERCENT));
        assert!(target(t, "ite/0").is_some_and(|p| p >= LOST_PERCENT), "CPU fan not raised");
        rig.hw.sim.clear_faults();
        rig.run(3);
        assert!(!alert(rig.last(), "CPU temperature"), "alert did not clear");
    }

    #[test]
    fn lost_gpu_sensor_hands_gpu_fans_back_within_four_ticks() {
        let c = cfg(false, standard());
        let m = model();
        let mut rig = Rig::new(&c, Some(&m), Sim::new(6));
        rig.hw.sim.load(75.0, 105.0);
        rig.run(300);
        assert!(target(rig.last(), "nvml0/0").is_some(), "GPU fans not held under load");
        rig.hw.sim.fault(Fault::SensorMissing(GPU_ID.into()));
        rig.run(4);
        let released =
            rig.ticks[rig.ticks.len() - 4..].iter().any(|t| t.releases.iter().any(|r| r.starts_with("nvml0")));
        assert!(released, "GPU fans were not handed back");
        assert!(target(rig.last(), "nvml0/0").is_none());
        assert!(alert(rig.last(), "GPU temperature lost"));
        assert!(target(rig.last(), "ite/2").is_some_and(|p| p >= LOST_PERCENT), "case fans not raised");
    }

    #[test]
    fn frozen_cpu_sensor_counts_as_lost() {
        let c = cfg(false, standard());
        let mut rig = Rig::new(&c, None, Sim::new(7));
        rig.run(60);
        rig.hw.sim.fault(Fault::SensorStuck(CPU_ID.into()));
        rig.run(40);
        let at = rig.ticks[60..].iter().position(|t| alert(t, "CPU temperature frozen"));
        let at = at.expect("a frozen alert");
        assert!((28..=34).contains(&at), "frozen alert after {} ticks", at + 1);
    }

    #[test]
    fn stalled_fan_is_kicked_then_others_rise_until_it_turns() {
        let mut drives = standard();
        drives.insert("ite/1".into(), Drive::Manual(40.0));
        drives.insert("ite/2".into(), Drive::Manual(30.0));
        let c = cfg(false, drives);
        let mut rig = Rig::new(&c, None, Sim::new(8));
        rig.run(60);
        assert!(rpm(rig.last(), "ite/1").is_some_and(|r| r > 0.0));
        rig.hw.sim.fault(Fault::Stalled("ite/1".into()));
        rig.run(20);
        let kicks: Vec<usize> = rig.ticks[60..]
            .iter()
            .enumerate()
            .filter(|(_, t)| target(t, "ite/1") == Some(100.0))
            .map(|(i, _)| i)
            .collect();
        assert!(!kicks.is_empty(), "no kick");
        let stalled: Vec<&Tick> = rig.ticks[60..].iter().filter(|t| alert(t, "does not turn")).collect();
        assert!(!stalled.is_empty(), "no stall alert");
        // The stall is noticed during the tick, so the others rise from the next tick on.
        assert!(
            stalled.iter().skip(1).all(|t| target(t, "ite/2").is_some_and(|p| p >= STALL_FLOOR_PCT)),
            "others not raised"
        );
        // Still stalled after a minute: the kick is retried.
        rig.run(70);
        let kicks_later = rig.ticks[80..].iter().filter(|t| target(t, "ite/1") == Some(100.0)).count();
        assert!(kicks_later >= 1, "no retry kick after 60 s");
        rig.hw.sim.clear_faults();
        rig.run(70);
        assert!(!alert(rig.last(), "does not turn"), "stall alert stayed");
        assert!(rpm(rig.last(), "ite/1").is_some_and(|r| r > 0.0));
        assert!(target(rig.last(), "ite/2").is_some_and(|p| p < STALL_FLOOR_PCT), "others still raised");
    }

    #[test]
    fn stolen_fan_is_released_once_and_configure_takes_it_back() {
        let mut drives = standard();
        drives.insert("ite/2".into(), Drive::Manual(30.0));
        let c = cfg(false, drives);
        let mut rig = Rig::new(&c, None, Sim::new(9));
        rig.run(30);
        rig.hw.sim.fault(Fault::Stolen("ite/2".into(), 33.0));
        let before = rig.ticks.len();
        rig.run(20);
        let after = &rig.ticks[before..];
        let releases: usize = after.iter().map(|t| t.releases.iter().filter(|r| *r == "ite/2").count()).sum();
        assert_eq!(releases, 1, "released {releases} times");
        let release_at = after.iter().position(|t| t.releases.iter().any(|r| r == "ite/2")).expect("released");
        assert!(
            after[release_at + 1..].iter().all(|t| t.sets.iter().all(|(id, _)| id != "ite/2")),
            "written after release"
        );
        assert!(after[release_at..].iter().any(|t| alert(t, "System Fan 2")), "no alert naming the fan");
        assert!(after.last().is_some_and(|t| target(t, "ite/3").is_some()), "other fans stopped");

        rig.hw.sim.clear_faults();
        rig.ctl.configure(&c, None);
        rig.run(10);
        assert!(!alert(rig.last(), "System Fan 2"), "alert stayed after configure");
        assert!(rig.ticks[before + 20..].iter().any(|t| t.sets.iter().any(|(id, _)| id == "ite/2")), "not taken back");
    }

    #[test]
    fn write_failure_retries_then_releases_after_five() {
        let mut drives = standard();
        drives.insert("ite/4".into(), Drive::Manual(30.0));
        let c = cfg(false, drives);
        let mut rig = Rig::new(&c, None, Sim::new(10));
        rig.run(20);
        rig.hw.sim.fault(Fault::WriteFails("ite/4".into()));
        let before = rig.ticks.len();
        rig.run(8);
        let t = &rig.ticks[before..];
        assert!(t.iter().all(|x| alert(x, "System Fan 4")), "failure not alerted every tick");
        let releases: usize = t.iter().map(|x| x.releases.iter().filter(|r| *r == "ite/4").count()).sum();
        assert_eq!(releases, 1);
        assert!(
            t.iter().all(|x| x.sets.iter().filter(|(id, _)| id == "ite/4").count() <= 1),
            "retry more than once a tick"
        );
        rig.hw.sim.clear_faults();
        rig.run(3);
        assert!(!alert(rig.last(), "System Fan 4"), "alert stayed after the fault cleared");
    }

    #[test]
    fn watchdog_failure_gives_fans_back_and_retakes_them() {
        let c = cfg(false, standard());
        let mut rig = Rig::new(&c, None, Sim::new(11));
        rig.run(30);
        rig.hw.beat_fails = true;
        rig.run(1);
        assert!(alert(rig.last(), "Watchdog"), "no alert on beat failure");
        rig.hw.beat_fails = false;
        rig.run(1);
        assert!(!rig.last().sets.is_empty(), "fans not taken again after the beat failure");
        rig.run(1);
        assert!(!alert(rig.last(), "Watchdog"), "alert stayed");
        assert_eq!(rig.hw.beats as usize, rig.ticks.len(), "beat was not called every tick");
    }

    #[test]
    fn nothing_is_written_before_three_valid_readings() {
        let c = cfg(false, standard());
        let mut rig = Rig::new(&c, None, Sim::new(12));
        rig.hw.sim.fault(Fault::SensorMissing(CPU_ID.into()));
        rig.run(5);
        assert!(rig.ticks.iter().all(|t| t.sets.is_empty()), "wrote with no CPU reading");
        rig.hw.sim.clear_faults();
        rig.run(3);
        assert!(rig.ticks[5].sets.is_empty() && rig.ticks[6].sets.is_empty(), "wrote before 3 readings");
        assert!(!rig.ticks[7].sets.is_empty(), "no write after 3 readings");

        rig.ctl.release(&mut rig.hw).expect("release");
        assert!(rig.hw.releases.len() >= 7, "release did not give every fan back");
        let before = rig.ticks.len();
        rig.run(3);
        assert!(
            rig.ticks[before].sets.is_empty() && rig.ticks[before + 1].sets.is_empty(),
            "wrote right after release"
        );
        assert!(!rig.ticks[before + 2].sets.is_empty(), "no write after release");
    }

    #[test]
    fn firmware_fans_are_released_and_nan_never_reaches_set() {
        let mut drives = standard();
        drives.insert("ite/3".into(), Drive::Manual(40.0));
        let c = cfg(false, drives.clone());
        // A model whose noise law cannot be inverted must fall back to percent slew, not produce NaN.
        let mut m = model();
        for f in &mut m.fans {
            f.noise = NoiseLaw { a: 0.0, k: 0.0 };
        }
        let mut rig = Rig::new(&c, Some(&m), Sim::new(13));
        rig.run(30);
        assert!(target(rig.last(), "ite/3").is_some());
        rig.ticks.clear();
        let mut drives2 = drives;
        drives2.remove("ite/3");
        rig.ctl.configure(&cfg(false, drives2), Some(&m));
        rig.run(2);
        assert!(rig.ticks.iter().any(|t| t.releases.iter().any(|r| r == "ite/3")), "firmware fan not released");
        // Bad timing values must not panic or reach set.
        rig.ctl.tick(&mut rig.hw, f32::NAN);
        rig.ctl.tick(&mut rig.hw, 0.0);
        rig.ctl.tick(&mut rig.hw, 1e6);
    }

    #[test]
    fn steady_mid_load_starts_and_stops_each_fan_at_most_once_per_half_hour() {
        let c = cfg(true, standard());
        let m = model();
        let mut rig = Rig::new(&c, Some(&m), Sim::new(14));
        rig.hw.sim.load(50.0, 60.0);
        rig.run(1200);
        let from = rig.ticks.len();
        rig.run(1800);
        for id in ["ite/1", "ite/2", "ite/3", "ite/4", "nvml0/0"] {
            let (starts, stops) = starts_and_stops(&rig.ticks[from..], id);
            assert!(starts <= 1 && stops <= 1, "{id}: {starts} starts, {stops} stops");
        }
    }

    #[test]
    fn soak_keeps_its_rules_under_random_load_and_faults() {
        let faults = |rng: &mut u64| -> Fault {
            *rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let pick = (*rng >> 33) % 6;
            let fan = ["ite/1", "ite/2", "ite/3", "ite/4", "nvml0/0"][((*rng >> 40) % 5) as usize];
            match pick {
                0 => Fault::SensorMissing(CPU_ID.into()),
                1 => Fault::SensorStuck(CPU_ID.into()),
                2 => Fault::SensorMissing(GPU_ID.into()),
                3 => Fault::Stalled(fan.into()),
                4 => Fault::Stolen(fan.into(), 33.0),
                _ => Fault::WriteFails(fan.into()),
            }
        };
        for seed in [21u64, 22, 23, 24] {
            let m = model();
            let c = cfg(true, standard());
            let mut rig = Rig::new(&c, Some(&m), Sim::new(seed));
            let mut rng = seed;
            let mut clear_at = 0;
            let mut over_s = 0.0;
            for sec in 0..(3 * 3600) {
                if sec % 120 == 0 {
                    let load = |r: &mut u64| -> f32 {
                        *r = r.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                        20.0 + ((*r >> 33) % 110) as f32
                    };
                    let (cpu, gpu) = (load(&mut rng), load(&mut rng));
                    rig.hw.sim.load(cpu, gpu);
                }
                if sec == clear_at {
                    rig.hw.sim.clear_faults();
                }
                if sec % 600 == 300 && sec >= clear_at {
                    let f = faults(&mut rng);
                    rig.hw.sim.fault(f);
                    clear_at = sec + 5 + ((rng >> 20) % 90) as u32;
                }
                rig.step();
                let t = rig.last().clone();
                let over = |by: f32| {
                    temp(&t, CPU_ID).is_some_and(|c| c >= crate::limits::CPU + by)
                        || temp(&t, GPU_ID).is_some_and(|c| c >= crate::limits::GPU + by)
                        || temp(&t, VRM_ID).is_some_and(|c| c >= crate::limits::VRM + by)
                };
                over_s = if over(0.0) { over_s + 1.0 } else { 0.0 };
                if over_s >= ABORT_AFTER_S || over(ABORT_NOW_C) {
                    for (id, p) in &t.status.target {
                        assert_eq!(*p, 100.0, "seed {seed} t {sec}: {id} at {p} during an abort");
                    }
                }
                if let Some(p) = target(&t, "ite/0") {
                    assert!(p >= FLOOR_CPU_CASE_PCT, "seed {seed} t {sec}: CPU fan at {p}");
                }
            }
            assert_eq!(rig.hw.beats as usize, rig.ticks.len());
        }
    }

    fn mode(rig: &mut Rig, id: &str) -> Mode {
        rig.hw.read().fans.iter().find(|f| f.id == id).unwrap().mode
    }

    /// One fan with a fixed speed, the others with the firmware.
    fn one_fixed(id: &str) -> Config {
        let mut cfg = Config { fans: fan_cfgs(), ..Config::default() };
        cfg.profiles[1].fans = [(id.to_string(), Drive::Manual(50.0))].into();
        cfg
    }

    #[test]
    fn failed_hand_back_is_retried() {
        let cfg = one_fixed("ite/3");
        let mut to_bios = cfg.clone();
        to_bios.profiles[1].fans.clear();
        let mut rig = Rig::new(&cfg, None, Sim::new(1));
        rig.run(10);
        assert_eq!(mode(&mut rig, "ite/3"), Mode::Software);
        // The user gives the fan to the BIOS while the chip is busy.
        rig.hw.release_fails = true;
        rig.ctl.configure(&to_bios, None);
        rig.run(5);
        assert_eq!(mode(&mut rig, "ite/3"), Mode::Software);
        assert!(!rig.last().status.alerts.is_empty());
        rig.hw.release_fails = false;
        rig.run(1);
        assert_eq!(mode(&mut rig, "ite/3"), Mode::Firmware);

        // The same for pausing.
        rig.ctl.configure(&cfg, None);
        rig.run(10);
        rig.hw.release_fails = true;
        assert!(rig.ctl.release(&mut rig.hw).is_err());
        assert!(rig.ctl.release(&mut rig.hw).is_err());
        rig.hw.release_fails = false;
        assert!(rig.ctl.release(&mut rig.hw).is_ok());
        assert_eq!(mode(&mut rig, "ite/3"), Mode::Firmware);
    }

    #[test]
    fn fan_is_given_back_even_after_a_failed_write() {
        let cfg = one_fixed("ite/3");
        let mut rig = Rig::new(&cfg, None, Sim::new(1));
        rig.run(30);
        rig.hw.sim.fault(Fault::WriteFails("ite/3".into()));
        let mut faster = cfg.clone();
        faster.profiles[1].fans = [("ite/3".to_string(), Drive::Manual(90.0))].into();
        rig.ctl.configure(&faster, None);
        rig.run(2);
        assert_eq!(mode(&mut rig, "ite/3"), Mode::Software);
        faster.profiles[1].fans.clear();
        rig.ctl.configure(&faster, None);
        rig.run(1);
        assert_eq!(mode(&mut rig, "ite/3"), Mode::Firmware);
    }

    #[test]
    fn follower_keeps_going_when_its_leader_is_taken() {
        let mut cfg = one_fixed("ite/3");
        cfg.profiles[1].fans.insert("ite/4".into(), Drive::Same { fan: "ite/3".into(), offset: 5.0 });
        let mut rig = Rig::new(&cfg, None, Sim::new(1));
        rig.run(60);
        rig.hw.sim.fault(Fault::Stolen("ite/3".into(), 80.0));
        rig.run(120);
        assert!(!rig.last().status.target.contains_key("ite/3"));
        assert!((rig.last().status.target["ite/4"] - 55.0).abs() < 1.0);
    }

    #[test]
    fn unmeasured_fan_stops_without_a_stall_alarm() {
        let mut cfg = one_fixed("ite/3");
        cfg.profiles[1].stop_case = true;
        let f = cfg.fans.iter_mut().find(|f| f.id == "ite/3").unwrap();
        (f.min, f.start, f.stop) = (0.0, 0.0, 0.0);
        cfg.profiles[1].fans = [("ite/3".to_string(), Drive::Manual(0.0))].into();
        let mut rig = Rig::new(&cfg, None, Sim::new(1));
        rig.run(300);
        assert_eq!(rig.last().status.target["ite/3"], 0.0);
        assert_eq!(rig.last().status.alerts, Vec::<String>::new());
    }

    #[test]
    fn a_band_at_the_top_does_not_take_full_speed_away() {
        let mut m = model();
        m.fans.iter_mut().find(|f| f.id == "ite/4").unwrap().avoid = vec![[1575.0, 1741.0]];
        let mut cfg = Config::default();
        for (hand, want) in [(100.0, 100.0), (99.0, 100.0), (94.0, 93.4)] {
            cfg.profiles[1].fans.insert("ite/4".into(), Drive::Manual(hand));
            let mut sim = Sim::new(5);
            let mut c = Control::new(&cfg, Some(&m));
            let mut s = Status::default();
            for _ in 0..120 {
                s = c.tick(&mut sim, 1.0);
                sim.advance(1.0);
            }
            let got = s.target["ite/4"];
            assert!((got - want).abs() < 0.6, "{hand}% by hand gives {got}%");
        }
    }

    #[test]
    fn gpu_fan_set_by_hand_turns_on_a_cold_card() {
        let mut sim = Sim::new(1);
        let mut cfg = Config::default(); // Balanced: the GPU fan may stop
        for (i, id) in ["nvml0/0", "nvml0/1"].into_iter().enumerate() {
            cfg.fans.push(FanCfg {
                id: id.into(),
                name: format!("GPU {i}"),
                role: Role::Gpu,
                min: 0.0,
                max: 100.0,
                start: 30.0,
                stop: 30.0,
            });
        }
        let mut c = Control::new(&cfg, None);
        // Percent set by hand, and what the fans should then do. `None`: off, with the card in charge.
        for (hand, want) in [(50.0, Some(50.0)), (0.0, None), (45.0, Some(45.0)), (10.0, Some(30.0))] {
            for id in ["nvml0/0", "nvml0/1"] {
                cfg.profiles[1].fans.insert(id.into(), Drive::Manual(hand));
            }
            c.configure(&cfg, None);
            let mut s = Status::default();
            for _ in 0..20 {
                s = c.tick(&mut sim, 1.0);
                sim.advance(1.0);
            }
            let gpu = s.snapshot.temps.iter().find(|t| t.id == "gpu0").and_then(|t| t.celsius).unwrap();
            assert!(gpu < 45.0, "the card must be cold for this test, not {gpu}");
            for f in s.snapshot.fans.iter().filter(|f| f.id.starts_with("nvml")) {
                assert_eq!(f.duty, want, "{} set to {hand}%", f.id);
                assert_eq!(f.rpm.unwrap() > 0.0, want.is_some(), "{} set to {hand}%", f.id);
            }
            assert!(s.alerts.is_empty(), "{:?}", s.alerts);
        }
    }
}
