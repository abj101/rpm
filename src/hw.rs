//! Hardware contract shared by the real PC and the simulator.

mod amd;
pub mod ite;
pub mod nvml;
mod pawnio;

pub type Res<T> = Result<T, String>;

/// `None` always means "invalid or unavailable". Never substitute 0.
#[derive(Clone, Debug)]
pub struct Temp {
    pub id: String,
    pub name: String,
    pub celsius: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mode {
    /// Motherboard or graphics firmware is in charge.
    Firmware,
    /// An application set a fixed duty.
    Software,
    Unknown,
}

#[derive(Clone, Debug)]
pub struct Fan {
    pub id: String,
    pub name: String,
    /// `Some(0.0)` is a fan that is really stopped.
    pub rpm: Option<f32>,
    pub mode: Mode,
    /// Percent. Only known in `Mode::Software`.
    pub duty: Option<f32>,
}

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub temps: Vec<Temp>,
    pub fans: Vec<Fan>,
    pub cpu_watts: Option<f32>,
}

/// Read side only. Fan writes join this trait once spikes S2 and S3 pass (docs/PLAN.md section 9).
/// Until then only the hardware tests write, and `watchdog` gives fans back.
pub trait Hw {
    fn read(&mut self) -> Snapshot;
}

pub struct Real {
    pub ite: Option<ite::Ite>,
    cpu: Option<amd::Cpu>,
    pub gpu: Option<nvml::Nvml>,
    /// Why a device is missing, for the user.
    pub problems: Vec<String>,
}

impl Real {
    /// Missing devices are reported in `problems`; the rest still works.
    pub fn open() -> Self {
        let mut problems = Vec::new();
        let mut keep = |what: &str, e: String| problems.push(format!("{what}: {e}"));
        let ite = ite::Ite::open().map_err(|e| keep("Motherboard", e)).ok();
        let cpu = amd::Cpu::open().map_err(|e| keep("CPU", e)).ok();
        let gpu = nvml::Nvml::open().map_err(|e| keep("NVIDIA GPU", e)).ok();
        Self { ite, cpu, gpu, problems }
    }
}

impl Hw for Real {
    fn read(&mut self) -> Snapshot {
        let mut s = Snapshot::default();
        if let Some(c) = &mut self.cpu {
            c.read(&mut s);
        }
        if let Some(g) = &self.gpu {
            g.read(&mut s);
        }
        if let Some(i) = &self.ite {
            i.read(&mut s);
        }
        s
    }
}
