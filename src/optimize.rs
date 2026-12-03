//! From the calibrated model to quiet fan curves (docs/PLAN.md section 5.7). Pure computation.
#![allow(dead_code)] // until calibration uses it

use crate::{
    config::{Drive, Profile},
    model::Model,
};
use std::collections::BTreeMap;

/// Idle and full heat, in the units that the cooling runs used.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Heat {
    pub cpu: [f32; 2],
    pub gpu: [f32; 2],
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
    /// CPU-only, GPU-only and combined loads from idle to full.
    pub points: Vec<Point>,
}

/// Quietest curves that keep the temperature budget of `p`. Only `cpu_ceiling`, `gpu_ceiling`, `gamma`,
/// `stop_case` and `stop_gpu` of the profile are used.
pub fn solve(_m: &Model, _p: &Profile, _heat: Heat) -> Result<Solution, String> {
    todo!()
}

/// What the curves do at a steady heat: settled CPU and GPU temperature and percent per fan, found by
/// iterating model and curves until they agree. `None` if they never settle, which means that the fans would hunt.
pub fn settle(_m: &Model, _drives: &BTreeMap<String, Drive>, _p_cpu: f32, _p_gpu: f32) -> Option<(f32, f32, Vec<f32>)> {
    todo!()
}
