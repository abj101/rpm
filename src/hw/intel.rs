//! Intel Core package temperature and power, read-only. MSRs from the Intel SDM, volume 4.

use super::{Res, Snapshot, Temp, amd::name, pawnio::*};
use crate::limits;
use std::time::Instant;

const TEMPERATURE_TARGET: u64 = 0x1A2;
const PACKAGE_THERM_STATUS: u64 = 0x1B1;
const RAPL_POWER_UNIT: u64 = 0x606;
const PACKAGE_ENERGY: u64 = 0x611;

pub struct Cpu {
    io: Module,
    tjmax: f32,
    /// `None` on CPUs without RAPL.
    joules_per_tick: Option<f64>,
    last: Option<(Instant, u32)>,
    limit: f32,
}

impl Cpu {
    /// Fails on anything but an Intel CPU: the module refuses to load there.
    pub fn open() -> Res<Self> {
        let io = Module::load(include_bytes!("../../modules/IntelMSR.bin"))?;
        let own = msr(&io, TEMPERATURE_TARGET).ok().map(|r| (r >> 16 & 0xFF) as f32).filter(|t| *t > 0.0);
        Ok(Self {
            tjmax: own.unwrap_or(100.0),
            joules_per_tick: msr(&io, RAPL_POWER_UNIT).ok().map(|u| 0.5f64.powi((u >> 8 & 0x1F) as i32)),
            last: None,
            limit: limits::cpu(&name(), own),
            io,
        })
    }

    pub fn read(&mut self, s: &mut Snapshot) {
        let celsius = msr(&self.io, PACKAGE_THERM_STATUS).ok().and_then(|r| package(r, self.tjmax));
        s.temps.push(Temp { id: "cpu".into(), name: "CPU".into(), celsius });
        s.cpu_limit = Some(self.limit);
        let Some(unit) = self.joules_per_tick else { return };
        let now = msr(&self.io, PACKAGE_ENERGY).ok().map(|e| (Instant::now(), e as u32));
        if let (Some((t0, e0)), Some((t1, e1))) = (self.last, now) {
            s.cpu_watts = super::amd::watts(e0, e1, (t1 - t0).as_secs_f64(), unit);
        }
        self.last = now;
    }
}

fn msr(io: &Module, r: u64) -> Res<u64> {
    io.call::<1>("ioctl_read_msr", &[r]).map(|v| v[0])
}

/// Bit 31 marks a valid reading; bits 22:16 are degrees below TjMax.
fn package(raw: u64, tjmax: f32) -> Option<f32> {
    let t = tjmax - (raw >> 16 & 0x7F) as f32;
    (raw & 1 << 31 != 0 && t > 0.0 && t < 125.0).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_package_temperature() {
        assert_eq!(package(1 << 31 | 50 << 16, 100.0), Some(50.0));
        assert_eq!(package(50 << 16, 100.0), None, "not valid");
        assert_eq!(package(1 << 31 | 100 << 16, 100.0), None);
    }
}
