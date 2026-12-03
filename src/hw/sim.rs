//! Simulated PC for tests and `--sim`. It never touches real hardware.
#![allow(dead_code)] // until the control loop and calibration use it

use super::{Fan, Hw, Mode, Res, Snapshot, Temp};
use crate::dsp::RATE;
use std::collections::BTreeMap;
use std::f32::consts::TAU;

/// Things that can go wrong on purpose.
#[derive(Clone, Debug, PartialEq)]
pub enum Fault {
    /// `Temp::celsius` of this sensor becomes `None`.
    SensorMissing(String),
    /// The sensor keeps its last value.
    SensorStuck(String),
    /// The fan reads 0 RPM and moves no air, whatever the duty.
    Stalled(String),
    /// Another program forces this fan to this duty.
    Stolen(String, f32),
    /// `set` on this fan returns an error.
    WriteFails(String),
}

/// Sensors in the order `Real` reports them.
const SENSORS: [(&str, &str); 8] = [
    ("cpu", "CPU"),
    ("nvml0", "NVIDIA GeForce RTX 4060"),
    ("ite/temp0", "System"),
    ("ite/temp1", "Chipset"),
    ("ite/temp2", "CPU socket"),
    ("ite/temp3", "PCIe x16"),
    ("ite/temp4", "VRM"),
    ("ite/temp5", "SoC VRM"),
];

/// One fan. `curve` is `[duty, rpm]` from PLAN section 2 at 20/50/100 %, extended down to the stop point.
struct Spec {
    id: &'static str,
    name: &'static str,
    curve: &'static [[f32; 2]],
    /// Duty below which the fan stops. `None` for a fan that never stops.
    stop: Option<f32>,
    /// `a` in `dB = a + 50 * log10(rpm)`, on the scale of `record`.
    level: f32,
    blades: f32,
}

/// Fans in the order `Real` reports them. The bottom pair differs in RPM, so that it beats.
const SPECS: [Spec; 7] = [
    Spec {
        id: "nvml0/0",
        name: "GPU Fan 1",
        curve: &[[20.0, 1000.0], [50.0, 1657.0], [100.0, 3291.0]],
        stop: None,
        level: -110.0,
        blades: 7.0,
    },
    Spec {
        id: "nvml0/1",
        name: "GPU Fan 2",
        curve: &[[20.0, 1000.0], [50.0, 1657.0], [100.0, 3291.0]],
        stop: None,
        level: -110.0,
        blades: 7.0,
    },
    Spec {
        id: "ite/0",
        name: "CPU Fan",
        curve: &[[0.0, 380.0], [20.0, 380.0], [50.0, 850.0], [100.0, 1500.0]],
        stop: None,
        level: -112.0,
        blades: 9.0,
    },
    Spec {
        id: "ite/1",
        name: "System Fan 1",
        curve: &[[7.0, 0.0], [20.0, 1136.0], [50.0, 2064.0], [100.0, 3184.0]],
        stop: Some(7.0),
        level: -108.0,
        blades: 7.0,
    },
    Spec {
        id: "ite/2",
        name: "System Fan 2",
        curve: &[[16.0, 0.0], [20.0, 481.0], [50.0, 1000.0], [100.0, 1607.0]],
        stop: Some(16.0),
        level: -112.0,
        blades: 7.0,
    },
    Spec {
        id: "ite/3",
        name: "System Fan 3",
        curve: &[[16.0, 0.0], [20.0, 396.0], [50.0, 938.0], [100.0, 1480.0]],
        stop: Some(16.0),
        level: -112.0,
        blades: 9.0,
    },
    Spec {
        id: "ite/4",
        name: "System Fan 4",
        curve: &[[16.0, 0.0], [20.0, 493.0], [50.0, 1031.0], [100.0, 1658.0]],
        stop: Some(16.0),
        level: -112.0,
        blades: 7.0,
    },
];

/// Index in `SPECS` of the front fan, which excites the case resonance.
const FRONT: usize = 5;
const RESONANCE_HZ: f32 = 120.0;
/// 0.1 s of recording at 48 kHz.
const BLOCK_SAMPLES: usize = 4800;
const BLOCK_SECONDS: f32 = 0.1;
/// One-pole low pass for the broadband noise, and the gain that keeps its variance equal to the input's.
const LP_POLE: f32 = 0.822;
const LP_GAIN: f32 = 0.5695;

impl Spec {
    fn max(&self) -> f32 {
        self.curve[self.curve.len() - 1][1]
    }
}

/// Linear between the points of `curve`, flat outside them.
fn curve_rpm(curve: &[[f32; 2]], duty: f32) -> f32 {
    if duty <= curve[0][0] {
        return curve[0][1];
    }
    for w in curve.windows(2) {
        let (lo, hi) = (w[0], w[1]);
        if duty <= hi[0] {
            return lo[1] + (hi[1] - lo[1]) * (duty - lo[0]) / (hi[0] - lo[0]);
        }
    }
    curve[curve.len() - 1][1]
}

/// The BIOS curve for board fans: about 50% at 45 °C.
fn bios(cpu: f32) -> f32 {
    (50.0 + 2.0 * (cpu - 45.0)).clamp(20.0, 100.0)
}

fn index(fan: &str) -> Option<usize> {
    SPECS.iter().position(|s| s.id == fan)
}

fn stolen_duty(faults: &[Fault], fan: &str) -> Option<f32> {
    faults.iter().find_map(|f| match f {
        Fault::Stolen(id, d) if id.as_str() == fan => Some(*d),
        _ => None,
    })
}

/// Rounds ITE temperatures to whole degrees, as the chip does.
fn quantize(id: &str, v: f32) -> f32 {
    if id.starts_with("ite/") { v.round() } else { v }
}

/// splitmix64. Same seed, same numbers.
struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform in [0, 1).
    fn unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }
    fn uniform(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
    /// Mean 0, variance 1.
    fn white(&mut self) -> f32 {
        (self.unit() * 2.0 - 1.0) * 3f32.sqrt()
    }
}

/// Hidden parameters of PLAN 5.5, drawn around the priors of docs/research/calibration_sim.py.
#[derive(Clone, Debug)]
struct Truth {
    room: f32,
    c0: f32,
    /// Airflow per fan in the order of `SPECS`. Zero for the CPU and GPU fans.
    c: [f32; 7],
    a_c: f32,
    b_c: f32,
    a_g: f32,
    b_g: f32,
    w_g: f32,
}

impl Truth {
    fn draw(rng: &mut Rng) -> Self {
        // Each prior times a factor from 0.6 to 1.5, as calibration_sim.py does.
        let mut f = |prior: f32| prior * rng.uniform(0.6, 1.5);
        let (c0, cf, cr, cb1, cb2) = (f(6.0), f(10.0), f(9.0), f(5.0), f(5.0));
        let (a_c, b_c, a_g, b_g, w_g) = (f(0.35), f(0.16), f(0.12), f(0.11), f(1.0));
        Self { room: 24.0 * rng.uniform(0.85, 1.15), c0, c: [0.0, 0.0, 0.0, cr, cb1, cf, cb2], a_c, b_c, a_g, b_g, w_g }
    }

    /// Rises above the room at equilibrium: case air, CPU cooler, GPU cooler. `rpm` is in the order of `SPECS`.
    /// A stopped fan counts as 10% for the coolers, so they never divide by zero.
    fn settle(&self, p_cpu: f32, p_gpu: f32, rpm: &[f32]) -> [f32; 3] {
        let frac = |i: usize| (rpm[i] / SPECS[i].max()).max(0.1);
        let flow: f32 = self.c.iter().zip(rpm).zip(SPECS.iter()).map(|((c, r), s)| c * r / s.max()).sum();
        let air = (p_cpu + p_gpu) / (self.c0 + flow);
        let cpu = p_cpu * (self.a_c + self.b_c / frac(2).powf(0.8));
        let gpu = p_gpu * (self.a_g + self.b_g / ((frac(0) + frac(1)) / 2.0).powf(0.8));
        [air, cpu, gpu]
    }
}

#[derive(Clone, Copy, Default)]
struct FanState {
    rpm: f32,
    /// Whether the fan is turning. Sets the hysteresis.
    running: bool,
    /// Our last `set`. Only used while `taken`.
    duty: f32,
    taken: bool,
}

pub struct Sim {
    rng: Rng,
    t: Truth,
    cpu_w: f32,
    gpu_w: f32,
    /// Rises above the room: case air, and the part of each cooler that follows its own time constant.
    air: f32,
    cpu_rise: f32,
    gpu_rise: f32,
    /// In the order of `SPECS`.
    fans: Vec<FanState>,
    faults: Vec<Fault>,
    /// What each stuck sensor froze at.
    stuck: BTreeMap<String, f32>,
    /// Filter state, and oscillator phases: one per fan, then the case resonance.
    lp: f32,
    phase: [f32; 8],
}

impl Sim {
    /// The dev PC of PLAN.md section 2, idle, at thermal equilibrium. `seed` varies the hidden truth a little.
    pub fn new(seed: u64) -> Self {
        let mut rng = Rng(seed);
        let t = Truth::draw(&mut rng);
        let mut s = Self {
            rng,
            t,
            cpu_w: 30.0,
            gpu_w: 10.0,
            air: 0.0,
            cpu_rise: 0.0,
            gpu_rise: 0.0,
            fans: vec![FanState::default(); SPECS.len()],
            faults: Vec::new(),
            stuck: BTreeMap::new(),
            lp: 0.0,
            phase: [0.0; 8],
        };
        s.advance(600.0);
        s
    }
    /// Heat in watts. Idle is about 30 and 10, the calibration load 75 and 105.
    pub fn load(&mut self, cpu_watts: f32, gpu_watts: f32) {
        self.cpu_w = cpu_watts;
        self.gpu_w = gpu_watts;
    }
    /// Moves simulated time on. Nothing else does.
    pub fn advance(&mut self, seconds: f32) {
        let mut left = seconds;
        while left > 0.0 {
            let dt = left.min(1.0);
            self.step(dt);
            left -= dt;
        }
    }
    pub fn fault(&mut self, f: Fault) {
        let frozen = match &f {
            Fault::SensorStuck(id) => SENSORS.iter().position(|s| s.0 == id.as_str()).map(|i| {
                let v = quantize(id, self.sensor_true(i));
                (id.clone(), v)
            }),
            _ => None,
        };
        if let Some((id, v)) = frozen {
            self.stuck.insert(id, v);
        }
        self.faults.push(f);
    }
    pub fn clear_faults(&mut self) {
        self.faults.clear();
        self.stuck.clear();
    }
    /// What a mic at the seat would hear now: 48 kHz mono. Also advances time by `seconds`.
    pub fn record(&mut self, seconds: f32) -> Vec<f32> {
        let blocks = (seconds / BLOCK_SECONDS).round() as usize;
        let mut out = Vec::with_capacity(blocks * BLOCK_SAMPLES);
        for _ in 0..blocks {
            // Fan speeds change between blocks, so advance first.
            self.advance(BLOCK_SECONDS);
            out.extend(self.sound());
        }
        out
    }
    /// The true CPU and GPU temperature after infinite time at these RPMs (order of `Snapshot::fans`), to check fits.
    pub fn truth(&self, cpu_watts: f32, gpu_watts: f32, rpm: &[f32]) -> (f32, f32) {
        let [air, cpu, gpu] = self.t.settle(cpu_watts, gpu_watts, rpm);
        (self.t.room + air + cpu, self.t.room + self.t.w_g * air + gpu)
    }

    /// The true duty below which this fan stops, to check what calibration finds.
    #[cfg(test)]
    pub fn stop_of(&self, fan: &str) -> f32 {
        index(fan).and_then(|i| SPECS[i].stop).unwrap_or(0.0)
    }

    /// Noise-free true temperature of sensor `i` in `SENSORS`.
    fn sensor_true(&self, i: usize) -> f32 {
        let (cpu, gpu) = self.temps_true();
        let air = self.t.room + self.air;
        match i {
            0 => cpu,
            1 => gpu,
            2 => air,
            3 => air + 2.0,
            4 => cpu - 2.0,
            5 => gpu - 5.0,
            // The VRM runs warm with CPU power. These offsets are guesses, nothing fits them.
            6 => air + 0.2 * self.cpu_w,
            _ => air + 0.1 * self.cpu_w,
        }
    }

    fn temps_true(&self) -> (f32, f32) {
        let room = self.t.room;
        (room + self.air + self.cpu_rise, room + self.t.w_g * self.air + self.gpu_rise)
    }

    fn reading(&mut self, i: usize) -> Option<f32> {
        let id = SENSORS[i].0;
        if self.faults.contains(&Fault::SensorMissing(id.into())) {
            return None;
        }
        if let Some(&v) = self.stuck.get(id) {
            return Some(v);
        }
        Some(quantize(id, self.sensor_true(i) + 0.3 * self.rng.white()))
    }

    /// One step of `dt` seconds (at most 1). Each part moves exactly towards its target, so any step is stable.
    fn step(&mut self, dt: f32) {
        let (cpu, gpu) = self.temps_true();
        for (i, spec) in SPECS.iter().enumerate() {
            let stolen = stolen_duty(&self.faults, spec.id);
            let stalled = self.faults.contains(&Fault::Stalled(spec.id.into()));
            let f = &mut self.fans[i];
            // Another program's duty wins over ours, and over the firmware.
            let soft = stolen.or(f.taken.then_some(f.duty));
            let duty = if spec.id.starts_with("nvml") {
                match soft {
                    Some(d) => {
                        f.running = true;
                        d
                    }
                    None => {
                        // Card firmware: off from 60 °C up, 30% to 100% from 60 to 83 °C, off again below 50 °C.
                        f.running = gpu >= if f.running { 50.0 } else { 60.0 };
                        (30.0 + 70.0 * (gpu - 60.0) / 23.0).clamp(30.0, 100.0)
                    }
                }
            } else {
                let d = soft.unwrap_or(bios(cpu));
                // A stopped fan must reach start, a turning one only stop, so it does not hunt at the edge.
                f.running = match spec.stop {
                    None => true,
                    Some(s) => d >= if f.running { s } else { s + 6.0 },
                };
                d
            };
            let target = if f.running { curve_rpm(spec.curve, duty) } else { 0.0 };
            f.rpm = if stalled {
                0.0
            } else {
                // Time constant 1.5 s, but board fans ramp no faster than this, as measured on the dev PC.
                // Below 1 RPM a fan is simply stopped, so it reads exactly 0.
                let ramp = spec.max() / if spec.id.starts_with("ite") { 19.0 } else { 5.0 } * dt;
                let r = f.rpm + ((target - f.rpm) * (1.0 - (-dt / 1.5).exp())).clamp(-ramp, ramp);
                if r < 1.0 { 0.0 } else { r }
            };
        }

        let rpm: Vec<f32> = self.fans.iter().map(|f| f.rpm).collect();
        let [air, cpu_eq, gpu_eq] = self.t.settle(self.cpu_w, self.gpu_w, &rpm);
        let k = |tau: f32| 1.0 - (-dt / tau).exp();
        self.air += (air - self.air) * k(60.0);
        self.cpu_rise += (cpu_eq - self.cpu_rise) * k(8.0);
        self.gpu_rise += (gpu_eq - self.gpu_rise) * k(20.0);
    }

    /// Next `BLOCK_SAMPLES` of sound at the current speeds: broadband noise, blade-pass tones, the case
    /// resonance and room noise.
    fn sound(&mut self) -> Vec<f32> {
        // Per fan: RMS of its broadband noise, and blade-pass frequency.
        let params: Vec<(f32, f32)> = SPECS
            .iter()
            .zip(&self.fans)
            .map(|(s, f)| {
                if f.rpm <= 0.0 {
                    return (0.0, 0.0);
                }
                let db = s.level + 50.0 * f.rpm.log10();
                (10f32.powf((db - 90.0) / 20.0), s.blades * f.rpm / 60.0)
            })
            .collect();
        // The resonance is excited only while the front blade-pass frequency is within 6 Hz of it.
        let excite = (1.0 - (params[FRONT].1 - RESONANCE_HZ).abs() / 6.0).max(0.0);

        let mut out = Vec::with_capacity(BLOCK_SAMPLES);
        let mut lp = self.lp;
        for _ in 0..BLOCK_SAMPLES {
            let mut white = 0.0;
            let mut tone = 0.0;
            for (i, &(rms, hz)) in params.iter().enumerate() {
                white += rms * self.rng.white();
                // Blade-pass tone and its second harmonic. Equal blade counts beat when RPMs differ.
                let p = self.phase[i];
                tone += 0.7 * rms * (p.sin() + 0.3 * (2.0 * p).sin());
                self.phase[i] = (p + TAU * hz / RATE) % TAU;
            }
            let r = self.phase[7];
            tone += 0.004 * excite * r.sin();
            self.phase[7] = (r + TAU * RESONANCE_HZ / RATE) % TAU;

            lp = LP_POLE * lp + white;
            out.push(lp * LP_GAIN + tone + 0.001 * self.rng.white());
        }
        self.lp = lp;
        out
    }
}

impl Hw for Sim {
    fn read(&mut self) -> Snapshot {
        let mut s = Snapshot { cpu_watts: Some(self.cpu_w), gpu_watts: Some(self.gpu_w), ..Snapshot::default() };
        for (i, &(id, name)) in SENSORS.iter().enumerate() {
            s.temps.push(Temp { id: id.into(), name: name.into(), celsius: self.reading(i) });
        }
        for (i, spec) in SPECS.iter().enumerate() {
            let f = self.fans[i];
            let soft = stolen_duty(&self.faults, spec.id).or(f.taken.then_some(f.duty));
            s.fans.push(Fan {
                id: spec.id.into(),
                name: spec.name.into(),
                rpm: Some(f.rpm),
                mode: if soft.is_some() { Mode::Software } else { Mode::Firmware },
                duty: soft,
            });
        }
        s
    }

    fn set(&mut self, fan: &str, percent: f32) -> Res<()> {
        let i = index(fan).ok_or_else(|| format!("no fan called {fan}"))?;
        if self.faults.contains(&Fault::WriteFails(fan.into())) {
            return Err(format!("{fan}: write failed"));
        }
        // NaN fails the range check too.
        if !(0.0..=100.0).contains(&percent) {
            return Err(format!("{fan}: {percent} % is outside 0-100"));
        }
        if fan.starts_with("nvml") && percent < 30.0 {
            return Err(format!("{fan}: the GPU refuses duties below 30 %"));
        }
        let f = &mut self.fans[i];
        f.taken = true;
        f.duty = percent;
        Ok(())
    }

    fn release(&mut self, fan: &str) -> Res<()> {
        if let Some(i) = index(fan) {
            self.fans[i].taken = false;
        }
        Ok(())
    }

    fn beat(&mut self) -> Res<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fan<'a>(s: &'a Snapshot, id: &str) -> &'a Fan {
        s.fans.iter().find(|f| f.id == id).unwrap()
    }

    fn temp(s: &Snapshot, id: &str) -> Option<f32> {
        s.temps.iter().find(|t| t.id == id).unwrap().celsius
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    #[test]
    fn rpm_follows_the_table() {
        // PLAN section 2 at 20, 50 and 100 %.
        let table = [
            ("nvml0/0", [1000.0, 1657.0, 3291.0]),
            ("nvml0/1", [1000.0, 1657.0, 3291.0]),
            ("ite/0", [380.0, 850.0, 1500.0]),
            ("ite/1", [1136.0, 2064.0, 3184.0]),
            ("ite/2", [481.0, 1000.0, 1607.0]),
            ("ite/3", [396.0, 938.0, 1480.0]),
            ("ite/4", [493.0, 1031.0, 1658.0]),
        ];
        for (k, duty) in [20.0, 50.0, 100.0].into_iter().enumerate() {
            let mut s = Sim::new(1);
            for (id, _) in table {
                // The GPU refuses 20 %, so only check that it does.
                match s.set(id, duty) {
                    Ok(()) => {}
                    Err(_) => assert!(id.starts_with("nvml") && duty < 30.0, "{id} at {duty} %"),
                }
            }
            s.advance(30.0);
            let snap = s.read();
            for (id, rpm) in table {
                if id.starts_with("nvml") && duty < 30.0 {
                    continue;
                }
                let got = fan(&snap, id).rpm.unwrap();
                assert!((got - rpm[k]).abs() <= 0.02 * rpm[k], "{id} at {duty} %: {got} rpm, table {}", rpm[k]);
            }
        }
    }

    #[test]
    fn start_and_stop_have_hysteresis() {
        // Bottom 1 stops below 16 % and starts at 22 %.
        let mut s = Sim::new(1);
        let rpm_after = |s: &mut Sim, duty: f32| {
            s.set("ite/2", duty).unwrap();
            // Long enough for a stopping fan to fall below 1 RPM and read exactly 0.
            s.advance(20.0);
            fan(&s.read(), "ite/2").rpm.unwrap()
        };
        // It is turning from the firmware at first, so stop it before testing the start.
        assert_eq!(rpm_after(&mut s, 10.0), 0.0);
        assert_eq!(rpm_after(&mut s, 18.0), 0.0, "18 % does not start a stopped fan");
        assert!(rpm_after(&mut s, 22.0) > 0.0, "22 % starts it");
        assert!(rpm_after(&mut s, 18.0) > 0.0, "18 % keeps it turning");
        assert_eq!(rpm_after(&mut s, 15.0), 0.0, "15 % stops it");
    }

    #[test]
    fn temperatures_settle_to_truth() {
        let mut s = Sim::new(5);
        s.load(75.0, 105.0);
        for spec in SPECS.iter() {
            s.set(spec.id, 60.0).unwrap();
        }
        s.advance(600.0);
        let snap = s.read();
        let rpm: Vec<f32> = snap.fans.iter().map(|f| f.rpm.unwrap()).collect();
        let (cpu, gpu) = s.truth(75.0, 105.0, &rpm);
        // Sensor noise is 0.3 °C, so 1 °C is more than three sigma.
        assert!((temp(&snap, "cpu").unwrap() - cpu).abs() < 1.0);
        assert!((temp(&snap, "nvml0").unwrap() - gpu).abs() < 1.0);
    }

    #[test]
    fn each_fault_is_visible() {
        let mut s = Sim::new(2);
        s.fault(Fault::SensorMissing("ite/temp4".into()));
        assert_eq!(temp(&s.read(), "ite/temp4"), None);

        s.fault(Fault::SensorStuck("nvml0".into()));
        let frozen = temp(&s.read(), "nvml0");
        s.load(75.0, 105.0);
        s.advance(300.0);
        assert_eq!(temp(&s.read(), "nvml0"), frozen);

        s.fault(Fault::Stalled("ite/1".into()));
        s.set("ite/1", 100.0).unwrap();
        s.advance(10.0);
        assert_eq!(fan(&s.read(), "ite/1").rpm, Some(0.0));

        s.fault(Fault::Stolen("ite/2".into(), 33.0));
        let stolen = fan(&s.read(), "ite/2").clone();
        assert_eq!((stolen.mode, stolen.duty), (Mode::Software, Some(33.0)));

        s.fault(Fault::WriteFails("ite/4".into()));
        assert!(s.set("ite/4", 50.0).is_err());
        s.clear_faults();
        assert!(s.set("ite/4", 50.0).is_ok());
    }

    #[test]
    fn same_seed_same_data() {
        let run = |seed| {
            let mut s = Sim::new(seed);
            s.load(75.0, 105.0);
            s.set("ite/3", 70.0).unwrap();
            let audio = s.record(0.5);
            let temps: Vec<Option<f32>> = s.read().temps.iter().map(|t| t.celsius).collect();
            (audio, temps)
        };
        assert_eq!(run(9), run(9));
        assert_ne!(run(9).0, run(10).0);
    }

    #[test]
    fn louder_fan_is_louder_in_the_recording() {
        let mut s = Sim::new(3);
        s.set("ite/1", 30.0).unwrap();
        s.advance(5.0);
        let quiet = s.record(1.0);
        s.set("ite/1", 100.0).unwrap();
        s.advance(5.0);
        let loud = s.record(1.0);
        assert!(rms(&loud) > 2.0 * rms(&quiet), "rms {} vs {}", rms(&loud), rms(&quiet));
        assert!(loud.iter().all(|x| x.abs() < 0.5));
    }
}
