//! How hot this CPU and graphics card may get, from the makers' figures in `limits.toml`.

use crate::{config::Config, hw::Snapshot};
use serde::Deserialize;

/// Highest temperatures rpm allows on any chip. At these all fans go to 100% and a calibration stops.
/// The ceilings in `Config::default` are made for a PC with exactly these.
pub const CPU: f32 = 90.0;
pub const GPU: f32 = 83.0;
pub const VRM: f32 = 100.0;

/// rpm's limit stays this far below the maker's maximum, where the chip itself starts to slow down.
const MARGIN: f32 = 5.0;
/// No ceiling is closer to rpm's limit than this, so nothing runs for hours near the maximum. With `MARGIN` that is
/// 10 °C below the maker's maximum, where chips age about half as fast. The search in `optimize` goes lower where it can.
const LIFE_MARGIN: f32 = 5.0;
/// For models that are not in the table: the lowest maximum of the current Ryzens, and a common one for GeForce.
const UNKNOWN_CPU: f32 = 89.0;
const UNKNOWN_GPU: f32 = 88.0;

#[derive(Deserialize)]
struct Table {
    cpu: Vec<Row>,
    gpu: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    max: f32,
    models: Vec<String>,
}

fn table() -> Table {
    toml::from_str(include_str!("limits.toml")).expect("limits.toml is checked by a test")
}

/// The maximum of the longest model that is in `name` as whole words.
fn find(rows: &[Row], name: &str) -> Option<f32> {
    let name = format!(" {} ", name.to_uppercase());
    let models = rows.iter().flat_map(|r| r.models.iter().map(|m| (m, r.max)));
    models.filter(|(m, _)| name.contains(&format!(" {} ", m.to_uppercase()))).max_by_key(|(m, _)| m.len()).map(|m| m.1)
}

/// rpm's limit for the CPU with this name. `own` is the maximum that the CPU reports for itself (Intel's TjMax).
pub fn cpu(name: &str, own: Option<f32>) -> f32 {
    let own = own.filter(|t| (70.0..=115.0).contains(t));
    (find(&table().cpu, name).or(own).unwrap_or(UNKNOWN_CPU) - MARGIN).min(CPU)
}

/// rpm's limit for the card with this name. `own` is the highest temperature that the card reports for itself.
pub fn gpu(name: &str, own: Option<f32>) -> f32 {
    let own = own.filter(|t| (70.0..=125.0).contains(t)).unwrap_or(GPU);
    (find(&table().gpu, name).unwrap_or(UNKNOWN_GPU) - MARGIN).min(GPU).min(own)
}

/// Moves the ceilings of the built-in profiles down by as much as the limits of this PC are below the usual ones.
/// A ceiling that the user changed stays, unless it is too close to the limit. Returns whether anything changed.
// ponytail: the config does not say which chip it was made for, so ceilings never go back up after an upgrade.
pub fn fit(cfg: &mut Config, s: &Snapshot) -> bool {
    let before = cfg.clone();
    let (cpu, gpu) = (s.limit("cpu"), s.limit("nvml0"));
    let built_in = Config::default().profiles;
    for p in &mut cfg.profiles {
        if let Some(d) = built_in.iter().find(|d| d.name == p.name) {
            if p.cpu_ceiling == d.cpu_ceiling {
                p.cpu_ceiling += cpu - CPU;
            }
            if p.gpu_ceiling == d.gpu_ceiling {
                p.gpu_ceiling += gpu - GPU;
            }
        }
        p.cpu_ceiling = p.cpu_ceiling.min(cpu - LIFE_MARGIN).max(50.0);
        p.gpu_ceiling = p.gpu_ceiling.min(gpu - LIFE_MARGIN).max(50.0);
    }
    *cfg != before
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_right_model() {
        for (name, limit) in [
            ("AMD Ryzen 5 7600 6-Core Processor", 90.0),
            ("AMD Ryzen 7 7800X3D 8-Core Processor", 84.0),
            ("AMD Ryzen 7 5800X 8-Core Processor", 85.0),
            ("AMD Ryzen 5 5600X 6-Core Processor", 90.0),
            ("AMD Ryzen 7 8700G w/ Radeon 780M Graphics", 90.0),
            ("AMD Ryzen 5 1234 6-Core Processor", 84.0),
            ("", 84.0),
        ] {
            assert_eq!(cpu(name, None), limit, "{name}");
        }
        for (own, limit) in [(Some(100.0), 90.0), (Some(85.0), 80.0), (Some(0.0), 84.0)] {
            assert_eq!(cpu("13th Gen Intel(R) Core(TM) i5-13400F", own), limit);
        }
        for (name, own, limit) in [
            ("NVIDIA GeForce RTX 4060", Some(83.0), 83.0),
            ("NVIDIA GeForce RTX 5070", None, 80.0),
            ("NVIDIA GeForce RTX 5070 Ti", None, 83.0),
            ("NVIDIA GeForce RTX 5060 Ti", None, 82.0),
            ("NVIDIA GeForce RTX 2080 SUPER", None, 83.0),
            ("NVIDIA GeForce GTX 1080", Some(79.0), 79.0),
            ("NVIDIA GeForce GTX 1080", Some(0.0), 83.0),
        ] {
            assert_eq!(gpu(name, own), limit, "{name}");
        }
        // No model twice, and nothing that the cautious values would be wrong for by a lot.
        let t = table();
        for rows in [&t.cpu, &t.gpu] {
            let mut models: Vec<&String> = rows.iter().flat_map(|r| &r.models).collect();
            let n = models.len();
            models.sort();
            models.dedup();
            assert_eq!(models.len(), n);
            assert!(rows.iter().all(|r| (80.0..=105.0).contains(&r.max)));
        }
    }

    #[test]
    fn ceilings_follow_the_chip_but_not_the_users_own() {
        let mut cfg = Config::default();
        assert!(!fit(&mut cfg, &Snapshot::default()));
        cfg.profiles[2].cpu_ceiling = 65.0; // Gaming
        cfg.profiles[0].cpu_ceiling = 89.0; // Silent
        let x3d = Snapshot { cpu_limit: Some(84.0), gpu_limit: Some(80.0), ..Snapshot::default() };
        assert!(fit(&mut cfg, &x3d));
        let got: Vec<_> = cfg.profiles.iter().map(|p| (p.cpu_ceiling, p.gpu_ceiling)).collect();
        assert_eq!(got, [(79.0, 75.0), (74.0, 69.0), (65.0, 65.0), (64.0, 57.0)]);
        cfg.check().unwrap();
        assert!(!fit(&mut cfg, &x3d), "the second calibration must not lower them again");
    }
}
