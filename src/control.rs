//! The 1 Hz control loop and every safety limit (docs/PLAN.md sections 5.8 and 7).
#![allow(dead_code)] // until the app uses it

use crate::{
    config::Config,
    hw::{Hw, Snapshot},
    model::Model,
};
use std::collections::BTreeMap;

pub struct Control {}

/// What one tick saw and did, for the window.
#[derive(Clone, Debug, Default)]
pub struct Status {
    pub snapshot: Snapshot,
    /// Percent asked for by fan id. A fan under firmware control is missing.
    pub target: BTreeMap<String, f32>,
    /// Current problems in plain words, empty when all is well. A problem stays listed as long as it lasts.
    pub alerts: Vec<String>,
}

impl Control {
    /// Runs the active profile of `cfg`, which was already checked by `Config::load`.
    /// Without a model the percent-based slew limits apply and there are no avoid bands.
    pub fn new(_cfg: &Config, _model: Option<&Model>) -> Self {
        todo!()
    }

    /// New settings, for example another profile. Fans move there at the normal rate, without a jump.
    /// Also forgets that another program took a fan, so the user can retry.
    pub fn configure(&mut self, _cfg: &Config, _model: Option<&Model>) {
        todo!()
    }

    /// Reads the sensors, decides, writes what changed, and calls `beat`. Call it every second.
    /// `dt` is the time since the last call in seconds. Never panics and never blocks on purpose.
    pub fn tick(&mut self, _hw: &mut dyn Hw, _dt: f32) -> Status {
        todo!()
    }

    /// Gives every fan back to the firmware: before sleep, or when the user pauses rpm. The next `tick`
    /// starts afresh: it needs 3 valid readings before it writes again.
    pub fn release(&mut self, _hw: &mut dyn Hw) -> Result<(), String> {
        todo!()
    }
}
