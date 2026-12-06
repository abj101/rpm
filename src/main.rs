#![windows_subsystem = "windows"]

mod ab_test;
mod app;
mod audio;
mod cal_test;
mod calibrate;
mod config;
mod control;
mod dsp;
mod hw;
mod limits;
mod load;
mod model;
mod monitor;
mod optimize;
#[allow(dead_code)] // until the My Rig tab uses it
mod rig;
mod shell;
mod ui;
mod unmix;

use hw::Hw;
use std::{fmt::Write, time::Duration};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => ui::run(false, false),
        ["--tray"] => ui::run(false, true),
        ["--sim"] => ui::run(true, false),
        // Writes to a file because a GUI-subsystem process has no console.
        ["--probe", path] => {
            if let Err(e) = probe(path) {
                let _ = std::fs::write(path, format!("probe failed: {e}\n"));
                std::process::exit(1);
            }
        }
        ["--calibrate", dir] => std::process::exit(cal_test::run(dir)),
        ["--validate", dir] => std::process::exit(calibrate::validate::run(dir, false)),
        ["--validate-cpu", dir] => std::process::exit(calibrate::validate::run(dir, true)),
        ["--log", dir] => std::process::exit(calibrate::validate::log(dir)),
        ["--ab-make", base, dir] => std::process::exit(ab_test::make(base, dir)),
        ["--ab", dir] => std::process::exit(ab_test::run(dir, "Balanced", false)),
        ["--ab", dir, "sim"] => std::process::exit(ab_test::run(dir, "Balanced", true)),
        ["--ab", dir, profile] => std::process::exit(ab_test::run(dir, profile, false)),
        _ => std::process::exit(2),
    }
}

/// Read-only dump: 15 samples, one per second.
fn probe(path: &str) -> std::io::Result<()> {
    let mut hw = hw::Real::open();
    let mut out = String::new();
    for p in &hw.problems {
        let _ = writeln!(out, "problem\t{p}");
    }
    let v = |x: Option<f32>| x.map_or("invalid".into(), |x| format!("{x:.1}"));
    for i in 0..15 {
        let s = hw.read();
        for t in &s.temps {
            let _ = writeln!(out, "{i}\ttemp\t{}\t{}\t{}", t.id, t.name, v(t.celsius));
        }
        for f in &s.fans {
            let duty = f.duty.map_or("-".into(), |d| format!("{d:.0}%"));
            let _ = writeln!(out, "{i}\tfan\t{}\t{}\t{}\t{:?}\t{duty}", f.id, f.name, v(f.rpm), f.mode);
        }
        let _ = writeln!(out, "{i}\tpower\tcpu\tCPU package\t{}", v(s.cpu_watts));
        let _ = writeln!(out, "{i}\tpower\tgpu\tGPU board\t{}", v(s.gpu_watts));
        std::thread::sleep(Duration::from_secs(1));
    }
    std::fs::write(path, out)
}
