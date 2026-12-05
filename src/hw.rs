//! Hardware contract shared by the real PC and the simulator.

mod amd;
mod intel;
pub mod ite;
pub mod nct;
pub mod nvml;
mod pawnio;
pub mod sim;

use crate::{
    limits, shell,
    watchdog::{self, Taken, Watchdog},
};
use std::{
    collections::BTreeMap,
    fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
};

pub type Res<T> = Result<T, String>;

/// The CPU header of each motherboard chip. Nuvoton names its channel 1 CPUFAN.
pub const CPU_FANS: [&str; 2] = ["ite/0", "nct/1"];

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
    /// Limits of this CPU and of the first graphics card, from `limits`. `None` if the model is unknown.
    pub cpu_limit: Option<f32>,
    pub gpu_limit: Option<f32>,
}

impl Snapshot {
    /// The highest temperature rpm allows on this sensor.
    pub fn limit(&self, id: &str) -> f32 {
        match id {
            "cpu" => self.cpu_limit.unwrap_or(limits::CPU),
            "nvml0" => self.gpu_limit.unwrap_or(limits::GPU),
            _ => limits::VRM,
        }
    }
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

/// Ryzen through the AMD Family 17h module (Zen 1 to 5), Core through Intel's MSRs.
enum Cpu {
    Amd(amd::Cpu),
    Intel(intel::Cpu),
}

pub struct Real {
    pub ite: Option<ite::Ite>,
    nct: Option<nct::Nct>,
    cpu: Option<Cpu>,
    pub gpu: Option<nvml::Nvml>,
    dog: Option<Watchdog>,
    taken: BTreeMap<String, Taken>,
    /// Lists `taken` on disk, for `recover`. `None` in tests.
    note: Option<PathBuf>,
    /// The note is from an earlier run and not dealt with yet. Nothing is taken before it is.
    stale: bool,
    /// Why a device is missing, for the user.
    pub problems: Vec<String>,
}

impl Real {
    /// Missing devices are reported in `problems`; the rest still works.
    pub fn open() -> Self {
        let mut problems = Vec::new();
        let mut keep = |what: &str, e: String| problems.push(format!("{what}: {e}"));
        let (ite, nct) = match ite::Ite::open() {
            Ok(i) => (Some(i), None),
            Err(ite) => (None, nct::Nct::open().map_err(|e| keep("Motherboard", format!("{ite}; {e}"))).ok()),
        };
        let cpu = match amd::Cpu::open() {
            Ok(c) => Some(Cpu::Amd(c)),
            Err(amd) => intel::Cpu::open().map(Cpu::Intel).map_err(|e| keep("CPU", format!("{amd}; {e}"))).ok(),
        };
        let gpu = nvml::Nvml::open().map_err(|e| keep("NVIDIA GPU", e)).ok();
        Self { ite, nct, cpu, gpu, dog: None, taken: BTreeMap::new(), note: None, stale: false, problems }
    }

    /// For the app. `note` is a file that says which fans rpm holds and how to give them back.
    /// If rpm and its watchdog were both killed, the fans of that run are given back first.
    pub fn open_with_note(note: PathBuf) -> Self {
        let mut hw = Self { note: Some(note), stale: true, ..Self::open() };
        if let Err(e) = hw.recover() {
            hw.problems.push(e);
        }
        hw
    }

    fn recover(&mut self) -> Res<()> {
        let Some(note) = self.note.clone().filter(|_| self.stale) else { return Ok(()) };
        self.give_back_old(&note).map_err(|e| format!("The fans of the last run are not back yet: {e}"))?;
        self.stale = false;
        Ok(())
    }

    fn give_back_old(&mut self, note: &Path) -> Res<()> {
        let text = match fs::read_to_string(note) {
            Ok(t) => t,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.to_string()),
        };
        // After a reboot the firmware is in charge again, and its settings may have changed since.
        let now = self.read();
        let held = held(&text, |id| now.fans.iter().any(|f| f.id == id && f.mode != Mode::Firmware));
        if !held.is_empty() {
            if let Some(app) = shell::conflict()? {
                return Err(format!("{app} is running; close it first"));
            }
            watchdog::restore(held)?;
        }
        fs::remove_file(note).map_err(|e| e.to_string())
    }

    fn write_note(&self) -> Res<()> {
        let Some(p) = &self.note else { return Ok(()) };
        let write = || -> std::io::Result<()> {
            if self.taken.is_empty() {
                return fs::remove_file(p);
            }
            let text: String = self.taken.values().map(|t| t.to_text() + "\n").collect();
            let mut f = fs::File::create(p)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()
        };
        write().map_err(|e| format!("cannot write {}: {e}", p.display()))
    }

    fn board(&self) -> Res<&ite::Ite> {
        self.ite.as_ref().ok_or_else(|| "no access to the motherboard fans".into())
    }

    fn nuvoton(&self) -> Res<&nct::Nct> {
        self.nct.as_ref().ok_or_else(|| "no access to the motherboard fans".into())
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
        self.recover()?;
        let t = match parse(fan).ok_or_else(|| format!("no fan called {fan}"))? {
            Dev::Board(ch) => Taken::Board(self.board()?.save(ch)?),
            Dev::Nct(ch) => Taken::Nct(self.nuvoton()?.save(ch)?),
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
        if let Err(e) = self.write_note() {
            self.taken.remove(fan);
            return Err(e);
        }
        Ok(t)
    }
}

impl Hw for Real {
    fn read(&mut self) -> Snapshot {
        let mut s = Snapshot::default();
        match &mut self.cpu {
            Some(Cpu::Amd(c)) => c.read(&mut s),
            Some(Cpu::Intel(c)) => c.read(&mut s),
            None => {}
        }
        if let Some(g) = &self.gpu {
            g.read(&mut s);
        }
        if let Some(i) = &self.ite {
            i.read(&mut s);
        }
        if let Some(n) = &self.nct {
            n.read(&mut s);
        }
        s
    }

    fn set(&mut self, fan: &str, percent: f32) -> Res<()> {
        self.take(fan)?;
        match parse(fan).unwrap() {
            Dev::Board(ch) => self.board()?.set(ch, percent),
            Dev::Nct(ch) => self.nuvoton()?.set(ch, percent),
            Dev::Gpu(gpu, fan) => self.card()?.set(gpu, fan, percent),
        }
    }

    fn release(&mut self, fan: &str) -> Res<()> {
        match self.taken.get(fan) {
            None => return Ok(()),
            Some(Taken::Board(s)) => self.board()?.restore(s)?,
            Some(Taken::Nct(s)) => self.nuvoton()?.restore(s)?,
            Some(Taken::Gpu { gpu, fan }) => self.card()?.auto(*gpu, *fan)?,
        }
        self.taken.remove(fan);
        // An old note does no harm: `recover` looks at who is in charge.
        let _ = self.write_note();
        Ok(())
    }

    fn beat(&mut self) -> Res<()> {
        let Some(dog) = &mut self.dog else { return Ok(()) };
        dog.beat().or_else(|e| {
            self.taken.clear();
            // Gives all fans back from here, because the watchdog is dead.
            self.dog.take().unwrap().release()?;
            let _ = self.write_note();
            Err(e)
        })
    }
}

#[derive(Debug, PartialEq)]
enum Dev {
    Board(usize),
    Nct(usize),
    Gpu(usize, u32),
}

/// Fans in the note that nobody gave back yet.
fn held(note: &str, still: impl Fn(&str) -> bool) -> Vec<Taken> {
    note.lines().filter_map(Taken::parse).filter(|t| still(&t.fan())).collect()
}

/// Fan ids as made by `ite`, `nct` and `nvml`.
fn parse(fan: &str) -> Option<Dev> {
    let (dev, n) = fan.split_once('/')?;
    match dev.strip_prefix("nvml") {
        Some(gpu) => Some(Dev::Gpu(gpu.parse().ok()?, n.parse().ok()?)),
        None if dev == "ite" => Some(Dev::Board(n.parse().ok().filter(|&c| c < 6)?)),
        None if dev == "nct" => Some(Dev::Nct(n.parse().ok().filter(|&c| c < 7)?)),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovers_only_fans_that_are_still_held() {
        let note = "board 3 130 80 7
gpu 0 0
gpu 0 1
board 9
nct 1 64 80
nct 1 15 80
junk
";
        let got = held(note, |id| id != "nvml0/0");
        assert_eq!(got.iter().map(Taken::fan).collect::<Vec<_>>(), ["ite/3", "nvml0/1", "nct/1"]);
        assert!(held(note, |_| false).is_empty());
    }

    #[test]
    fn parses_fan_ids() {
        assert_eq!(parse("ite/3"), Some(Dev::Board(3)));
        assert_eq!(parse("nvml0/1"), Some(Dev::Gpu(0, 1)));
        assert_eq!(parse("nct/6"), Some(Dev::Nct(6)));
        for bad in ["ite/6", "ite/temp4", "nct/7", "nct/temp0", "nvml/0", "cpu", ""] {
            assert_eq!(parse(bad), None);
        }
    }
}
