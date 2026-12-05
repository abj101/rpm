// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0.
// If a copy of the MPL was not distributed with this file, You can obtain one at http://mozilla.org/MPL/2.0/.
// Register layout from LibreHardwareMonitor (AMD17CPU.cs).
// Copyright (C) LibreHardwareMonitor and Contributors.
// Partial Copyright (C) Michael Möller <mmoeller@openhardwaremonitor.org> and Contributors.

//! AMD Zen temperature and package power, read-only.

use super::{Res, Snapshot, Temp, pawnio::*};
use crate::limits;
use std::{arch::x86_64::__cpuid, time::Instant};

pub struct Cpu {
    io: Module,
    bus: BusLock,
    joules_per_tick: f64,
    last: Option<(Instant, u32)>,
    limit: f32,
}

impl Cpu {
    pub fn open() -> Res<Self> {
        let io = Module::load(include_bytes!("../../modules/AMDFamily17.bin"))?;
        let unit = msr(&io, 0xC001_0299)?;
        Ok(Self {
            io,
            bus: BusLock::new(PCI)?,
            joules_per_tick: 0.5f64.powi((unit >> 8 & 0x1F) as i32),
            last: None,
            limit: limits::cpu(&name(), None),
        })
    }

    pub fn read(&mut self, s: &mut Snapshot) {
        let raw = self.bus.lock().and_then(|_g| self.io.call::<1>("ioctl_read_smn", &[0x0005_9800]));
        s.temps.push(Temp { id: "cpu".into(), name: "CPU".into(), celsius: raw.ok().and_then(|r| tctl(r[0] as u32)) });
        s.cpu_limit = Some(self.limit);
        let now = msr(&self.io, 0xC001_029B).ok().map(|e| (Instant::now(), e as u32));
        if let (Some((t0, e0)), Some((t1, e1))) = (self.last, now) {
            s.cpu_watts = watts(e0, e1, (t1 - t0).as_secs_f64(), self.joules_per_tick);
        }
        self.last = now;
    }
}

/// For example "AMD Ryzen 5 7600 6-Core Processor". Every x86-64 CPU has these three CPUID leaves.
pub(super) fn name() -> String {
    let regs = (0x8000_0002..=0x8000_0004).map(__cpuid).flat_map(|r| [r.eax, r.ebx, r.ecx, r.edx]);
    let bytes: Vec<u8> = regs.flat_map(u32::to_le_bytes).take_while(|b| *b != 0).collect();
    String::from_utf8_lossy(&bytes).trim().to_string()
}

fn msr(io: &Module, r: u64) -> Res<u64> {
    io.call::<1>("ioctl_read_msr", &[r]).map(|v| v[0])
}

fn tctl(raw: u32) -> Option<f32> {
    let mut t = (raw >> 21) as f32 * 0.125;
    if raw & 0x8_0000 != 0 || raw & 0x3_0000 == 0x3_0000 {
        t -= 49.0;
    }
    (t > 0.0 && t < 125.0).then_some(t)
}

/// The counter is 32 bits wide and wraps.
pub(super) fn watts(e0: u32, e1: u32, secs: f64, unit: f64) -> Option<f32> {
    let w = e1.wrapping_sub(e0) as f64 * unit / secs;
    (w > 0.0 && w < 1000.0).then_some(w as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `cargo test names_this_cpu -- --nocapture` shows the limit for this PC.
    #[test]
    fn names_this_cpu() {
        println!("{:?}: {} C", name(), limits::cpu(&name(), None));
        assert!(!name().is_empty());
    }

    #[test]
    fn decodes_tctl() {
        assert_eq!(tctl(400 << 21), Some(50.0));
        assert_eq!(tctl(792 << 21 | 0x8_0000), Some(50.0));
        assert_eq!(tctl(792 << 21 | 0x3_0000), Some(50.0));
        assert_eq!(tctl(0), None);
        assert_eq!(tctl(u32::MAX), None);
    }

    #[test]
    fn power_survives_wrap() {
        let unit = 0.5f64.powi(16);
        assert_eq!(watts(u32::MAX - 65535, 65536 * 49, 1.0, unit), Some(50.0));
        assert_eq!(watts(5, 5, 1.0, unit), None);
    }
}
