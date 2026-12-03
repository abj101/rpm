//! Steady heat for the cooling runs (docs/PLAN.md section 5.4). It must never outlive its supervisor.
#![allow(dead_code)] // until calibration uses it

use crate::hw::Res;

/// Dropping it stops all load.
pub struct Load {}

impl Load {
    /// `cpu_threads` 0 means no CPU load. Starts with one second on the clock, see `extend`.
    pub fn start(_cpu_threads: usize, _gpu: bool) -> Res<Self> {
        todo!()
    }
    /// Allows one more second from now. Call it only right after the temperature limits were checked.
    /// Every load thread stops by itself when the deadline passes.
    /// An error means the load is no longer running as asked, for example after a graphics driver reset.
    pub fn extend(&self) -> Res<()> {
        todo!()
    }
}
