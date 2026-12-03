//! Spike S2 (docs/PLAN.md section 9): can we set and restore one case fan, and what happens when
//! the program is killed or the PC sleeps? Only ever writes to the front fan of the dev PC.
//! Delete this file once T9 has its own hardware checks.

use crate::{
    hw::{
        Hw, Real, Res, Snapshot,
        ite::{Ite, MANUAL, Saved, duty_byte},
    },
    shell,
};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    process::Command,
    thread::sleep,
    time::{Duration, SystemTime},
};

const FRONT: usize = 3;
/// Duty and the RPM that the existing Fan Control calibration measured for it.
const STEPS: [(f32, f32); 2] = [(40.0, 791.0), (70.0, 1192.0)];
const HOLD: f32 = 60.0;
/// Sensor id and the temperature that ends the test.
const LIMITS: [(&str, f32); 3] = [("cpu", 85.0), ("nvml0", 80.0), ("ite/temp4", 95.0)];

fn saved_path(dir: &str) -> PathBuf {
    Path::new(dir).join("front-fan.saved")
}

struct Rig {
    hw: Real,
    saved: Saved,
    log: File,
    /// We may have changed the fan since the last successful restore.
    dirty: bool,
    bad_reads: u32,
}

/// Also runs on errors and panics.
impl Drop for Rig {
    fn drop(&mut self) {
        if self.dirty {
            let r = self.restore();
            self.say(&format!("Clean-up restore: {r:?}"));
        }
    }
}

pub fn run(dir: &str, with_sleep: bool) -> i32 {
    let Ok(mut log) = fs::create_dir_all(dir).and_then(|()| File::create(Path::new(dir).join("report.txt"))) else {
        return 3;
    };
    let result =
        Rig::open(dir, &log).and_then(|mut rig| if with_sleep { rig.sleep_test() } else { rig.kill_test(dir) });
    let (line, code) = match result {
        Ok(()) => ("RESULT: PASS".into(), 0),
        Err(e) => (format!("RESULT: FAIL: {e}"), 1),
    };
    let _ = writeln!(log, "{line}");
    code
}

/// Puts the front fan back from the file a broken-off test left behind.
pub fn restore_only(dir: &str) -> i32 {
    let go = || -> Res<()> {
        no_conflict()?;
        restore_retry(board(&Real::open())?, &load(dir)?)
    };
    let r = go();
    let _ = fs::write(Path::new(dir).join("restore.txt"), format!("{r:?}\n"));
    r.is_err() as i32
}

/// The victim: sets the fan, then waits to be killed. Restores by itself if nobody does.
pub fn hold(dir: &str) -> i32 {
    let go = || -> Res<()> {
        no_conflict()?;
        let saved = load(dir)?;
        let hw = Real::open();
        let set = board(&hw)?.set(FRONT, HOLD);
        if set.is_ok() {
            sleep(Duration::from_secs(40));
        }
        restore_retry(board(&hw)?, &saved)?;
        set
    };
    go().is_err() as i32
}

impl Rig {
    fn open(dir: &str, log: &File) -> Res<Self> {
        no_conflict()?;
        let mut hw = Real::open();
        if !hw.problems.is_empty() {
            return Err(hw.problems.join("; "));
        }
        check_limits(&hw.read())?;
        // Fails, and leaves any older file alone, unless the motherboard is in charge right now.
        let saved = board(&hw)?.save(FRONT)?;
        fs::write(saved_path(dir), saved.to_text()).map_err(|e| format!("cannot store the original setting: {e}"))?;
        if load(dir)? != saved {
            return Err("the stored original setting does not read back".into());
        }
        let log = log.try_clone().map_err(|e| e.to_string())?;
        let mut rig = Self { hw, saved, log, dirty: false, bad_reads: 0 };
        rig.say(&format!("Original setting (channel control duty main): {}", rig.saved.to_text()));
        Ok(rig)
    }

    fn kill_test(&mut self, dir: &str) -> Res<()> {
        let base = self.watch(8, None)?;
        self.say(&format!("1. Motherboard in charge: {base:.0} RPM"));

        for (duty, want) in STEPS {
            self.set(duty)?;
            let rpm = self.watch(12, Some(duty))?;
            self.say(&format!("2. Set {duty:.0}%: {rpm:.0} RPM, expected about {want:.0}"));
            if (rpm / want - 1.0).abs() > 0.1 {
                return Err(format!("fan did not follow {duty}%"));
            }
        }
        self.restore_and_check(3)?;

        self.dirty = true;
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = Command::new(exe).args(["--fan-hold", dir]).spawn().map_err(|e| e.to_string())?;
        let want = (MANUAL, duty_byte(HOLD));
        let took = (0..10).any(|_| {
            sleep(Duration::from_secs(1));
            self.raw() == Some(want)
        });
        // Kill in every case, so that no second writer is left when we restore.
        let killed = child.kill().and_then(|()| child.wait());
        self.say(&format!("4. Helper set {HOLD:.0}%: {took}. Killed: {}", killed.is_ok()));
        killed.map_err(|e| format!("cannot kill the helper: {e}"))?;
        if !took {
            return Err("the helper never set the fan".into());
        }
        let mut latched = true;
        for _ in 0..10 {
            sleep(Duration::from_secs(1));
            // A busy bus gives no answer, which is not evidence of a change.
            latched &= self.raw().is_none_or(|r| r == want);
        }
        let rpm = self.watch(3, None)?;
        self.say(&format!(
            "5. 10 s after the kill: {rpm:.0} RPM, registers {:?}. Last duty stays latched: {latched}",
            self.raw()
        ));
        self.restore_and_check(6)
    }

    fn sleep_test(&mut self) -> Res<()> {
        self.set(HOLD)?;
        let rpm = self.watch(10, Some(HOLD))?;
        self.say(&format!("1. Set {HOLD:.0}%: {rpm:.0} RPM. Put the PC to sleep within 3 minutes, then wake it"));
        let mut slept = None;
        for _ in 0..180 {
            let t = SystemTime::now();
            sleep(Duration::from_secs(1));
            let gap = t.elapsed().unwrap_or_default().as_secs();
            if gap > 8 {
                slept = Some(gap);
                break;
            }
            match check_limits(&self.hw.read()) {
                Ok(()) => self.bad_reads = 0,
                Err(e) => self.tolerate(e)?,
            }
        }
        let gap = slept.ok_or("the PC was not put to sleep")?;
        self.say(&format!("2. Woke after about {gap} s. Registers right after waking: {:?}", self.raw()));
        for s in 1..=10 {
            sleep(Duration::from_secs(1));
            let snap = self.hw.read();
            let (raw, rpm, limits) = (self.raw(), front_rpm(&snap), check_limits(&snap));
            self.say(&format!("   +{s} s: registers {raw:?}, RPM {rpm:?}, sensors {limits:?}"));
        }
        if self.raw().is_none() {
            self.say("3. Old driver handle is dead after sleep; opening a new one");
            self.hw = Real::open();
        }
        match self.raw() {
            Some((c, _)) if c & 0x80 != 0 => {
                self.dirty = false;
                self.say("4. The motherboard took the fan back by itself");
                Ok(())
            }
            Some(_) => self.restore_and_check(4),
            None => Err("the fan chip does not answer after sleep".into()),
        }
    }

    fn set(&mut self, duty: f32) -> Res<()> {
        no_conflict()?;
        self.dirty = true;
        board(&self.hw)?.set(FRONT, duty)
    }

    fn restore(&mut self) -> Res<()> {
        restore_retry(board(&self.hw)?, &self.saved)?;
        self.dirty = false;
        Ok(())
    }

    fn restore_and_check(&mut self, step: u32) -> Res<()> {
        self.restore()?;
        let rpm = self.watch(12, None)?;
        let raw = self.raw();
        self.say(&format!("{step}. Restored: {rpm:.0} RPM, registers {raw:?}"));
        match raw {
            Some((c, _)) if c & 0x80 != 0 => Ok(()),
            _ => Err("the motherboard is not back in charge".into()),
        }
    }

    /// Checks limits every second, and that nobody else moved our fan. Returns the mean of the last 3 RPM readings.
    fn watch(&mut self, secs: u32, duty: Option<f32>) -> Res<f32> {
        let mut rpm = Vec::new();
        for _ in 0..secs {
            sleep(Duration::from_secs(1));
            let s = self.hw.read();
            let step = check_limits(&s).and_then(|()| front_rpm(&s).ok_or("no fan speed reading".into()));
            match step {
                Ok(v) => {
                    self.bad_reads = 0;
                    rpm.push(v);
                }
                Err(e) => self.tolerate(e)?,
            }
            if let (Some(d), Some(raw)) = (duty, self.raw())
                && raw != (MANUAL, duty_byte(d))
            {
                return Err(format!("another program changed the fan: {raw:?}"));
            }
        }
        let last = &rpm[rpm.len().saturating_sub(3)..];
        if last.is_empty() {
            Err("no fan speed readings".into())
        } else {
            Ok(last.iter().sum::<f32>() / last.len() as f32)
        }
    }

    /// A busy bus can cost a reading now and then. Too hot is never tolerated.
    fn tolerate(&mut self, e: String) -> Res<()> {
        self.bad_reads += 1;
        if e.starts_with(TOO_HOT) || self.bad_reads > 2 { Err(e) } else { Ok(()) }
    }

    fn raw(&self) -> Option<(u8, u8)> {
        self.hw.ite.as_ref()?.raw(FRONT)
    }

    fn say(&mut self, line: &str) {
        let _ = writeln!(self.log, "{line}");
    }
}

pub const TOO_HOT: &str = "too hot";

pub fn check_limits(s: &Snapshot) -> Res<()> {
    for (id, max) in LIMITS {
        match s.temps.iter().find(|t| t.id == id).and_then(|t| t.celsius) {
            None => return Err(format!("no reading from {id}")),
            Some(t) if t > max => return Err(format!("{TOO_HOT}: {id} at {t:.0} C")),
            Some(_) => {}
        }
    }
    Ok(())
}

fn front_rpm(s: &Snapshot) -> Option<f32> {
    s.fans.iter().find(|f| f.id == format!("ite/{FRONT}"))?.rpm
}

pub fn no_conflict() -> Res<()> {
    match shell::conflict()? {
        Some(p) => Err(format!("{p} is running; close it first")),
        None => Ok(()),
    }
}

fn board(hw: &Real) -> Res<&Ite> {
    hw.ite.as_ref().ok_or_else(|| hw.problems.join("; "))
}

fn load(dir: &str) -> Res<Saved> {
    let text = fs::read_to_string(saved_path(dir)).map_err(|e| format!("no stored setting: {e}"))?;
    Saved::parse(&text).ok_or_else(|| "the stored setting is damaged; reboot to reset the fan".into())
}

fn restore_retry(ite: &Ite, saved: &Saved) -> Res<()> {
    let mut last = Ok(());
    for _ in 0..10 {
        last = ite.restore(saved);
        if last.is_ok() {
            break;
        }
        sleep(Duration::from_millis(200));
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::Temp;

    #[test]
    fn limits_need_valid_and_cool_sensors() {
        let snap = |cpu| Snapshot {
            temps: [("cpu", cpu), ("nvml0", Some(40.0)), ("ite/temp4", Some(40.0))]
                .map(|(id, celsius)| Temp { id: id.into(), name: String::new(), celsius })
                .into(),
            ..Default::default()
        };
        assert!(check_limits(&snap(Some(50.0))).is_ok());
        assert!(check_limits(&snap(Some(86.0))).unwrap_err().starts_with(TOO_HOT));
        assert!(check_limits(&snap(None)).is_err());
    }
}
