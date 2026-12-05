//! Hardware contract shared by the real PC and the simulator.

pub mod adl;
mod amd;
pub mod ec;
pub mod igcl;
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

/// Fans of graphics cards: NVIDIA (`nvml0/0`), AMD (`adl0/0`) and Intel (`igcl0/0`).
pub fn is_gpu(id: &str) -> bool {
    ["nvml", "adl", "igcl"].iter().any(|p| id.starts_with(p))
}

/// Temperatures of graphics cards are `gpu0`, `gpu1`... in the order NVIDIA, AMD, Intel. `gpu0` is the one rpm models.
pub const GPU: &str = "gpu0";

/// The id for the next card's temperature in `s`.
fn next_gpu(s: &Snapshot) -> String {
    format!("gpu{}", s.temps.iter().filter(|t| t.id.starts_with("gpu")).count())
}

/// The CPU header of each motherboard chip. Nuvoton names its channel 1 CPUFAN.
pub const CPU_FANS: [&str; 3] = ["ite/0", "nct/1", "ec/0"];

/// A value Windows copied from the SMBIOS tables, such as "BaseBoardProduct".
fn bios(name: &str) -> Option<String> {
    use windows::{
        Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW},
        core::HSTRING,
    };
    let mut buf = [0u16; 256];
    let mut size = size_of_val(&buf) as u32;
    let key = HSTRING::from(r"HARDWARE\DESCRIPTION\System\BIOS");
    let value = HSTRING::from(name);
    let ok = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, &key, &value, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr().cast()), Some(&mut size))
    };
    ok.is_ok().then(|| String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1)]))
}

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
            "gpu0" => self.gpu_limit.unwrap_or(limits::GPU),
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
    ec: Option<ec::Ec>,
    cpu: Option<Cpu>,
    pub gpu: Option<nvml::Nvml>,
    amd_gpu: Option<adl::Adl>,
    intel_gpu: Option<igcl::Igcl>,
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
        // One fan chip per board: the first that answers.
        let (mut ite, mut nct, mut ec) = (None, None, None);
        match ite::Ite::open() {
            Ok(i) => ite = Some(i),
            Err(a) => match nct::Nct::open() {
                Ok(n) => nct = Some(n),
                Err(b) => match ec::Ec::open() {
                    Ok(e) => ec = Some(e),
                    Err(c) => keep("Motherboard", format!("{a}; {b}; {c}")),
                },
            },
        }
        let cpu = match amd::Cpu::open() {
            Ok(c) => Some(Cpu::Amd(c)),
            Err(amd) => intel::Cpu::open().map(Cpu::Intel).map_err(|e| keep("CPU", format!("{amd}; {e}"))).ok(),
        };
        // A missing vendor is normal; only a PC where no card answers is reported.
        let (gpu, amd_gpu, intel_gpu) = (nvml::Nvml::open(), adl::Adl::open(), igcl::Igcl::open());
        if let (Err(n), Err(a), Err(i)) = (&gpu, &amd_gpu, &intel_gpu) {
            keep("GPU", format!("{n}; {a}; {i}"));
        }
        let (gpu, amd_gpu, intel_gpu) = (gpu.ok(), amd_gpu.ok(), intel_gpu.ok());
        Self { ite, nct, ec, cpu, gpu, amd_gpu, intel_gpu, dog: None, taken: BTreeMap::new(), note: None, stale: false, problems }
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

    fn msi(&self) -> Res<&ec::Ec> {
        self.ec.as_ref().ok_or_else(|| "no access to the motherboard fans".into())
    }

    fn nuvoton(&self) -> Res<&nct::Nct> {
        self.nct.as_ref().ok_or_else(|| "no access to the motherboard fans".into())
    }

    fn card(&self) -> Res<&nvml::Nvml> {
        self.gpu.as_ref().ok_or_else(|| "no access to the GPU fans".into())
    }

    fn amd_card(&self) -> Res<&adl::Adl> {
        self.amd_gpu.as_ref().ok_or_else(|| "no access to the AMD GPU fans".into())
    }

    fn intel_card(&self) -> Res<&igcl::Igcl> {
        self.intel_gpu.as_ref().ok_or_else(|| "no access to the Intel GPU fans".into())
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
            Dev::Ec(ch) => Taken::Ec(self.msi()?.save(ch)?),
            Dev::Gpu(gpu, fan) => {
                self.card()?.range(gpu)?;
                Taken::Gpu { gpu, fan }
            }
            Dev::Amd(gpu) => {
                self.amd_card()?;
                Taken::Amd { gpu }
            }
            Dev::Intel(gpu, fan) => {
                self.intel_card()?;
                Taken::Intel { gpu, fan }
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
        // This order numbers the card temperatures: see `GPU`.
        if let Some(g) = &self.gpu {
            g.read(&mut s);
        }
        if let Some(g) = &self.amd_gpu {
            g.read(&mut s);
        }
        if let Some(g) = &self.intel_gpu {
            g.read(&mut s);
        }
        if let Some(i) = &self.ite {
            i.read(&mut s);
        }
        if let Some(n) = &self.nct {
            n.read(&mut s);
        }
        if let Some(e) = &self.ec {
            e.read(&mut s);
        }
        s
    }

    fn set(&mut self, fan: &str, percent: f32) -> Res<()> {
        self.take(fan)?;
        match parse(fan).unwrap() {
            Dev::Board(ch) => self.board()?.set(ch, percent),
            Dev::Nct(ch) => self.nuvoton()?.set(ch, percent),
            Dev::Ec(ch) => self.msi()?.set(ch, percent),
            Dev::Gpu(gpu, fan) => self.card()?.set(gpu, fan, percent),
            Dev::Amd(gpu) => self.amd_card()?.set(gpu, percent),
            Dev::Intel(gpu, fan) => self.intel_card()?.set(gpu, fan, percent),
        }
    }

    fn release(&mut self, fan: &str) -> Res<()> {
        match self.taken.get(fan) {
            None => return Ok(()),
            Some(Taken::Board(s)) => self.board()?.restore(s)?,
            Some(Taken::Nct(s)) => self.nuvoton()?.restore(s)?,
            Some(Taken::Ec(s)) => self.msi()?.restore(s)?,
            Some(Taken::Gpu { gpu, fan }) => self.card()?.auto(*gpu, *fan)?,
            Some(Taken::Amd { gpu }) => self.amd_card()?.auto(*gpu)?,
            Some(Taken::Intel { gpu, fan }) => self.intel_card()?.auto(*gpu, *fan)?,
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
    Ec(usize),
    Gpu(usize, u32),
    Amd(usize),
    Intel(usize, u32),
}

/// Fans in the note that nobody gave back yet.
fn held(note: &str, still: impl Fn(&str) -> bool) -> Vec<Taken> {
    note.lines().filter_map(Taken::parse).filter(|t| still(&t.fan())).collect()
}

/// Fan ids as made by `ite`, `nct`, `nvml`, `adl` and `igcl`.
fn parse(fan: &str) -> Option<Dev> {
    let (dev, n) = fan.split_once('/')?;
    if let Some(gpu) = dev.strip_prefix("adl") {
        return (n == "0").then_some(Dev::Amd(gpu.parse().ok()?));
    }
    if let Some(gpu) = dev.strip_prefix("igcl") {
        return Some(Dev::Intel(gpu.parse().ok()?, n.parse().ok()?));
    }
    match dev.strip_prefix("nvml") {
        Some(gpu) => Some(Dev::Gpu(gpu.parse().ok()?, n.parse().ok()?)),
        None if dev == "ite" => Some(Dev::Board(n.parse().ok().filter(|&c| c < 6)?)),
        None if dev == "nct" => Some(Dev::Nct(n.parse().ok().filter(|&c| c < 7)?)),
        None if dev == "ec" => Some(Dev::Ec(n.parse().ok().filter(|&c| c < 8)?)),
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
amd 0
intel 0 1
ec 0 77
junk
";
        let got = held(note, |id| id != "nvml0/0");
        assert_eq!(got.iter().map(Taken::fan).collect::<Vec<_>>(), ["ite/3", "nvml0/1", "nct/1", "adl0/0", "igcl0/1", "ec/0"]);
        assert!(held(note, |_| false).is_empty());
    }

    #[test]
    fn parses_fan_ids() {
        assert_eq!(parse("ite/3"), Some(Dev::Board(3)));
        assert_eq!(parse("nvml0/1"), Some(Dev::Gpu(0, 1)));
        assert_eq!(parse("nct/6"), Some(Dev::Nct(6)));
        assert_eq!(parse("adl1/0"), Some(Dev::Amd(1)));
        assert_eq!(parse("igcl0/2"), Some(Dev::Intel(0, 2)));
        assert_eq!(parse("adl0/1"), None);
        assert_eq!(parse("ec/7"), Some(Dev::Ec(7)));
        assert_eq!(parse("ec/8"), None);
        for bad in ["ite/6", "ite/temp4", "nct/7", "nct/temp0", "nvml/0", "cpu", ""] {
            assert_eq!(parse(bad), None);
        }
    }
}

#[cfg(test)]
#[test]
fn reads_the_board_name() {
    println!("{:?} {:?}", bios("BaseBoardManufacturer"), bios("BaseBoardProduct"));
    assert!(bios("BaseBoardProduct").is_some_and(|p| !p.is_empty()));
}
