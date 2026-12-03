//! Hardware contract shared by the real PC and the simulator.

mod amd;
pub mod ite;
pub mod nvml;
mod pawnio;
pub mod sim;

use crate::{
    shell,
    watchdog::{Taken, Watchdog},
};
use std::collections::BTreeMap;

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
    /// Of the first graphics card that reports it.
    pub gpu_watts: Option<f32>,
}

/// Call everything from one thread. Fans go back to the firmware when the value is dropped.
#[allow(dead_code)] // the write side waits for the control loop
pub trait Hw {
    fn read(&mut self) -> Snapshot;
    /// Takes the fan from the firmware on the first call. The caller must then call `beat` every second.
    fn set(&mut self, fan: &str, percent: f32) -> Res<()>;
    /// Gives one fan back to the firmware. Fine to call for a fan that was never taken.
    fn release(&mut self, fan: &str) -> Res<()>;
    /// Shows the watchdog that the control loop is alive. After an error every fan is back with the
    /// firmware; a later `set` takes it again.
    fn beat(&mut self) -> Res<()>;
}

pub struct Real {
    pub ite: Option<ite::Ite>,
    cpu: Option<amd::Cpu>,
    pub gpu: Option<nvml::Nvml>,
    dog: Option<Watchdog>,
    taken: BTreeMap<String, Taken>,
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
        Self { ite, cpu, gpu, dog: None, taken: BTreeMap::new(), problems }
    }

    fn board(&self) -> Res<&ite::Ite> {
        self.ite.as_ref().ok_or_else(|| "no access to the motherboard fans".into())
    }

    fn card(&self) -> Res<&nvml::Nvml> {
        self.gpu.as_ref().ok_or_else(|| "no access to the GPU fans".into())
    }

    /// Nothing may be written to a fan before the watchdog knows how to give it back.
    fn take(&mut self, fan: &str) -> Res<Taken> {
        if let Some(t) = self.taken.get(fan) {
            return Ok(t.clone());
        }
        if let Some(app) = shell::conflict()? {
            return Err(format!("{app} is running; close it first"));
        }
        let t = match parse(fan).ok_or_else(|| format!("no fan called {fan}"))? {
            Dev::Board(ch) => Taken::Board(self.board()?.save(ch)?),
            Dev::Gpu(gpu, fan) => {
                self.card()?.range(gpu)?;
                Taken::Gpu { gpu, fan }
            }
        };
        if self.dog.is_none() {
            self.dog = Some(Watchdog::start()?);
        }
        self.dog.as_mut().unwrap().guard(t.clone())?;
        self.taken.insert(fan.into(), t.clone());
        Ok(t)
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

    fn set(&mut self, fan: &str, percent: f32) -> Res<()> {
        self.take(fan)?;
        match parse(fan).unwrap() {
            Dev::Board(ch) => self.board()?.set(ch, percent),
            Dev::Gpu(gpu, fan) => self.card()?.set(gpu, fan, percent),
        }
    }

    fn release(&mut self, fan: &str) -> Res<()> {
        match self.taken.get(fan) {
            None => return Ok(()),
            Some(Taken::Board(s)) => self.board()?.restore(s)?,
            Some(Taken::Gpu { gpu, fan }) => self.card()?.auto(*gpu, *fan)?,
        }
        self.taken.remove(fan);
        Ok(())
    }

    fn beat(&mut self) -> Res<()> {
        let Some(dog) = &mut self.dog else { return Ok(()) };
        dog.beat().or_else(|e| {
            self.taken.clear();
            // Gives all fans back from here, because the watchdog is dead.
            self.dog.take().unwrap().release()?;
            Err(e)
        })
    }
}

#[derive(Debug, PartialEq)]
enum Dev {
    Board(usize),
    Gpu(usize, u32),
}

/// Fan ids as made by `ite` and `nvml`.
fn parse(fan: &str) -> Option<Dev> {
    let (dev, n) = fan.split_once('/')?;
    match dev.strip_prefix("nvml") {
        Some(gpu) => Some(Dev::Gpu(gpu.parse().ok()?, n.parse().ok()?)),
        None if dev == "ite" => Some(Dev::Board(n.parse().ok().filter(|&c| c < 6)?)),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fan_ids() {
        assert_eq!(parse("ite/3"), Some(Dev::Board(3)));
        assert_eq!(parse("nvml0/1"), Some(Dev::Gpu(0, 1)));
        for bad in ["ite/6", "ite/temp4", "nvml/0", "cpu", ""] {
            assert_eq!(parse(bad), None);
        }
    }
}
