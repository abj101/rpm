//! Hardware contract shared by the real PC and the simulator.

pub mod sim;

use crate::{limits, shell};
use std::{
    collections::BTreeSet,
    io::{BufRead, BufReader, ErrorKind, Write},
    os::windows::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

pub type Res<T> = Result<T, String>;

/// Fans of graphics cards: LibreHardwareMonitor's `/gpu-nvidia/0/control/1`, and the simulator's `nvml0/0`.
pub fn is_gpu(id: &str) -> bool {
    id.starts_with("/gpu") || id.starts_with("nvml")
}

/// Temperatures of graphics cards are `gpu0`, `gpu1`... `gpu0` is the one rpm models.
pub const GPU: &str = "gpu0";

/// Boards name the CPU header "CPU Fan" where LibreHardwareMonitor knows the board.
pub fn is_cpu_fan(name: &str) -> bool {
    name.to_uppercase().contains("CPU")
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

/// Everything through `rpm-hw.exe`, which runs LibreHardwareMonitor: see `hw/Program.cs`. It also is
/// the watchdog: it gives every fan back when rpm exits, dies or hangs.
pub struct Real {
    hw: Option<(Child, ChildStdin, BufReader<ChildStdout>)>,
    taken: BTreeSet<String>,
    /// Why a device is missing, for the user.
    pub problems: Vec<String>,
}

impl Real {
    /// Missing devices are reported in `problems`; the rest still works.
    pub fn open() -> Self {
        let mut real = Self { hw: None, taken: BTreeSet::new(), problems: Vec::new() };
        match spawn() {
            Ok(hw) => real.hw = Some(hw),
            Err(e) => real.problems.push(format!("Hardware: {e}")),
        }
        if let Ok(lines) = real.ask("read") {
            real.problems.extend(lines.iter().filter_map(|l| l.strip_prefix("P\t")).map(String::from));
        }
        real
    }

    /// Sends one command and returns the data lines of the reply.
    fn ask(&mut self, cmd: &str) -> Res<Vec<String>> {
        let (_, input, output) = self.hw.as_mut().ok_or("the hardware process is not running")?;
        let mut talk = || -> std::io::Result<Res<Vec<String>>> {
            writeln!(input, "{cmd}")?;
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                if output.read_line(&mut line)? == 0 {
                    return Err(ErrorKind::UnexpectedEof.into());
                }
                match line.trim_end_matches(['\r', '\n']) {
                    "ok" => return Ok(Ok(lines)),
                    l if l.starts_with("err ") => return Ok(Err(l[4..].to_string())),
                    l => lines.push(l.to_string()),
                }
            }
        };
        talk().unwrap_or_else(|e| {
            // It gave every fan back on its way out.
            self.hw = None;
            self.taken.clear();
            Err(format!("the hardware process stopped: {e}"))
        })
    }
}

fn spawn() -> Res<(Child, ChildStdin, BufReader<ChildStdout>)> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    // Next to rpm.exe, or further up for test binaries deep in target.
    let path = exe
        .ancestors()
        .skip(1)
        .map(|d| d.join("rpm-hw").join("rpm-hw.exe"))
        .find(|p| p.exists())
        .ok_or("rpm-hw.exe is missing; build it with `cargo build`, which needs the .NET SDK")?;
    let mut child = Command::new(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
        .spawn()
        .map_err(|e| format!("cannot start {}: {e}", path.display()))?;
    let (input, output) = (child.stdin.take().unwrap(), BufReader::new(child.stdout.take().unwrap()));
    Ok((child, input, output))
}

/// One reply of `read`. See `hw/Program.cs` for the format.
fn parse(lines: &[String]) -> Snapshot {
    let mut s = Snapshot::default();
    let num = |v: &str| v.parse::<f32>().ok();
    for l in lines {
        match l.split('\t').collect::<Vec<_>>()[..] {
            ["T", id, name, c] => s.temps.push(Temp {
                id: id.into(),
                name: name.into(),
                celsius: num(c).filter(|t| (1.0..125.0).contains(t)),
            }),
            ["F", id, name, rpm, mode, duty] => s.fans.push(Fan {
                id: id.into(),
                name: name.into(),
                rpm: num(rpm),
                mode: if mode == "S" { Mode::Software } else { Mode::Firmware },
                duty: num(duty),
            }),
            ["W", "cpu", w] => s.cpu_watts = num(w).filter(|w| *w > 0.0),
            ["W", "gpu", w] => s.gpu_watts = num(w).filter(|w| *w > 0.0),
            ["N", "cpu", name] => s.cpu_limit = Some(limits::cpu(name, None)),
            ["N", "gpu", name] => s.gpu_limit = Some(limits::gpu(name, None)),
            _ => {}
        }
    }
    s
}

impl Hw for Real {
    fn read(&mut self) -> Snapshot {
        self.ask("read").map(|l| parse(&l)).unwrap_or_default()
    }

    fn set(&mut self, fan: &str, percent: f32) -> Res<()> {
        if !self.taken.contains(fan) {
            if let Some(app) = shell::conflict()? {
                return Err(format!("{app} is running; close it first"));
            }
        }
        self.ask(&format!("set\t{fan}\t{percent}"))?;
        self.taken.insert(fan.into());
        Ok(())
    }

    fn release(&mut self, fan: &str) -> Res<()> {
        if self.taken.contains(fan) {
            self.ask(&format!("auto\t{fan}"))?;
            self.taken.remove(fan);
        }
        Ok(())
    }

    fn beat(&mut self) -> Res<()> {
        if self.taken.is_empty() {
            return Ok(());
        }
        self.ask("beat").map(drop).inspect_err(|_| self.taken.clear())
    }
}

impl Drop for Real {
    /// A closed pipe makes `rpm-hw.exe` give every fan back and exit.
    fn drop(&mut self) {
        if let Some((mut child, input, _)) = self.hw.take() {
            drop(input);
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_a_reading() {
        let lines = [
            "N\tcpu\tAMD Ryzen 5 7600",
            "T\tcpu\tCPU\t61.5",
            "W\tcpu\t0",
            "T\tgpu0\tNVIDIA GeForce RTX 4060\t",
            "F\t/lpc/it8689e/0/control/0\tCPU Fan\t812\tS\t40",
            "F\t/gpu-nvidia/0/control/1\tGPU Fan 1\t\tF\t",
            "P\tPawnIO is not installed",
            "junk",
        ]
        .map(String::from);
        let s = parse(&lines);
        assert_eq!(s.temps[0].celsius, Some(61.5));
        assert_eq!(s.temps[1].celsius, None);
        assert_eq!((s.cpu_watts, s.gpu_watts), (None, None));
        assert!(s.cpu_limit.is_some() && s.gpu_limit.is_none());
        assert_eq!((s.fans[0].mode, s.fans[0].rpm, s.fans[0].duty), (Mode::Software, Some(812.0), Some(40.0)));
        assert_eq!((s.fans[1].mode, s.fans[1].rpm, s.fans[1].duty), (Mode::Firmware, None, None));
        assert!(is_gpu(&s.fans[1].id) && !is_gpu(&s.fans[0].id) && is_cpu_fan(&s.fans[0].name));
    }

    /// Needs `rpm-hw.exe`. Only reads.
    #[test]
    #[ignore]
    fn reads_through_librehardwaremonitor() {
        let mut hw = Real::open();
        let s = hw.read();
        println!("{:?}\n{s:#?}", hw.problems);
        assert!(s.temps.iter().any(|t| t.id == GPU) || s.temps.iter().any(|t| t.id == "cpu"));
    }
}
