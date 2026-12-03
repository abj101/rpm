//! Spike S3 (docs/PLAN.md section 9): can NVML set each GPU fan and hand it back to the card, and
//! what happens when the program is killed? Never goes below 40%.
//! Delete this file once T9 has its own hardware checks.

use crate::{
    fan_test::{TOO_HOT, check_limits, no_conflict},
    hw::{Hw, Mode, Real, Res, Snapshot, nvml::Nvml},
};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

/// Different duties prove that the two fans are controlled separately.
/// RPM is what the existing Fan Control calibration measured for them.
const STEP: [(f32, f32); 2] = [(40.0, 1316.0), (50.0, 1657.0)];
const HOLD: f32 = 45.0;

/// Mode, duty and RPM of both fans.
type Fans = [(Mode, Option<f32>, Option<f32>); 2];

struct Rig {
    hw: Real,
    log: File,
    /// The card may not be in charge of its fans.
    dirty: bool,
    bad_reads: u32,
}

/// Also runs on errors and panics.
impl Drop for Rig {
    fn drop(&mut self) {
        if self.dirty {
            let r = self.hand_back();
            self.say(&format!("Clean-up hand-back: {r:?}"));
        }
    }
}

pub fn run(dir: &str) -> i32 {
    let Ok(mut log) = fs::create_dir_all(dir).and_then(|()| File::create(Path::new(dir).join("report.txt"))) else {
        return 3;
    };
    let result = Rig::open(&log).and_then(|mut rig| rig.test());
    let (line, code) = match result {
        Ok(()) => ("RESULT: PASS".into(), 0),
        Err(e) => (format!("RESULT: FAIL: {e}"), 1),
    };
    let _ = writeln!(log, "{line}");
    code
}

/// Recovery if a test was cut off. Needs no saved state: the card knows its own curve.
pub fn restore_only(dir: &str) -> i32 {
    let r = no_conflict().and_then(|()| hand_back(gpu(&Real::open())?));
    let _ = fs::write(Path::new(dir).join("restore.txt"), format!("{r:?}\n"));
    r.is_err() as i32
}

/// The victim: sets both fans, then waits to be killed. Hands back by itself if nobody does.
pub fn hold() -> i32 {
    let go = || -> Res<()> {
        no_conflict()?;
        let mut hw = Real::open();
        let set = gpu(&hw).and_then(|g| g.set(0, 0, HOLD).and_then(|()| g.set(0, 1, HOLD)));
        if set.is_ok() {
            sleep(Duration::from_secs(8));
            // `latch` reads this line; everyone else ignores it.
            println!("{}", fans(&hw.read()).map_or("no reading".into(), |f| show(&f)));
            sleep(Duration::from_secs(32));
        }
        hand_back(gpu(&hw)?)?;
        set
    };
    go().is_err() as i32
}

/// Does the card take its fans back by itself after a crash? Unlike the kill step in `run`, this
/// process does not load NVML until a minute after the kill, so it cannot keep the setting alive.
pub fn latch(dir: &str) -> i32 {
    let Ok(mut log) = fs::create_dir_all(dir).and_then(|()| File::create(Path::new(dir).join("latch.txt"))) else {
        return 3;
    };
    let result = latch_test(&mut log);
    let _ = writeln!(log, "Hand-back: {:?}", gpu(&Real::open()).and_then(hand_back));
    let _ = writeln!(log, "DONE: {result:?}");
    result.is_err() as i32
}

fn latch_test(log: &mut File) -> Res<()> {
    no_conflict()?;
    let err = |e: std::io::Error| e.to_string();
    let exe = std::env::current_exe().map_err(err)?;
    let mut child = Command::new(exe).arg("--gpu-hold").stdout(Stdio::piped()).spawn().map_err(err)?;
    let mut line = String::new();
    let heard = BufReader::new(child.stdout.take().unwrap()).read_line(&mut line);
    child.kill().and_then(|()| child.wait()).map_err(err)?;
    let killed = Instant::now();
    heard.map_err(err)?;
    let _ = writeln!(log, "Helper before the kill: {}", line.trim());
    if !line.contains("RPM at") {
        return Err("the helper never set the fans".into());
    }
    sleep(Duration::from_secs(60));
    let mut hw = Real::open();
    for _ in 0..18 {
        let s = hw.read();
        check_limits(&s)?;
        let temp = s.temps.iter().find(|t| t.id == "nvml0").and_then(|t| t.celsius);
        let f = fans(&s).map_or("no reading".into(), |f| show(&f));
        let _ = writeln!(log, "+{:>3} s  GPU {temp:?} C  {f}", killed.elapsed().as_secs());
        sleep(Duration::from_secs(10));
    }
    hand_back(gpu(&hw)?)?;
    for _ in 0..6 {
        sleep(Duration::from_secs(5));
        let f = fans(&hw.read()).map_or("no reading".into(), |f| show(&f));
        let _ = writeln!(log, "after hand-back: {f}");
    }
    Ok(())
}

impl Rig {
    fn open(log: &File) -> Res<Self> {
        no_conflict()?;
        let mut hw = Real::open();
        if !hw.problems.is_empty() {
            return Err(hw.problems.join("; "));
        }
        let s = hw.read();
        check_limits(&s)?;
        if s.fans.iter().filter(|f| f.id.starts_with("nvml")).count() != 2 {
            return Err("this test expects exactly one card with two fans".into());
        }
        if !all(&fans(&s).ok_or("no GPU fan reading")?, Mode::Firmware) {
            return Err("the card is not in charge of its fans; another program left them in manual mode".into());
        }
        let log = log.try_clone().map_err(|e| e.to_string())?;
        Ok(Self { hw, log, dirty: false, bad_reads: 0 })
    }

    fn test(&mut self) -> Res<()> {
        let (min, max) = gpu(&self.hw)?.range(0)?;
        let f = self.watch(4, None)?;
        self.say(&format!("1. Card in charge, allowed range {min}-{max}%: {}", show(&f)));

        no_conflict()?;
        self.dirty = true;
        for (i, (duty, _)) in STEP.iter().enumerate() {
            gpu(&self.hw)?.set(0, i as u32, *duty)?;
        }
        let f = self.watch(15, Some(STEP.map(|s| s.0)))?;
        self.say(&format!("2. Set 40% and 50%, expected about 1316 and 1657 RPM: {}", show(&f)));
        for (i, (duty, want)) in STEP.iter().enumerate() {
            if !f[i].2.is_some_and(|rpm| (rpm / want - 1.0).abs() <= 0.1) {
                return Err(format!("GPU fan {} did not follow {duty}%", i + 1));
            }
        }
        self.hand_back_and_check(3)?;

        self.dirty = true;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = Command::new(exe).arg("--gpu-hold").spawn().map_err(|e| e.to_string())?;
        let mut held = || fans(&self.hw.read()).is_some_and(|f| at(&f, [HOLD; 2]));
        let took = (0..10).any(|_| {
            sleep(Duration::from_secs(1));
            held()
        });
        // Kill in every case, so that no second writer is left when we hand back.
        let killed = child.kill().and_then(|()| child.wait());
        self.say(&format!("4. Helper set {HOLD:.0}%: {took}. Killed: {}", killed.is_ok()));
        killed.map_err(|e| format!("cannot kill the helper: {e}"))?;
        if !took {
            return Err("the helper never set the fans".into());
        }
        let f = self.watch(10, None)?;
        let latched = at(&f, [HOLD; 2]);
        self.say(&format!("5. 10 s after the kill: {}. Last duty stays latched: {latched}", show(&f)));
        self.hand_back_and_check(6)
    }

    fn hand_back(&mut self) -> Res<()> {
        hand_back(gpu(&self.hw)?)?;
        self.dirty = false;
        Ok(())
    }

    fn hand_back_and_check(&mut self, step: u32) -> Res<()> {
        self.hand_back()?;
        let f = self.watch(15, None)?;
        self.say(&format!("{step}. Handed back: {}", show(&f)));
        if all(&f, Mode::Firmware) { Ok(()) } else { Err("the card is not back in charge of its fans".into()) }
    }

    /// Checks limits every second, and that nobody else moved the fans. Returns the last good reading.
    fn watch(&mut self, secs: u32, duty: Option<[f32; 2]>) -> Res<Fans> {
        let mut last = None;
        for i in 0..secs {
            sleep(Duration::from_secs(1));
            let s = self.hw.read();
            match check_limits(&s).and_then(|()| fans(&s).ok_or("no GPU fan reading".into())) {
                Ok(f) => {
                    self.bad_reads = 0;
                    // The driver may take a moment to report a new setting.
                    if i >= 3 && duty.is_some_and(|d| !at(&f, d)) {
                        return Err(format!("the fans are not at the duty we set: {}", show(&f)));
                    }
                    last = Some(f);
                }
                Err(e) => {
                    self.bad_reads += 1;
                    if e.starts_with(TOO_HOT) || self.bad_reads > 2 {
                        return Err(e);
                    }
                }
            }
        }
        last.ok_or_else(|| "no GPU fan readings".into())
    }

    fn say(&mut self, line: &str) {
        let _ = writeln!(self.log, "{line}");
    }
}

fn fans(s: &Snapshot) -> Option<Fans> {
    let one = |id| s.fans.iter().find(|f| f.id == id).map(|f| (f.mode, f.duty, f.rpm));
    Some([one("nvml0/0")?, one("nvml0/1")?])
}

fn all(f: &Fans, mode: Mode) -> bool {
    f.iter().all(|f| f.0 == mode)
}

fn at(f: &Fans, duty: [f32; 2]) -> bool {
    all(f, Mode::Software) && f[0].1 == Some(duty[0]) && f[1].1 == Some(duty[1])
}

fn show(f: &Fans) -> String {
    let one = |(mode, duty, rpm): &(Mode, Option<f32>, Option<f32>)| {
        let v = |x: &Option<f32>| x.map_or("?".into(), |x| format!("{x:.0}"));
        if *mode == Mode::Software {
            format!("{} RPM at {}%", v(rpm), v(duty))
        } else {
            format!("{} RPM, {mode:?}", v(rpm))
        }
    };
    format!("[{}] [{}]", one(&f[0]), one(&f[1]))
}

fn gpu(hw: &Real) -> Res<&Nvml> {
    hw.gpu.as_ref().ok_or_else(|| hw.problems.join("; "))
}

/// Tries both fans even if the first one fails.
fn hand_back(gpu: &Nvml) -> Res<()> {
    let retry = |fan| {
        let mut last = Ok(());
        for _ in 0..10 {
            last = gpu.auto(0, fan);
            if last.is_ok() {
                break;
            }
            sleep(Duration::from_millis(200));
        }
        last
    };
    let (a, b) = (retry(0), retry(1));
    a.and(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_who_is_in_charge() {
        let soft = |d| (Mode::Software, Some(d), Some(1000.0));
        let card = (Mode::Firmware, None, Some(0.0));
        assert!(at(&[soft(40.0), soft(50.0)], [40.0, 50.0]));
        assert!(!at(&[soft(40.0), soft(40.0)], [40.0, 50.0]));
        assert!(!at(&[soft(40.0), card], [40.0, 50.0]));
        assert!(all(&[card, card], Mode::Firmware));
        assert!(!all(&[card, soft(30.0)], Mode::Firmware));
    }
}
