//! Fan maps, noise law and cooling model, and how to fit them (docs/PLAN.md sections 5.3 and 5.5).
#![allow(dead_code)] // until the optimiser and calibration use it

use crate::config::Role;
use serde::{Deserialize, Serialize};

/// Everything calibration learns. Stored next to the config.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    /// Level of the room alone, in the same dB as the fans.
    pub room_db: f32,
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

impl FanModel {
    pub fn max_rpm(&self) -> f32 {
        todo!()
    }
    /// Linear between map points, 0 below `stop`.
    pub fn rpm(&self, _percent: f32) -> f32 {
        todo!()
    }
    /// The inverse. 0 for 0 RPM, never below `stop` otherwise.
    pub fn percent(&self, _rpm: f32) -> f32 {
        todo!()
    }
    /// dB at this RPM; `None` when stopped.
    pub fn db(&self, _rpm: f32) -> Option<f32> {
        todo!()
    }
}

impl NoiseLaw {
    /// `[rpm, dB]` of points clearly above the room. With fewer than two distinct speeds `k` is 50; `k` is
    /// always kept within 30-70, pulled gently towards 50. `None` without any point.
    pub fn fit(_points: &[[f32; 2]]) -> Option<Self> {
        todo!()
    }
}

impl Thermal {
    /// Settled CPU and GPU temperature. A stopped GPU fan counts as 10% of its maximum, never as a division by zero.
    pub fn temps(&self, _p_cpu: f32, _p_gpu: f32, _speeds: &[f32]) -> (f32, f32) {
        todo!()
    }
    /// Regularised least squares on the logarithms of the parameters. `sigma` is the expected error of a settled
    /// temperature in °C. Priors are those of docs/research/calibration_sim.py. Returns the RMS error too.
    pub fn fit(_runs: &[Run], _roles: &[Role], _sigma: f32) -> Result<(Self, f32), String> {
        todo!()
    }
}

/// Settled temperature of each run from its `[seconds, celsius]` samples: `T(t) = Tinf - A * exp(-t / tau)`,
/// one `tau` (5-300 s) shared by all runs. Returns `tau` and one `Tinf` per run.
pub fn settle(_runs: &[Vec<[f32; 2]>]) -> Result<(f32, Vec<f32>), String> {
    todo!()
}

/// The cost J of section 5.3 in dB for these RPMs, in the order of `m.fans`.
/// Beat penalty: 1 for two same-role fans with known, equal blade counts whose blade-pass
/// frequencies differ by 0.5-10 Hz and whose levels are within 6 dB, else 0.
pub fn cost(_m: &Model, _rpm: &[f32]) -> f32 {
    todo!()
}
