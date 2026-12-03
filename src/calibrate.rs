//! One-click calibration: what to do in which order (docs/PLAN.md section 5.4).
#![allow(dead_code)] // until the window has its Calibrate button

use crate::{
    config::Config,
    hw::{Hw, Res, sim::Sim},
    model::Model,
};

/// The PC as calibration sees it. Nothing here may block for more than about 0.5 s, because the fans need
/// a `beat` every second and the limits need checking all the time, also while recording.
pub trait Rig {
    fn hw(&mut self) -> &mut dyn Hw;
    /// Lets this much time pass, at most 0.5 s.
    fn wait(&mut self, seconds: f32);
    /// Starts recording. Fails at once if there is no usable microphone.
    fn listen(&mut self, seconds: f32) -> Res<()>;
    /// The recording, once it is complete. `None` while it is still running.
    fn heard(&mut self) -> Option<Res<Vec<f32>>>;
    /// Starts a load of this share of all CPU threads (0-1), with or without the GPU, or changes it. `(0.0, false)`
    /// stops all load before it returns. Starting may take some seconds; the watts in `Snapshot` show the real heat.
    fn load(&mut self, cpu: f32, gpu: bool) -> Res<()>;
    /// Allows the load one more second. Call only right after the limits were checked.
    fn extend(&mut self) -> Res<()>;
}

/// For the progress panel, about twice a second.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// 1-5, as in the table of section 5.4, and what is happening in plain words.
    pub step: u8,
    pub text: String,
    /// 0-1 over the whole run.
    pub done: f32,
    pub seconds_left: f32,
    /// dB above the room, from the last recording.
    pub level: Option<f32>,
}

/// What one fan does, for the report. Both at the Balanced speeds for full load.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub name: String,
    /// dB above the room if it ran alone. `None`: inaudible here (less than 3 dB), or the mic was not usable.
    pub noise: Option<f32>,
    /// How many degrees hotter the CPU and GPU would get with this fan at its lowest allowed speed.
    pub cooling: [f32; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub model: Model,
    /// The given config with `fans` measured and the drives of every profile replaced. Passes `Config::check`.
    pub config: Config,
    pub rows: Vec<Row>,
    /// Predicted and measured `[cpu, gpu]` in the final check.
    pub check: [[f32; 2]; 2],
    /// Things the user should know, one sentence each: hum, throbbing, resonance, unusable mic, odd fans.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stop {
    /// `progress` returned false.
    User,
    /// Why it gave up, for the user.
    Failed(String),
}

/// Runs the whole sequence, about 14 minutes. `progress` returns false to stop. Whatever happens, also on a panic,
/// the load is off and every fan is back with the firmware when this returns.
pub fn run(rig: &mut dyn Rig, cfg: &Config, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report, Stop> {
    let _ = (rig, cfg, progress);
    todo!()
}

/// The simulated PC. Runs as fast as it can compute; `real_time` makes `wait` sleep as well.
pub struct SimRig<'a> {
    pub sim: &'a mut Sim,
    pub real_time: bool,
}

/// The real PC: `audio::Capture` on a thread of its own, `load::Load` started on a helper thread.
pub struct LiveRig<'a> {
    hw: &'a mut dyn Hw,
}

impl<'a> LiveRig<'a> {
    /// `mic` is an `audio::Mic::id`. `None` means calibrate without sound.
    pub fn new(hw: &'a mut dyn Hw, mic: Option<String>) -> Self {
        let _ = mic;
        Self { hw }
    }
}
