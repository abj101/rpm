//! Hardware check of the watchdog (docs/PLAN.md section 7, invariants 1 and 2). A victim process takes
//! the front fan and both GPU fans, then dies in four different ways. This process only watches, and
//! gives the fans back itself if the watchdog failed.

use crate::{
    fan_test::{check_limits, no_conflict},
    hw::{Hw, Mode, Real, Res, Snapshot},
    watchdog::{HUNG, Taken, Watchdog},
};
use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};

const FRONT: usize = 3;
const FANS: [(&str, f32); 3] = [("ite/3", 60.0), ("nvml0/0", 45.0), ("nvml0/1", 45.0)];
const ALLOWED: Duration = Duration::from_secs(5);

pub fn run(dir: &str) -> i32 {
    let Ok(mut log) = fs::create_dir_all(dir).and_then(|()| File::create(Path::new(dir).join("watchdog.txt"))) else {
        return 3;
    };
    let result = test(&mut log);
    let _ =
        writeln!(log, "{}", result.as_ref().map_or_else(|e| format!("RESULT: FAIL: {e}"), |()| "RESULT: PASS".into()));
    result.is_err() as i32
}

fn test(log: &mut File) -> Res<()> {
    no_conflict()?;
    let mut hw = Real::open();
    if !hw.problems.is_empty() {
        return Err(hw.problems.join("; "));
    }
    let s = hw.read();
    check_limits(&s)?;
    if !all(&s, Mode::Firmware) {
        return Err(format!("the firmware is not in charge of all fans: {}", show(&s)));
    }
    let saved = hw.ite.as_ref().unwrap().save(FRONT)?;
    let _ = writeln!(log, "Before: {}", show(&s));

    let result = ["kill", "hang", "orphan", "quit"].iter().try_for_each(|how| {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut victim = Command::new(exe)
            .args(["--watchdog-victim", how])
            .stdout(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let r = one(&mut hw, log, how, &mut victim);
        let _ = victim.kill();
        let _ = victim.wait();
        r.map_err(|e| format!("{how}: {e}"))
    });
    if result.is_err() {
        // Give a slow watchdog its chance first, so that two processes do not write at once.
        sleep(Duration::from_secs(5));
        if !all(&hw.read(), Mode::Firmware) {
            let gpu = hw.gpu.as_ref().unwrap();
            let r = [hw.ite.as_ref().unwrap().restore(&saved), gpu.auto(0, 0), gpu.auto(0, 1)];
            let _ = writeln!(log, "The test itself had to give the fans back: {r:?}");
        }
    }
    sleep(Duration::from_secs(8));
    let _ = writeln!(log, "After: {}", show(&hw.read()));
    result
}

fn one(hw: &mut Real, log: &mut File, how: &str, victim: &mut Child) -> Res<()> {
    let mut out = BufReader::new(victim.stdout.take().unwrap()).lines();
    let mut expect = |want: &str| match out.next() {
        Some(Ok(l)) if l == want => Ok(()),
        other => Err(format!("expected '{want}' from the victim, got {other:?}")),
    };
    expect("ready")?;
    sleep(Duration::from_secs(3));
    let s = hw.read();
    check_limits(&s)?;
    let _ = writeln!(log, "{how}: taken: {}", show(&s));
    if !FANS.iter().all(|(id, duty)| duty_of(&s, id).is_some_and(|d| (d - duty).abs() < 1.0)) {
        return Err("the victim did not take the fans".into());
    }
    expect("now")?;
    let t = Instant::now();
    if how == "kill" {
        victim.kill().map_err(|e| e.to_string())?;
    }
    while !all(&hw.read(), Mode::Firmware) {
        if t.elapsed() > ALLOWED {
            return Err(format!("fans not back after {ALLOWED:?}: {}", show(&hw.read())));
        }
        sleep(Duration::from_millis(50));
    }
    let took = t.elapsed().as_secs_f32();
    let code = victim.wait().map_err(|e| e.to_string())?.code();
    let _ = writeln!(log, "{how}: all fans back after {took:.2} s, victim's exit code {code:?}");
    let want = match how {
        "kill" => return Ok(()),
        "hang" => HUNG as i32,
        _ => 0,
    };
    if code == Some(want) { Ok(()) } else { Err(format!("expected exit code {want}")) }
}

/// Takes the fans, beats for 6 s, then goes wrong as told.
pub fn victim(how: &str) -> i32 {
    let go = || -> Res<()> {
        no_conflict()?;
        let hw = Real::open();
        let (Some(ite), Some(gpu)) = (&hw.ite, &hw.gpu) else { return Err(hw.problems.join("; ")) };
        let mut dog = Watchdog::start()?;
        dog.guard(Taken::Board(ite.save(FRONT)?))?;
        ite.set(FRONT, FANS[0].1)?;
        for fan in 0..2 {
            dog.guard(Taken::Gpu { gpu: 0, fan })?;
            gpu.set(0, fan, FANS[1 + fan as usize].1)?;
        }
        let mut beats = |n: u32| {
            (0..n).try_for_each(|_| {
                sleep(Duration::from_secs(1));
                dog.beat()
            })
        };
        println!("ready");
        beats(6)?;
        match how {
            "kill" => {
                println!("now");
                beats(20)?; // ends by itself if nobody kills us
            }
            "hang" => {
                // The worst place to hang: nobody else can reach the fan chip.
                let _lock = ite.lock()?;
                println!("now");
                sleep(Duration::from_secs(60));
            }
            "orphan" => {
                dog.kill();
                println!("now");
                if (0..3).all(|_| {
                    sleep(Duration::from_millis(500));
                    dog.beat().is_ok()
                }) {
                    return Err("a dead watchdog went unnoticed".into());
                }
            }
            _ => println!("now"),
        }
        dog.release()
    };
    go().is_err() as i32
}

fn all(s: &Snapshot, mode: Mode) -> bool {
    FANS.iter().all(|(id, _)| s.fans.iter().any(|f| f.id == *id && f.mode == mode))
}

fn duty_of(s: &Snapshot, id: &str) -> Option<f32> {
    s.fans.iter().find(|f| f.id == id)?.duty
}

fn show(s: &Snapshot) -> String {
    let one = |f: &crate::hw::Fan| format!("[{} {:?} {:?} RPM {:?}%]", f.name, f.mode, f.rpm, f.duty);
    s.fans.iter().filter(|f| FANS.iter().any(|(id, _)| f.id == *id)).map(one).collect::<Vec<_>>().join(" ")
}
