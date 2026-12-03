//! Simulated PC for tests and `--sim`. It never touches real hardware.
#![allow(dead_code)] // until the control loop and calibration use it

use super::{Hw, Res, Snapshot};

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

pub struct Sim {}

impl Sim {
    /// The dev PC of PLAN.md section 2, idle, at thermal equilibrium. `seed` varies the hidden truth a little.
    pub fn new(_seed: u64) -> Self {
        todo!()
    }
    /// Heat in watts. Idle is about 30 and 10, the calibration load 75 and 105.
    pub fn load(&mut self, _cpu_watts: f32, _gpu_watts: f32) {
        todo!()
    }
    /// Moves simulated time on. Nothing else does.
    pub fn advance(&mut self, _seconds: f32) {
        todo!()
    }
    pub fn fault(&mut self, _f: Fault) {
        todo!()
    }
    pub fn clear_faults(&mut self) {
        todo!()
    }
    /// What a mic at the seat would hear now: 48 kHz mono. Also advances time by `seconds`.
    pub fn record(&mut self, _seconds: f32) -> Vec<f32> {
        todo!()
    }
    /// The true CPU and GPU temperature after infinite time at these RPMs (order of `Snapshot::fans`), to check fits.
    pub fn truth(&self, _cpu_watts: f32, _gpu_watts: f32, _rpm: &[f32]) -> (f32, f32) {
        todo!()
    }
}

impl Hw for Sim {
    fn read(&mut self) -> Snapshot {
        todo!()
    }
    fn set(&mut self, _fan: &str, _percent: f32) -> Res<()> {
        todo!()
    }
    fn release(&mut self, _fan: &str) -> Res<()> {
        todo!()
    }
    fn beat(&mut self) -> Res<()> {
        todo!()
    }
}
