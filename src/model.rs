//! Fan maps, noise law and cooling model, and how to fit them (docs/PLAN.md sections 5.3 and 5.5).

use crate::config::Role;
use serde::{Deserialize, Serialize};

/// Everything calibration learns. Stored next to the config.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    /// Level of the room alone, in the same dB as the fans.
    pub room_db: f32,
    /// Watts of the CPU and of the GPU, each idle and under the calibration load. Missing in models of older versions.
    #[serde(default)]
    pub heat: Option<[[f32; 2]; 2]>,
    pub fans: Vec<FanModel>,
    pub thermal: Thermal,
}

/// One fan, or several that always run together.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FanModel {
    /// Matches `hw::Fan::id`.
    pub id: String,
    pub role: Role,
    /// `[percent, rpm]`, both rising. At least two points.
    pub map: Vec<[f32; 2]>,
    /// Percent that reliably starts it, and the lowest percent at which it keeps turning.
    pub start: f32,
    pub stop: f32,
    pub noise: NoiseLaw,
    /// `[rpm, dB]` above which a tone at that speed stands out, already less the 6 dB allowance. Rising RPM.
    pub tones: Vec<[f32; 2]>,
    /// `[low rpm, high rpm]` that make the case resonate.
    pub avoid: Vec<[f32; 2]>,
    pub blades: Option<u8>,
}

/// `dB = a + k * log10(rpm)`
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoiseLaw {
    pub a: f32,
    pub k: f32,
}

/// The equations of section 5.5. Speeds are RPM as a fraction of that fan's maximum, in the order of `Model::fans`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Thermal {
    pub room: f32,
    pub c0: f32,
    /// Airflow per fan, 0 for the CPU and GPU fans.
    pub c: Vec<f32>,
    pub a_cpu: f32,
    pub b_cpu: f32,
    pub w_gpu: f32,
    pub a_gpu: f32,
    pub b_gpu: f32,
    /// Index of the CPU and GPU fan in `Model::fans`.
    pub cpu_fan: usize,
    pub gpu_fan: usize,
}

/// One finished cooling run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Run {
    pub p_cpu: f32,
    pub p_gpu: f32,
    pub speeds: Vec<f32>,
    /// Settled temperatures.
    pub cpu: f32,
    pub gpu: f32,
}

/// One moment of a loaded cooling test.
#[derive(Clone, Debug, PartialEq)]
pub struct Sample {
    /// Seconds.
    pub t: f32,
    /// CPU and GPU.
    pub watts: [f32; 2],
    pub speeds: Vec<f32>,
    pub temps: [f32; 2],
}

/// Expected error of one reading every 3 s, CPU and GPU. Far above the sensors' own, as neighbouring errors are alike.
const LINE_SIGMA: [f64; 2] = [3.0, 1.6];

/// Weights of section 5.3: dB per unit of tone, and dB per beating pair.
const W_TONE: f64 = 0.5;
const W_BEAT: f64 = 2.0;
/// Pull of `k` towards 50. Small, so it only matters when the speeds barely differ.
const K_PULL: f64 = 1e-3;

/// Value at `x` on `[x, y]` points sorted by x: linear between them, clamped at the ends.
fn lerp(p: &[[f32; 2]], x: f32) -> f32 {
    let Some(last) = p.last() else { return 0.0 };
    if x <= p[0][0] {
        return p[0][1];
    }
    for w in p.windows(2) {
        if x <= w[1][0] {
            let span = w[1][0] - w[0][0];
            // Equal x values: take the later point, so no division by zero.
            return if span > 0.0 { w[0][1] + (x - w[0][0]) / span * (w[1][1] - w[0][1]) } else { w[1][1] };
        }
    }
    last[1]
}

impl FanModel {
    pub fn max_rpm(&self) -> f32 {
        self.map.last().map_or(0.0, |p| p[1])
    }
    /// Linear between map points, 0 below `stop`.
    pub fn rpm(&self, percent: f32) -> f32 {
        if percent < self.stop { 0.0 } else { lerp(&self.map, percent) }
    }
    /// The inverse. 0 for 0 RPM, never below `stop` otherwise.
    pub fn percent(&self, rpm: f32) -> f32 {
        if rpm <= 0.0 {
            return 0.0;
        }
        let m = &self.map;
        // The first segment that reaches `rpm` gives the lowest percent, which is what a flat part needs.
        let mut p = m.last().map_or(0.0, |l| l[0]);
        if rpm <= m[0][1] {
            p = m[0][0];
        } else if let Some(w) = m.windows(2).find(|w| rpm <= w[1][1]) {
            p = w[0][0] + (rpm - w[0][1]) / (w[1][1] - w[0][1]) * (w[1][0] - w[0][0]);
        }
        p.max(self.stop)
    }
    /// dB at this RPM; `None` when stopped.
    pub fn db(&self, rpm: f32) -> Option<f32> {
        (rpm > 0.0).then(|| self.noise.a + self.noise.k * rpm.log10())
    }
}

impl Model {
    /// The quiet room in dB of full scale. `None` if the calibration had no microphone: its stand-in is positive.
    pub fn room(&self) -> Option<f32> {
        (self.room_db < 0.0).then_some(self.room_db)
    }

    /// Level of the room and all fans at these percents, without the penalties of `cost`.
    pub fn level(&self, percent: &[f32]) -> f32 {
        let db = self.fans.iter().zip(percent).filter_map(|(f, &p)| f.db(f.rpm(p)));
        10.0 * db.chain([self.room_db]).map(|d| 10f32.powf(d / 10.0)).sum::<f32>().log10()
    }
}

impl NoiseLaw {
    /// `[rpm, dB]` of points clearly above the room. With fewer than two distinct speeds `k` is 50; `k` is
    /// always kept within 30-90 (a real CPU cooler had 80), pulled gently towards 50. `None` without any point.
    pub fn fit(points: &[[f32; 2]]) -> Option<Self> {
        let pts: Vec<[f64; 2]> = points
            .iter()
            .filter(|p| p[0] > 0.0 && p[0].is_finite() && p[1].is_finite())
            .map(|p| [f64::from(p[0]).log10(), f64::from(p[1])])
            .collect();
        if pts.is_empty() {
            return None;
        }
        let n = pts.len() as f64;
        let mx = pts.iter().map(|p| p[0]).sum::<f64>() / n;
        let my = pts.iter().map(|p| p[1]).sum::<f64>() / n;
        let sxx: f64 = pts.iter().map(|p| (p[0] - mx).powi(2)).sum();
        let sxy: f64 = pts.iter().map(|p| (p[0] - mx) * (p[1] - my)).sum();
        // Least squares with the penalty K_PULL * (k - 50)^2. With no spread, sxx is 0 and k is exactly 50.
        let k = ((sxy + K_PULL * 50.0) / (sxx + K_PULL)).clamp(30.0, 90.0);
        let a = my - k * mx;
        Some(Self { a: a as f32, k: k as f32 })
    }
}

/// Section 5.5 in f64, shared by `Thermal::temps` and `Thermal::fit`.
#[derive(Clone, Copy)]
struct Coef {
    c0: f64,
    a_cpu: f64,
    b_cpu: f64,
    a_gpu: f64,
    b_gpu: f64,
    w_gpu: f64,
    room: f64,
}

/// Settled CPU and GPU temperature. `flow` is the sum of c_i * N_i over the case fans.
fn eq55(k: Coef, flow: f64, p_cpu: f64, p_gpu: f64, n_cpu: f64, n_gpu: f64) -> (f64, f64) {
    // A stopped CPU or GPU fan counts as at least 10%, so the power term never divides by zero.
    let air = (p_cpu + p_gpu) / (k.c0 + flow);
    let cpu = k.room + air + p_cpu * (k.a_cpu + k.b_cpu / n_cpu.max(0.1).powf(0.8));
    let gpu = k.room + k.w_gpu * air + p_gpu * (k.a_gpu + k.b_gpu / n_gpu.max(0.1).powf(0.8));
    (cpu, gpu)
}

impl Thermal {
    fn coef(&self) -> Coef {
        Coef {
            c0: f64::from(self.c0),
            a_cpu: f64::from(self.a_cpu),
            b_cpu: f64::from(self.b_cpu),
            a_gpu: f64::from(self.a_gpu),
            b_gpu: f64::from(self.b_gpu),
            w_gpu: f64::from(self.w_gpu),
            room: f64::from(self.room),
        }
    }

    /// Settled CPU and GPU temperature. A stopped GPU fan counts as 10% of its maximum, never as a division by zero.
    pub fn temps(&self, p_cpu: f32, p_gpu: f32, speeds: &[f32]) -> (f32, f32) {
        let flow: f64 = self.c.iter().zip(speeds).map(|(c, n)| f64::from(*c) * f64::from(*n)).sum();
        let (cpu, gpu) = eq55(
            self.coef(),
            flow,
            f64::from(p_cpu),
            f64::from(p_gpu),
            f64::from(speeds[self.cpu_fan]),
            f64::from(speeds[self.gpu_fan]),
        );
        (cpu as f32, gpu as f32)
    }

    /// Makes the model right where the PC was measured: `miss` is measured less predicted, in °C, at these watts. It goes
    /// to the parts in proportion to their heat, so an idle PC is hardly corrected.
    pub fn correct(&mut self, watts: [f32; 2], miss: [f32; 2]) {
        self.a_cpu = (self.a_cpu + miss[0] / watts[0].max(1.0)).max(0.01);
        self.a_gpu = (self.a_gpu + miss[1] / watts[1].max(1.0)).max(0.01);
    }

    /// Regularised least squares on the logarithms of the parameters. `sigma` is the expected error of a settled
    /// temperature in °C. Priors are those of docs/research/calibration_sim.py. Returns the RMS error too.
    pub fn fit(runs: &[Run], roles: &[Role], sigma: f32) -> Result<(Self, f32), String> {
        if runs.is_empty() {
            return Err("no cooling runs".into());
        }
        let cpu_fan = roles.iter().position(|r| *r == Role::Cpu).ok_or("no CPU fan")?;
        let gpu_fan = roles.iter().position(|r| *r == Role::Gpu).ok_or("no GPU fan")?;
        if !(sigma.is_finite() && sigma > 0.0) {
            return Err("sigma must be positive".into());
        }
        for r in runs {
            if r.speeds.len() != roles.len() {
                return Err(format!("run has {} speeds for {} fans", r.speeds.len(), roles.len()));
            }
            if ![r.p_cpu, r.p_gpu, r.cpu, r.gpu].iter().chain(&r.speeds).all(|v| v.is_finite()) {
                return Err("non-finite run data".into());
            }
        }
        // Only case fans move air. CPU, pump and GPU fans sit on their own cooler and carry none.
        let case: Vec<usize> = (0..roles.len()).filter(|&i| matches!(roles[i], Role::Case | Role::Unknown)).collect();
        let m = case.len();
        // Parameters: c0, one per case fan, a_cpu, b_cpu, a_gpu, b_gpu, w_gpu, room.
        let mut prior = vec![6.0];
        prior.extend(case.iter().map(|_| 7.0));
        prior.extend([0.35, 0.16, 0.12, 0.11, 1.0, 24.0]);
        let n = prior.len();
        let s = f64::from(sigma);

        let coef = |p: &[f64]| Coef {
            c0: p[0],
            a_cpu: p[m + 1],
            b_cpu: p[m + 2],
            a_gpu: p[m + 3],
            b_gpu: p[m + 4],
            w_gpu: p[m + 5],
            room: p[m + 6],
        };
        // Residuals for log-parameters q: temperatures scaled by sigma, then the prior pull q / 0.5.
        let resid = |q: &[f64]| -> Vec<f64> {
            let p: Vec<f64> = prior.iter().zip(q).map(|(pr, x)| pr * x.exp()).collect();
            let k = coef(&p);
            let mut out = Vec::with_capacity(2 * runs.len() + n);
            for r in runs {
                let flow: f64 = case.iter().enumerate().map(|(j, &i)| p[1 + j] * f64::from(r.speeds[i])).sum();
                let (t_cpu, t_gpu) = eq55(
                    k,
                    flow,
                    f64::from(r.p_cpu),
                    f64::from(r.p_gpu),
                    f64::from(r.speeds[cpu_fan]),
                    f64::from(r.speeds[gpu_fan]),
                );
                out.push((t_cpu - f64::from(r.cpu)) / s);
                out.push((t_gpu - f64::from(r.gpu)) / s);
            }
            out.extend(q.iter().map(|x| x / 0.5));
            out
        };

        let (q, r) = least_squares(vec![0.0; n], resid);
        let p: Vec<f64> = prior.iter().zip(&q).map(|(pr, x)| pr * x.exp()).collect();
        let mut c = vec![0.0; roles.len()];
        for (j, &i) in case.iter().enumerate() {
            c[i] = p[1 + j] as f32;
        }
        let th = Thermal {
            room: p[n - 1] as f32,
            c0: p[0] as f32,
            c,
            a_cpu: p[m + 1] as f32,
            b_cpu: p[m + 2] as f32,
            a_gpu: p[m + 3] as f32,
            b_gpu: p[m + 4] as f32,
            w_gpu: p[m + 5] as f32,
            cpu_fan,
            gpu_fan,
        };
        // RMS over the temperatures only: the first rows of the residual vector, scaled back to degC.
        let temps = 2 * runs.len();
        let rms = (r[..temps].iter().map(|v| v * v).sum::<f64>() / temps as f64).sqrt() * s;
        Ok((th, rms as f32))
    }

    /// Like `fit`, but from everything that happened, so nothing needs to settle (docs/AUDIT.md F1). Each part is one
    /// stretch without gaps. The coolers and the case air follow `eq55` with their own delays: heat capacities in J/K, and
    /// seconds for the air. `room` is a sensor that reads the room. Without it, the test's constant heat cannot tell a
    /// warm room from a chip with a high resistance. Returns the RMS error of the CPU and of the GPU too.
    pub fn fit_line(parts: &[Vec<Sample>], roles: &[Role], room: Option<f32>) -> Result<(Self, [f32; 2]), String> {
        let cpu_fan = roles.iter().position(|r| *r == Role::Cpu).ok_or("no CPU fan")?;
        let gpu_fan = roles.iter().position(|r| *r == Role::Gpu).ok_or("no GPU fan")?;
        let count: usize = parts.iter().map(Vec::len).sum();
        if parts.iter().any(|p| p.len() < 5) || count < 30 {
            return Err("the cooling test is too short".into());
        }
        let ok = |s: &Sample| {
            s.speeds.len() == roles.len()
                && s.watts.iter().chain(&s.temps).chain(&s.speeds).chain([&s.t]).all(|v| v.is_finite())
        };
        if !parts.iter().flatten().all(ok) || parts.iter().any(|p| p.windows(2).any(|w| w[1].t <= w[0].t)) {
            return Err("bad cooling data".into());
        }
        let case: Vec<usize> = (0..roles.len()).filter(|&i| matches!(roles[i], Role::Case | Role::Unknown)).collect();
        let m = case.len();
        // As in `fit`, then the heat capacities of the CPU and GPU cooler and the delay of the air.
        let mut prior = vec![6.0];
        prior.extend(case.iter().map(|_| 7.0));
        prior.extend([0.35, 0.16, 0.12, 0.11, 1.0, f64::from(room.unwrap_or(24.0)), 150.0, 300.0, 90.0]);
        let n = prior.len();
        let mut spread = vec![0.5; n - 3];
        spread.extend([1.0; 3]);
        if room.is_some() {
            spread[m + 6] = 0.05;
        }
        let params = |q: &[f64]| -> Vec<f64> { prior.iter().zip(q).map(|(p, x)| p * x.exp()).collect() };
        // Temperature errors in degC. After the parameters, `q` has the warmth of air and coolers at each part's start.
        let errors = |q: &[f64]| -> Vec<[f64; 2]> {
            let p = params(&q[..n]);
            let mut out = Vec::with_capacity(count);
            for (part, start) in parts.iter().zip(q[n..].chunks(3)) {
                let mut x = [start[0], start[1], start[2]];
                let mut last = part[0].t;
                for s in part {
                    let [pc, pg] = s.watts.map(f64::from);
                    let flow: f64 = case.iter().enumerate().map(|(j, &i)| p[1 + j] * f64::from(s.speeds[i])).sum();
                    let film = |b: f64, i: usize| b / f64::from(s.speeds[i]).max(0.1).powf(0.8);
                    let (rc, rg) = (film(p[m + 2], cpu_fan), film(p[m + 4], gpu_fan));
                    let goal = [(pc + pg) / (p[0] + flow), pc * rc, pg * rg];
                    let tau = [p[m + 9], p[m + 7] * rc, p[m + 8] * rg];
                    let dt = f64::from(s.t - last);
                    last = s.t;
                    for ((x, goal), tau) in x.iter_mut().zip(goal).zip(tau) {
                        *x -= (goal - *x) * (-dt / tau).exp_m1();
                    }
                    out.push([
                        p[m + 6] + x[0] + pc * p[m + 1] + x[1] - f64::from(s.temps[0]),
                        p[m + 6] + p[m + 5] * x[0] + pg * p[m + 3] + x[2] - f64::from(s.temps[1]),
                    ]);
                }
            }
            out
        };
        // A reading counts for the time since the one before.
        let weight: Vec<f64> = parts
            .iter()
            .flat_map(|p| p.iter().enumerate().map(|(i, s)| f64::from(s.t - p[i.saturating_sub(1)].t).min(3.0)))
            .map(|dt| (dt / 3.0).sqrt())
            .collect();
        let mut q = vec![0.0; n];
        q.resize(n + 3 * parts.len(), 10.0);
        let (q, _) = least_squares(q, |q| {
            let e = errors(q);
            let temps = e.iter().zip(&weight).flat_map(|(e, w)| [0, 1].map(|i| e[i] * w / LINE_SIGMA[i]));
            let pull = q[..n].iter().zip(&spread).map(|(x, s)| x / s);
            temps.chain(pull).chain(q[n..].iter().map(|x| (x - 10.0) / 10.0)).collect()
        });
        let p = params(&q[..n]);
        let e = errors(&q);
        let rms = [0, 1].map(|i| (e.iter().map(|e| e[i] * e[i]).sum::<f64>() / count as f64).sqrt() as f32);
        let mut c = vec![0.0; roles.len()];
        for (j, &i) in case.iter().enumerate() {
            c[i] = p[1 + j] as f32;
        }
        let th = Thermal {
            room: p[m + 6] as f32,
            c0: p[0] as f32,
            c,
            a_cpu: p[m + 1] as f32,
            b_cpu: p[m + 2] as f32,
            w_gpu: p[m + 5] as f32,
            a_gpu: p[m + 3] as f32,
            b_gpu: p[m + 4] as f32,
            cpu_fan,
            gpu_fan,
        };
        Ok((th, rms))
    }
}

/// Minimises the sum of squares of `resid` from `q`. Returns the best `q` and its residuals.
fn least_squares(mut q: Vec<f64>, resid: impl Fn(&[f64]) -> Vec<f64>) -> (Vec<f64>, Vec<f64>) {
    let n = q.len();
    // Levenberg-Marquardt with a forward-difference Jacobian.
    let mut r = resid(&q);
    let mut sse: f64 = r.iter().map(|v| v * v).sum();
    let mut mu = 1e-3;
    for _ in 0..200 {
        let mut jac = vec![vec![0.0; n]; r.len()];
        for j in 0..n {
            let mut qh = q.clone();
            qh[j] += 1e-6;
            for (i, (rh, r0)) in resid(&qh).iter().zip(&r).enumerate() {
                jac[i][j] = (rh - r0) / 1e-6;
            }
        }
        let mut jtj = vec![vec![0.0; n]; n];
        let mut g = vec![0.0; n];
        for (row, res) in jac.iter().zip(&r) {
            for (a, ra) in row.iter().enumerate() {
                g[a] -= ra * res;
                for (cell, rb) in jtj[a].iter_mut().zip(row) {
                    *cell += ra * rb;
                }
            }
        }
        // Raise the damping until a step lowers the error.
        let mut stepped = false;
        for _ in 0..10 {
            let mut damped = jtj.clone();
            for (a, row) in damped.iter_mut().enumerate() {
                row[a] *= 1.0 + mu;
            }
            let Some(step) = solve(damped, g.clone()) else { break };
            let trial: Vec<f64> = q.iter().zip(&step).map(|(x, d)| x + d).collect();
            let rt = resid(&trial);
            let st: f64 = rt.iter().map(|v| v * v).sum();
            if st < sse {
                q = trial;
                r = rt;
                sse = st;
                mu = (mu / 10.0).max(1e-12);
                stepped = true;
                break;
            }
            mu *= 10.0;
        }
        if !stepped {
            break;
        }
    }
    (q, r)
}

/// Solves `a x = b` for symmetric positive definite `a` by Cholesky. `None` if `a` is not positive definite.
fn solve(mut a: Vec<Vec<f64>>, mut b: Vec<f64>) -> Option<Vec<f64>> {
    let n = b.len();
    for j in 0..n {
        let d = a[j][j] - (0..j).map(|k| a[j][k] * a[j][k]).sum::<f64>();
        if d.is_nan() || d <= 0.0 {
            return None;
        }
        a[j][j] = d.sqrt();
        for i in j + 1..n {
            let s: f64 = (0..j).map(|k| a[i][k] * a[j][k]).sum();
            a[i][j] = (a[i][j] - s) / a[j][j];
        }
    }
    // L y = b, then L^T x = y.
    for i in 0..n {
        let s: f64 = (0..i).map(|k| a[i][k] * b[k]).sum();
        b[i] = (b[i] - s) / a[i][i];
    }
    for i in (0..n).rev() {
        let s: f64 = (i + 1..n).map(|k| a[k][i] * b[k]).sum();
        b[i] = (b[i] - s) / a[i][i];
    }
    Some(b)
}

/// Settled temperature of each run from its `[seconds, celsius]` samples: `T(t) = Tinf - A * exp(-t / tau)`,
/// one `tau` (5-300 s) shared by all runs. Returns `tau` and one `Tinf` per run.
pub fn settle(runs: &[Vec<[f32; 2]>]) -> Result<(f32, Vec<f32>), String> {
    if runs.is_empty() {
        return Err("no cooling runs".into());
    }
    for r in runs {
        if r.len() < 5 {
            return Err(format!("run has {} samples, need 5", r.len()));
        }
        if !r.iter().all(|p| p[0].is_finite() && p[1].is_finite()) {
            return Err("non-finite sample".into());
        }
    }
    // For a fixed tau the model is linear: T = Tinf + C * exp(-t / tau), with A = -C.
    // Solve each run by centred least squares and return the squared error with its Tinf values.
    let fit_tau = |tau: f64| -> (f64, Vec<f64>) {
        let mut sse = 0.0;
        let mut tinf = Vec::with_capacity(runs.len());
        for r in runs {
            let e: Vec<f64> = r.iter().map(|p| (-f64::from(p[0]) / tau).exp()).collect();
            let y: Vec<f64> = r.iter().map(|p| f64::from(p[1])).collect();
            let n = r.len() as f64;
            let (me, my) = (e.iter().sum::<f64>() / n, y.iter().sum::<f64>() / n);
            let sxx: f64 = e.iter().map(|v| (v - me).powi(2)).sum();
            let sxy: f64 = e.iter().zip(&y).map(|(v, w)| (v - me) * (w - my)).sum();
            // A run with no spread in its times has no shape to fit: take the mean, A = 0.
            let c = if sxx > 0.0 { sxy / sxx } else { 0.0 };
            let t0 = my - c * me;
            sse += e.iter().zip(&y).map(|(v, w)| (w - t0 - c * v).powi(2)).sum::<f64>();
            tinf.push(t0);
        }
        (sse, tinf)
    };
    // Coarse log grid over 5-300 s, then golden section between the neighbours of the best grid point.
    let grid: Vec<f64> = (0..=100).map(|i| 5.0 * 60f64.powf(f64::from(i) / 100.0)).collect();
    let best = (0..grid.len()).min_by(|&i, &j| fit_tau(grid[i]).0.total_cmp(&fit_tau(grid[j]).0)).unwrap_or(0);
    let (mut lo, mut hi) = (grid[best.saturating_sub(1)], grid[(best + 1).min(grid.len() - 1)]);
    let phi = (5f64.sqrt() - 1.0) / 2.0;
    for _ in 0..60 {
        let c = hi - phi * (hi - lo);
        let d = lo + phi * (hi - lo);
        if fit_tau(c).0 < fit_tau(d).0 {
            hi = d;
        } else {
            lo = c;
        }
    }
    let mut tau = (lo + hi) / 2.0;
    // Readings that jump about hardly tell one `tau` from another, and a long one then invents temperatures that were
    // never near. So the shortest that the data cannot tell from the best (2 sigma). Neighbouring errors that are
    // alike, with correlation `rho`, count as fewer samples.
    let (best, tinf) = fit_tau(tau);
    let (mut same, mut all, mut n) = (0.0, 0.0, 0.0);
    for (r, t0) in runs.iter().zip(&tinf) {
        let e: Vec<f64> = r.iter().map(|p| (-f64::from(p[0]) / tau).exp()).collect();
        let d: Vec<f64> = r.iter().map(|p| f64::from(p[1]) - t0).collect();
        let c = e.iter().zip(&d).map(|(e, d)| e * d).sum::<f64>() / e.iter().map(|e| e * e).sum::<f64>();
        let res: Vec<f64> = e.iter().zip(&d).map(|(e, d)| d - c * e).collect();
        same += res.windows(2).map(|w| w[0] * w[1]).sum::<f64>();
        all += res.iter().map(|v| v * v).sum::<f64>();
        n += res.len() as f64;
    }
    let rho = if all > 0.0 { (same / all).clamp(0.0, 0.99) } else { 0.0 };
    let enough = best * (1.0 + 4.0 * (1.0 + rho) / (n * (1.0 - rho)));
    if let Some(&short) = grid.iter().find(|&&t| fit_tau(t).0 <= enough) {
        tau = tau.min(short);
    }
    let (_, tinf) = fit_tau(tau);
    Ok((tau as f32, tinf.into_iter().map(|v| v as f32).collect()))
}

/// `[rpm, dB]` interpolated at `rpm`; 0 outside the table and for a stopped fan.
fn tone_db(tones: &[[f32; 2]], rpm: f32) -> f32 {
    match (tones.first(), tones.last()) {
        (Some(f), Some(l)) if rpm > 0.0 && (f[0]..=l[0]).contains(&rpm) => lerp(tones, rpm),
        _ => 0.0,
    }
}

/// Beat between two fans: same role, equal known blade counts, blade-pass frequencies 0.5-10 Hz apart,
/// both running and within 6 dB of each other.
fn beats(a: &FanModel, ra: f32, b: &FanModel, rb: f32) -> bool {
    let (Some(na), Some(nb)) = (a.blades, b.blades) else { return false };
    if a.role != b.role || na != nb {
        return false;
    }
    let df = (f64::from(na) * f64::from(ra - rb) / 60.0).abs();
    if !(0.5..=10.0).contains(&df) {
        return false;
    }
    match (a.db(ra), b.db(rb)) {
        (Some(x), Some(y)) => (x - y).abs() <= 6.0,
        _ => false,
    }
}

/// The cost J of section 5.3 in dB for these RPMs, in the order of `m.fans`.
/// Beat penalty: 1 for two same-role fans with known, equal blade counts whose blade-pass
/// frequencies differ by 0.5-10 Hz and whose levels are within 6 dB, else 0.
pub fn cost(m: &Model, rpm: &[f32]) -> f32 {
    let mut energy = 10f64.powf(f64::from(m.room_db) / 10.0);
    let mut tone = 0f32;
    for (f, &r) in m.fans.iter().zip(rpm) {
        if let Some(db) = f.db(r) {
            energy += 10f64.powf(f64::from(db) / 10.0);
            tone = tone.max(tone_db(&f.tones, r));
        }
    }
    let mut beat = 0u32;
    for (i, (a, &ra)) in m.fans.iter().zip(rpm).enumerate() {
        for (b, &rb) in m.fans.iter().zip(rpm).skip(i + 1) {
            beat += u32::from(beats(a, ra, b, rb));
        }
    }
    (10.0 * energy.log10() + W_TONE * f64::from(tone) + W_BEAT * f64::from(beat)) as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SplitMix64 with Box-Muller normals. Seeded, so the Monte Carlo repeats exactly.
    struct Rng(u64);
    impl Rng {
        fn unit(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
        }
        fn uniform(&mut self, lo: f64, hi: f64) -> f64 {
            lo + (hi - lo) * self.unit()
        }
        fn normal(&mut self, sd: f64) -> f64 {
            let u = self.unit().max(1e-300);
            let v = self.unit();
            sd * (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
        }
    }

    fn fan(role: Role, map: Vec<[f32; 2]>, stop: f32) -> FanModel {
        FanModel {
            id: "test".into(),
            role,
            map,
            start: 20.0,
            stop,
            noise: NoiseLaw { a: -120.0, k: 50.0 },
            tones: vec![],
            avoid: vec![],
            blades: None,
        }
    }

    fn model(fans: Vec<FanModel>) -> Model {
        let thermal = Thermal {
            room: 24.0,
            c0: 6.0,
            c: vec![],
            a_cpu: 0.35,
            b_cpu: 0.16,
            w_gpu: 1.0,
            a_gpu: 0.12,
            b_gpu: 0.11,
            cpu_fan: 0,
            gpu_fan: 0,
        };
        Model { room_db: 20.0, heat: None, fans, thermal }
    }

    /// A PC with the truth of calibration_sim.py: priors times random factors (zones CPU, four case, GPU).
    fn truth(rng: &mut Rng) -> Thermal {
        let base = [6.0, 10.0, 9.0, 5.0, 5.0, 0.35, 0.16, 0.12, 0.11, 1.0];
        let mut p: Vec<f64> = base.iter().map(|b| b * rng.uniform(0.6, 1.5)).collect();
        p.push(24.0 * rng.uniform(0.85, 1.15));
        Thermal {
            room: p[10] as f32,
            c0: p[0] as f32,
            c: vec![0.0, p[1] as f32, p[2] as f32, p[3] as f32, p[4] as f32, 0.0],
            a_cpu: p[5] as f32,
            b_cpu: p[6] as f32,
            w_gpu: p[9] as f32,
            a_gpu: p[7] as f32,
            b_gpu: p[8] as f32,
            cpu_fan: 0,
            gpu_fan: 5,
        }
    }

    /// The 8 Plackett-Burman runs of calibration_sim.py: 7 cyclic shifts of g, then all low.
    fn design() -> Vec<Vec<f32>> {
        let g = [1, 1, 1, 0, 1, 0, 0];
        let lo = [0.35, 0.4, 0.35, 0.4, 0.4, 0.35];
        let hi = [0.8, 0.85, 0.7, 0.85, 0.85, 0.75];
        (0..8).map(|i| (0..6).map(|j| if i < 7 && g[(j + 7 - i) % 7] == 1 { hi[j] } else { lo[j] }).collect()).collect()
    }

    #[test]
    fn monte_carlo_matches_section_5_5() {
        let mut rng = Rng(1);
        let roles = [Role::Cpu, Role::Case, Role::Case, Role::Case, Role::Case, Role::Gpu];
        let lo = [0.35f32, 0.4, 0.35, 0.4, 0.4, 0.35];
        let hi = [0.8f32, 0.85, 0.7, 0.85, 0.85, 0.75];
        let runs_speeds = design();
        // Section 5.5 table: average error on unseen settings, per sensor error.
        for (sd, table_mae) in [(0.5f64, 0.7f32), (1.0, 0.9), (2.0, 1.1)] {
            let (mut maes, mut p95s) = (Vec::new(), Vec::new());
            for _ in 0..60 {
                let t = truth(&mut rng);
                let mut runs = Vec::new();
                for sp in &runs_speeds {
                    let (cpu, gpu) = t.temps(75.0, 105.0, sp);
                    runs.push(Run {
                        p_cpu: 75.0,
                        p_gpu: 105.0,
                        speeds: sp.clone(),
                        cpu: cpu + rng.normal(sd) as f32,
                        gpu: gpu + rng.normal(sd) as f32,
                    });
                }
                let (fit, _) = Thermal::fit(&runs, &roles, sd as f32).unwrap();
                let held_out: Vec<Vec<f32>> = (0..300)
                    .map(|_| (0..6).map(|j| rng.uniform(f64::from(lo[j]), f64::from(hi[j])) as f32).collect())
                    .collect();
                let mut errs = Vec::new();
                for (a, b) in [(75.0, 105.0), (75.0, 15.0), (30.0, 105.0)] {
                    for sp in &held_out {
                        let (tc, tg) = t.temps(a, b, sp);
                        let (fc, fg) = fit.temps(a, b, sp);
                        errs.push((fc - tc).abs());
                        errs.push((fg - tg).abs());
                    }
                }
                maes.push(errs.iter().sum::<f32>() / errs.len() as f32);
                errs.sort_by(|x, y| x.total_cmp(y));
                p95s.push(errs[errs.len() * 95 / 100]);
            }
            let mae = maes.iter().sum::<f32>() / 60.0;
            let p95 = p95s.iter().sum::<f32>() / 60.0;
            let worst = p95s.iter().copied().fold(0.0, f32::max);
            println!("sd {sd} C: MAE {mae:.2} C (table {table_mae}), mean p95 {p95:.2} C, worst p95 {worst:.2} C");
            assert!(mae <= table_mae * 1.2, "sd {sd}: MAE {mae} is more than 20% above the table {table_mae}");
        }
    }

    /// The 8 runs of a real calibration on PCs as slow as a real one: coolers of 550 and 260 J/K, air 150 s.
    #[test]
    fn one_timeline_beats_settling_run_by_run() {
        let mut rng = Rng(5);
        let roles = [Role::Cpu, Role::Case, Role::Case, Role::Case, Role::Case, Role::Gpu];
        let w = [100.0, 115.0f32];
        let mut sums = [0.0f32; 2];
        for _ in 0..20 {
            let t = truth(&mut rng);
            let film = |b: f32, n: f32| f64::from(b / n.max(0.1).powf(0.8));
            let (mut x, mut noise) = ([8.0, 5.0, 2.0f64], [0.0f64; 2]);
            let (mut line, mut logs, mut runs, mut now) = (vec![], [vec![], vec![]], vec![], 0.0f32);
            for (k, sp) in design().iter().rev().enumerate() {
                let secs = if k == 0 { 72 } else { 48 };
                let mut log = [vec![], vec![]];
                for s in 1..=secs {
                    now += 1.0;
                    let flow: f32 = t.c.iter().zip(sp).map(|(c, n)| c * n).sum();
                    let (rc, rg) = (film(t.b_cpu, sp[0]), film(t.b_gpu, sp[5]));
                    let goal = [f64::from((w[0] + w[1]) / (t.c0 + flow)), f64::from(w[0]) * rc, f64::from(w[1]) * rg];
                    for ((x, g), tau) in x.iter_mut().zip(goal).zip([150.0, 550.0 * rc, 260.0 * rg]) {
                        *x += (g - *x) * (1.0 - (-1.0 / tau).exp());
                    }
                    noise = [0.8 * noise[0] + rng.normal(0.9), 0.8 * noise[1] + rng.normal(0.35)];
                    let cpu = f64::from(t.room + w[0] * t.a_cpu) + x[0] + x[1] + noise[0];
                    let gpu = f64::from(t.room + w[1] * t.a_gpu) + f64::from(t.w_gpu) * x[0] + x[2] + noise[1];
                    let temps = [cpu.round() as f32, gpu.round() as f32];
                    line.push(Sample { t: now, watts: w, speeds: sp.clone(), temps });
                    if s > 12 {
                        (0..2).for_each(|i| log[i].push([s as f32, temps[i]]));
                    }
                }
                let [c, g] = log;
                logs[0].push(c);
                logs[1].push(g);
                runs.push(Run { p_cpu: w[0], p_gpu: w[1], speeds: sp.clone(), cpu: 0.0, gpu: 0.0 });
            }
            let (cpu, gpu) = (settle(&logs[0]).unwrap().1, settle(&logs[1]).unwrap().1);
            for ((r, c), g) in runs.iter_mut().zip(cpu).zip(gpu) {
                (r.cpu, r.gpu) = (c, g);
            }
            let old = Thermal::fit(&runs, &roles, 1.0).unwrap().0;
            let new = Thermal::fit_line(&[line], &roles, Some(t.room + rng.normal(0.7) as f32)).unwrap().0;
            for _ in 0..50 {
                let sp: Vec<f32> = (0..6).map(|_| rng.uniform(0.35, 0.85) as f32).collect();
                let want = t.temps(w[0], w[1], &sp);
                for (sum, th) in sums.iter_mut().zip([&old, &new]) {
                    let got = th.temps(w[0], w[1], &sp);
                    *sum += ((got.0 - want.0).abs() + (got.1 - want.1).abs()) / 2000.0;
                }
            }
        }
        println!("average error at full load: settle and fit {:.2} C, one timeline {:.2} C", sums[0], sums[1]);
        assert!(sums[1] < 1.0 && sums[0] > 1.3 * sums[1], "{sums:?}");
        assert!(Thermal::fit_line(&[vec![]], &roles, None).is_err());
    }

    #[test]
    fn a_correction_is_exact_where_measured_and_small_at_idle() {
        let mut t = truth(&mut Rng(3));
        let sp = [0.5f32; 6];
        let (was, idle) = (t.temps(100.0, 115.0, &sp), t.temps(40.0, 15.0, &sp));
        t.correct([100.0, 115.0], [2.0, -1.5]);
        let (now, now_idle) = (t.temps(100.0, 115.0, &sp), t.temps(40.0, 15.0, &sp));
        assert!((now.0 - was.0 - 2.0).abs() < 0.01 && (now.1 - was.1 + 1.5).abs() < 0.01);
        assert!((now_idle.0 - idle.0 - 0.8).abs() < 0.01 && (now_idle.1 - idle.1).abs() < 0.3);
        t.correct([100.0, 115.0], [-500.0, -500.0]);
        assert!(t.a_cpu > 0.0 && t.a_gpu > 0.0);
    }

    #[test]
    fn settle_recovers_tinf_from_noisy_runs() {
        let mut rng = Rng(7);
        let mut runs = Vec::new();
        for i in 0..8 {
            let tinf = 60.0 + 3.0 * f64::from(i);
            let mut run = Vec::new();
            for t in 1..=60 {
                let t = f64::from(t);
                let y = tinf - (10.0 + f64::from(i)) * (-t / 40.0).exp() + rng.normal(0.3);
                run.push([t as f32, y as f32]);
            }
            runs.push(run);
        }
        // A run that hardly changes: A is about 0 and its Tinf is its level.
        runs.push((1..=60).map(|t| [t as f32, 40.0 + rng.normal(0.1) as f32]).collect());
        let (tau, tinf) = settle(&runs).unwrap();
        println!("settle: tau {tau:.1} s, Tinf {tinf:?}");
        assert!((tau - 40.0).abs() < 5.0);
        for (i, t) in tinf.iter().take(8).enumerate() {
            assert!((t - (60.0 + 3.0 * i as f32)).abs() < 0.5, "run {i}: {t}");
        }
        assert!((tinf[8] - 40.0).abs() < 0.5);
        assert!(settle(&[vec![[1.0, 40.0]; 4]]).is_err());
    }

    #[test]
    fn settle_does_not_dream_up_temperatures() {
        // CPU of the dev PC in two cooling runs, every 4 s from second 12. The load was constant.
        let runs: Vec<Vec<[f32; 2]>> = [
            [76, 76, 76, 75, 75, 75, 74, 73, 73, 73, 73, 72, 72, 74, 74, 74],
            [74, 75, 75, 74, 74, 74, 75, 75, 75, 75, 78, 78, 78, 79, 79, 79],
        ]
        .iter()
        .map(|r| r.iter().enumerate().map(|(i, &t)| [12.0 + 4.0 * i as f32, t as f32]).collect())
        .collect();
        let (_, tinf) = settle(&runs).unwrap();
        assert!((70.0..75.0).contains(&tinf[0]) && (76.0..82.0).contains(&tinf[1]), "{tinf:?}");
    }

    #[test]
    fn map_round_trip() {
        let f = fan(Role::Case, vec![[0.0, 380.0], [20.0, 380.0], [60.0, 1500.0], [100.0, 2400.0]], 16.0);
        assert_eq!(f.max_rpm(), 2400.0);
        assert_eq!(f.rpm(10.0), 0.0);
        assert_eq!(f.rpm(20.0), 380.0);
        assert!((f.rpm(40.0) - 940.0).abs() < 1e-3);
        assert_eq!(f.percent(0.0), 0.0);
        // 380 RPM is reached at 0%, but never below the stop percent.
        assert_eq!(f.percent(380.0), 16.0);
        assert_eq!(f.percent(9999.0), 100.0);
        for p in [30.0, 50.0, 90.0] {
            assert!((f.percent(f.rpm(p)) - p).abs() < 1e-3, "percent {p}");
        }
        for r in [500.0, 1000.0, 2000.0] {
            assert!((f.rpm(f.percent(r)) - r).abs() < 1e-2, "rpm {r}");
        }
        assert_eq!(f.db(0.0), None);
        assert!((f.db(1000.0).unwrap() - 30.0).abs() < 1e-3);
    }

    #[test]
    fn noise_fit_recovers_a_and_k() {
        let pts: Vec<[f32; 2]> = (0..8)
            .map(|i| {
                let r = 800.0 + 200.0 * i as f32;
                [r, 38.0 + 48.0 * r.log10()]
            })
            .collect();
        let n = NoiseLaw::fit(&pts).unwrap();
        assert!((n.k - 48.0).abs() < 0.5, "k {}", n.k);
        assert!((n.a - 38.0).abs() < 0.5, "a {}", n.a);
        // One speed gives no slope, so k is 50.
        let one = NoiseLaw::fit(&[[1000.0, 40.0], [1000.0, 40.5]]).unwrap();
        assert_eq!(one.k, 50.0);
        assert_eq!(NoiseLaw::fit(&[]), None);
    }

    #[test]
    fn cost_rises_with_rpm_and_penalises_tones_and_beats() {
        let m1 = model(vec![fan(Role::Case, vec![[0.0, 0.0], [100.0, 2000.0]], 0.0)]);
        assert!(cost(&m1, &[0.0]) < cost(&m1, &[800.0]));
        assert!(cost(&m1, &[800.0]) < cost(&m1, &[1600.0]));

        // Tone: 10 dB at 1500 RPM, so 2.5 dB at 750 RPM (linear from 0 at 500), weighted by 0.5.
        let mut tonal = m1.clone();
        tonal.fans[0].tones = vec![[500.0, 0.0], [1500.0, 10.0]];
        let penalty = cost(&tonal, &[750.0]) - cost(&m1, &[750.0]);
        assert!((penalty - 1.25).abs() < 1e-3, "tone penalty {penalty}");

        // Beat: two case fans, 7 blades, 1000 and 1017 RPM: 1.98 Hz apart and level. Penalty 2 dB.
        let pair = |blades| {
            let mut f = fan(Role::Case, vec![[0.0, 0.0], [100.0, 2000.0]], 0.0);
            f.blades = blades;
            model(vec![f.clone(), f])
        };
        let (with, without) = (pair(Some(7)), pair(None));
        let beat = cost(&with, &[1000.0, 1017.0]) - cost(&without, &[1000.0, 1017.0]);
        assert!((beat - 2.0).abs() < 1e-3, "beat penalty {beat}");
        // Same pair 1500 RPM apart in frequency: outside 0.5-10 Hz, no penalty.
        let far = cost(&with, &[1000.0, 1500.0]) - cost(&without, &[1000.0, 1500.0]);
        assert!(far.abs() < 1e-3, "far pair penalty {far}");
    }

    #[test]
    fn stopped_fans_and_bad_input() {
        let t = truth(&mut Rng(3));
        let (c, g) = t.temps(75.0, 105.0, &[0.0; 6]);
        assert!(c.is_finite() && g.is_finite());

        let run = Run { p_cpu: 75.0, p_gpu: 105.0, speeds: vec![0.5; 6], cpu: 60.0, gpu: 60.0 };
        let no_cpu = [Role::Case, Role::Case, Role::Case, Role::Case, Role::Case, Role::Gpu];
        assert!(Thermal::fit(std::slice::from_ref(&run), &no_cpu, 1.0).is_err());
        assert!(Thermal::fit(&[], &[Role::Cpu, Role::Gpu], 1.0).is_err());
        let bad = Run { cpu: f32::NAN, ..run };
        assert!(Thermal::fit(&[bad], &[Role::Cpu, Role::Gpu], 1.0).is_err());
    }

    #[test]
    fn model_round_trips_through_toml() {
        let mut f = fan(Role::Case, vec![[0.0, 0.0], [100.0, 2000.0]], 16.0);
        f.blades = Some(7);
        f.tones = vec![[500.0, 0.0], [1500.0, 10.0]];
        let m = model(vec![f]);
        let text = toml::to_string(&m).unwrap();
        let back: Model = toml::from_str(&text).unwrap();
        assert_eq!(back, m);
    }
}
