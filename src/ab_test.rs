//! Old calibration against new (docs/CALIBRATION-V2.md), to see whether the gains are real. Delete when that is settled.
//! `--ab-make <baseline> <dir>` fits the new model to the recording that made the old curves, solves the same profiles
//! with the same solver, and writes `<dir>/old`, `<dir>/new` and `<dir>/forecast.txt`. It touches no hardware.
//! `--ab <dir> [profile]` runs both sets of curves on the real fans under the same full load: old, new, new, old.
//! Run as administrator. A file called `stop` in the folder stops it. Then rpm starts as usual, with its own curves.

use crate::{
    app::App,
    audio,
    cal_test::{line, take_over},
    config::{Config, Role},
    dsp,
    hw::{Res, Snapshot},
    load::Load,
    model::{Model, Sample, Thermal},
    optimize::{self, Heat},
    shell,
};
use std::{
    fmt::Write as _,
    fs::{self, File},
    io::Write,
    path::Path,
    process::Command,
    sync::mpsc::{Receiver, channel},
    thread::{sleep, spawn},
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::CloseHandle,
    System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
};

const LOADS: [(&str, [f32; 2]); 4] =
    [("full load", [1.0, 1.0]), ("CPU only", [1.0, 0.0]), ("GPU only", [0.0, 1.0]), ("idle", [0.0, 0.0])];

fn text(p: &Path) -> Res<String> {
    fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()))
}

fn load(dir: &Path) -> Res<(Config, Model)> {
    let model = toml::from_str(&text(&dir.join("model.toml"))?).map_err(|e| e.to_string())?;
    Ok((Config::load(&dir.join("config.toml"))?, model))
}

/// The number after `key` in a log line.
fn num(s: &str, key: &str) -> Option<f32> {
    let rest = &s[s.find(key)? + key.len()..];
    rest[..rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len())].parse().ok()
}

/// The cooling runs, and the check after them, from the log of `--calibrate`. Also what the board's room sensor read.
fn recording(log: &str, m: &Model) -> Res<(Vec<Vec<Sample>>, f32)> {
    let mut parts = [vec![], vec![]];
    let mut room = vec![];
    for l in log.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        let [t, _, step @ ("4" | "5"), what, _, pc] = f[..] else { continue };
        let get = |k: &str| num(pc, k).ok_or(format!("no {k} in: {l}"));
        let Some(gpu_w) = pc.rsplit_once('+').and_then(|w| w.1.parse::<f32>().ok()) else { continue };
        let Some(cpu_w) = num(pc, "W=") else { continue };
        // Between the two the load is off, and then the card's watts are wrong.
        if gpu_w < 60.0 || step == "5" && !what.starts_with("Checking") {
            continue;
        }
        let speed = |f: &crate::model::FanModel| Ok(get(&format!(" {}=", f.id))? / f.max_rpm());
        room.push(get("ite/temp0=")?);
        parts[usize::from(step == "5")].push(Sample {
            t: t.parse().map_err(|_| "bad time")?,
            watts: [cpu_w, gpu_w],
            speeds: m.fans.iter().map(speed).collect::<Res<_>>()?,
            temps: [get("cpu=")?, get("nvml0=")?],
        });
    }
    let room = room.iter().sum::<f32>() / room.len().max(1) as f32;
    Ok((parts.into_iter().filter(|p| !p.is_empty()).collect(), room))
}

/// The end of the long CPU-only load: watts, speeds and what the CPU really settled at. No calibration saw it.
fn stress(dir: &Path, m: &Model) -> Res<(f32, Vec<f32>, f32)> {
    let mut files: Vec<_> = fs::read_dir(dir).map_err(|e| e.to_string())?.flatten().map(|f| f.path()).collect();
    files.retain(|f| f.extension().is_some_and(|e| e == "txt"));
    files.sort();
    let mut hot: Vec<(f32, Vec<f32>, f32)> = vec![];
    for f in files {
        let t = text(&f)?;
        let mean = |kind: &str, id: &str, col: usize| {
            let rows = t.lines().map(|l| l.split('\t').collect::<Vec<_>>());
            let v: Vec<f32> = rows
                .filter(|r| r.len() > col && r[1] == kind && r[2] == id)
                .filter_map(|r| r[col].parse().ok())
                .collect();
            v.iter().sum::<f32>() / v.len().max(1) as f32
        };
        let speeds = m.fans.iter().map(|f| mean("fan", &f.id, 4) / f.max_rpm()).collect();
        hot.push((mean("power", "cpu", 4), speeds, mean("temp", "cpu", 4)));
    }
    hot.retain(|h| h.0 > 95.0);
    // Each file is 15 s. The last one may include the end of the load.
    hot.pop();
    let last = &hot[hot.len().checked_sub(4).ok_or("the stress log is too short")?..];
    let avg = |f: &dyn Fn(&(f32, Vec<f32>, f32)) -> f32| last.iter().map(f).sum::<f32>() / last.len() as f32;
    Ok((avg(&|h| h.0), (0..m.fans.len()).map(|i| avg(&|h| h.1[i])).collect(), avg(&|h| h.2)))
}

pub fn make(base: &str, dir: &str) -> i32 {
    let (base, dir) = (Path::new(base), Path::new(dir));
    let r = fs::create_dir_all(dir).map_err(|e| e.to_string()).and_then(|()| try_make(base, dir));
    let code = i32::from(r.is_err());
    let _ = fs::write(dir.join("forecast.txt"), r.unwrap_or_else(|e| format!("FAILED: {e}\n")));
    code
}

fn try_make(base: &Path, dir: &Path) -> Res<String> {
    let (cfg, old) = load(&base.join("live"))?;
    let (parts, room) = recording(&text(&base.join("cal4/log.txt"))?, &old)?;
    let roles: Vec<Role> = old.fans.iter().map(|f| f.role).collect();
    let (thermal, rms) = Thermal::fit_line(&parts, &roles, Some(room))?;
    // Only the cooling model is new. Fans, noise and heat stay, so that nothing else can make the difference.
    let new = Model { thermal, ..old.clone() };
    // Models of that time did not keep their watts. These are the idle and full ones of cal4.
    let heat = old.heat.unwrap_or([[45.0, 102.0], [15.0, 115.0]]);
    let (old, new) = (Model { heat: Some(heat), ..old }, Model { heat: Some(heat), ..new });
    let heat = Heat { cpu: heat[0], gpu: heat[1], limit: [crate::limits::CPU, crate::limits::GPU] };
    let solved = |m: &Model| -> Res<Config> {
        let mut c = cfg.clone();
        for p in &mut c.profiles {
            p.fans.extend(optimize::solve(m, p, heat)?.drives);
        }
        c.check().map(|()| c)
    };
    let new_cfg = solved(&new)?;
    for (name, c, m) in [("old", &cfg, &old), ("new", &new_cfg, &new)] {
        let d = dir.join(name);
        fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        c.save(&d.join("config.toml"))?;
        fs::write(d.join("model.toml"), toml::to_string(m).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    }

    let mut o = String::new();
    let secs: usize = parts.iter().map(Vec::len).sum();
    let _ = writeln!(
        o,
        "fitted to {secs} s of cal4, room sensor {room:.1} C, RMS error CPU {:.1} GPU {:.1} C",
        rms[0], rms[1]
    );
    let _ = writeln!(o, "\nold {:?}\nnew {:?}", old.thermal, new.thermal);
    let again = solved(&old)?;
    let _ = writeln!(
        o,
        "
solving the old model again, against the saved curves, at full load:"
    );
    for (p, q) in cfg.profiles.iter().zip(&again.profiles) {
        let f = |p: &crate::config::Profile| optimize::forecast(&old, &p.fans, [1.0, 1.0]);
        let _ = writeln!(
            o,
            "  {}: saved {:?}
  {}  again {:?}",
            p.name,
            f(p),
            " ".repeat(p.name.len()),
            f(q)
        );
    }
    let (w, speeds, real) = stress(&base.join("stress"), &old)?;
    let at = |m: &Model| m.thermal.temps(w, 15.0, &speeds).0;
    let _ = writeln!(o, "\nCPU-only stress test ({w:.0} W), which neither has seen: measured {real:.1} C");
    let _ = writeln!(
        o,
        "  old model {:.1} ({:+.1}), new model {:.1} ({:+.1})",
        at(&old),
        at(&old) - real,
        at(&new),
        at(&new) - real
    );
    let _ = writeln!(o, "\nCPU C / GPU C / dB above the room");
    let _ = writeln!(o, "{:34}{:22}{:22}{:22}", "", "old curves, as the", "old curves, as the", "new curves, as the");
    let _ =
        writeln!(o, "{:34}{:22}{:22}{:22}", "", "old model sees them", "new model sees them", "new model sees them");
    for (p, q) in cfg.profiles.iter().zip(&new_cfg.profiles) {
        let _ = writeln!(o, "{} (ceilings {:.0}/{:.0})", p.name, p.cpu_ceiling, p.gpu_ceiling);
        for (name, l) in LOADS {
            let f = |m: &Model, p: &crate::config::Profile| {
                optimize::forecast(m, &p.fans, l)
                    .map_or("does not settle".into(), |f| format!("{:.1} / {:.1} / {:.1}", f.cpu, f.gpu, f.db))
            };
            let _ = writeln!(o, "  {name:32}{:22}{:22}{:22}", f(&old, p), f(&new, p), f(&new, q));
        }
    }
    Ok(o)
}

/// Warm-up before the first phase, length of a phase, and the part at its end that counts. Seconds.
const TIMES: [u64; 3] = [240, 420, 120];
/// The load ends this far below the limits at which rpm itself puts all fans to 100%.
const CUT: f32 = 1.0;
/// Readings that do not change at all for this long are old ones.
const STALE: Duration = Duration::from_secs(5);

pub fn run(dir: &str, profile: &str, sim: bool) -> i32 {
    let dir = Path::new(dir);
    let Ok(mut log) = File::create(dir.join("ab.txt")) else { return 3 };
    let _ = fs::remove_file(dir.join("stop"));
    let result = if sim {
        session(dir, profile, true, &mut log)
    } else {
        take_over().and_then(|one| {
            unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
            let r = session(dir, profile, false, &mut log);
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
            let _ = unsafe { CloseHandle(one) };
            r
        })
    };
    let _ = writeln!(log, "RESULT: {result:?}");
    let _ =
        fs::write(dir.join("result.txt"), result.as_ref().map_or_else(|e| format!("STOPPED: {e}\n"), String::clone));
    if !sim && shell::elevated() {
        let _ = std::env::current_exe().map(|exe| Command::new(exe).spawn());
    }
    i32::from(result.is_err())
}

/// Level of 4 s of sound, again and again, until the receiver is dropped.
fn ear(id: String) -> Receiver<Res<f32>> {
    let (tx, rx) = channel();
    spawn(move || {
        let mut cap = audio::Capture::open(&id);
        loop {
            let r =
                cap.as_mut().map_err(|e| e.clone()).and_then(|c| c.record(4.0)).map(|s| dsp::Spectrum::of(&s).level());
            let end = r.is_err();
            if tx.send(r).is_err() || end {
                break;
            }
        }
    });
    rx
}

/// Why the load has to stop now.
fn danger(s: &Snapshot) -> Option<String> {
    ["cpu", "nvml0", "ite/temp4"].into_iter().find_map(|id| {
        match s.temps.iter().find(|t| t.id == id).and_then(|t| t.celsius) {
            None => Some(format!("no reading from {id}")),
            Some(t) if t >= s.limit(id) - CUT => Some(format!("{id} reached {t:.0} C")),
            Some(_) => None,
        }
    })
}

fn session(dir: &Path, profile: &str, sim: bool, log: &mut File) -> Res<String> {
    let sets = [load(&dir.join("old"))?, load(&dir.join("new"))?].map(|(mut c, m)| {
        c.active = profile.into();
        // No running program may switch to another profile.
        c.profiles.iter_mut().for_each(|p| p.apps.clear());
        (c, m)
    });
    if !sets[0].0.profiles.iter().any(|p| p.name == profile) {
        return Err(format!("no profile called {profile}"));
    }
    let [warm, phase, count] = if sim { [4, 6, 4] } else { TIMES };
    let sound = if sim {
        None
    } else {
        audio::list().unwrap_or_default().into_iter().find(|m| m.refuse.is_none()).map(|m| ear(m.id))
    };
    let app = App::start(
        sets[0].0.clone(),
        Some(sets[0].1.clone()),
        if sim { None } else { Some(shell::data_dir()?.join("held.txt")) },
    );
    sleep(Duration::from_secs(4));
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let heat = if sim { None } else { Some(Load::start(threads, true)?) };
    let t0 = Instant::now();
    let (mut fresh, mut seen) = (Instant::now(), None);
    // [cpu, gpu, cpu watts, gpu watts, room sensor, dB] of each phase.
    let mut found = vec![];
    for (k, which) in [0, 1, 1, 0].into_iter().enumerate() {
        app.configure(&sets[which].0, Some(&sets[which].1));
        let name = ["old", "new"][which];
        let secs = phase + if k == 0 { warm } else { 0 };
        let start = Instant::now();
        let (mut rows, mut heard, mut next) = (vec![], vec![], 1);
        while start.elapsed().as_secs() < secs {
            sleep(Duration::from_millis(250));
            let sh = app.shared();
            let s = &sh.status.snapshot;
            let now = (s.cpu_watts.map(f32::to_bits), s.gpu_watts.map(f32::to_bits), format!("{:?}", s.temps));
            if seen.as_ref() != Some(&now) {
                (fresh, seen) = (Instant::now(), Some(now));
            }
            if dir.join("stop").exists() {
                return Err("stopped by the user".into());
            }
            if sh.idle {
                return Err(format!("rpm does not control the fans: {:?}", sh.status.alerts));
            }
            if let Some(h) = &heat {
                if fresh.elapsed() > STALE {
                    return Err("the readings stand still".into());
                }
                if let Some(why) = danger(s) {
                    let _ = writeln!(log, "{name}: {why}: {}", line(s));
                    drop(heat);
                    // The curves go on cooling for a moment.
                    sleep(Duration::from_secs(60));
                    return Err(format!("the {name} curves got too hot: {why}"));
                }
                h.extend()?;
            }
            let counts = start.elapsed().as_secs() >= secs - count;
            while let Some(Ok(l)) = sound.as_ref().and_then(|r| r.try_recv().ok()) {
                if counts {
                    heard.push(l);
                }
            }
            if start.elapsed().as_secs() >= next {
                next = start.elapsed().as_secs() + 1;
                let _ = writeln!(log, "{}\t{name}\t{}\t{:?}", t0.elapsed().as_secs(), line(s), sh.status.alerts);
                if counts {
                    let t = |id: &str| s.temps.iter().find(|t| t.id == id).and_then(|t| t.celsius).unwrap_or(f32::NAN);
                    let w = |w: Option<f32>| w.unwrap_or(f32::NAN);
                    rows.push([t("cpu"), t("nvml0"), w(s.cpu_watts), w(s.gpu_watts), t("ite/temp0")]);
                }
            }
        }
        // The middle of the levels, as somebody may have coughed.
        heard.sort_by(f32::total_cmp);
        let mean = |i: usize| rows.iter().map(|r| r[i]).sum::<f32>() / rows.len().max(1) as f32;
        let db = heard.get(heard.len() / 2).copied().unwrap_or(f32::NAN);
        found.push((which, [mean(0), mean(1), mean(2), mean(3), mean(4), db]));
        let _ = writeln!(log, "PHASE {} {name}: {:?}", k + 1, found[k].1);
    }
    drop(heat);
    drop(app);
    let mut o = format!("{profile}, full load, last {count} s of each {phase} s phase\n\n");
    let _ = writeln!(o, "phase     CPU    GPU   CPU W  GPU W  room    sound dB");
    for (k, (which, v)) in found.iter().enumerate() {
        let name = ["old", "new"][*which];
        let _ = writeln!(
            o,
            "{} {name}   {:5.1}  {:5.1}  {:5.0}  {:5.0}  {:5.1}  {:6.1}",
            k + 1,
            v[0],
            v[1],
            v[2],
            v[3],
            v[4],
            v[5]
        );
    }
    let p = sets[0].0.profiles.iter().find(|p| p.name == profile).ok_or("no profile")?;
    let _ = writeln!(o, "\nceilings {:.0} / {:.0}", p.cpu_ceiling, p.gpu_ceiling);
    for (which, name) in ["old", "new"].into_iter().enumerate() {
        let of: Vec<_> = found.iter().filter(|f| f.0 == which).map(|f| f.1).collect();
        let m: Vec<f32> = (0..6).map(|i| of.iter().map(|v| v[i]).sum::<f32>() / of.len() as f32).collect();
        let (c, model) = &sets[which];
        let drives = &c.profiles.iter().find(|p| p.name == profile).ok_or("no profile")?.fans;
        let said = optimize::settle(model, drives, m[2], m[3]).map_or((f32::NAN, f32::NAN), |s| (s.0, s.1));
        let _ = writeln!(
            o,
            "{name}: forecast {:.1} / {:.1}, measured {:.1} / {:.1}, off by {:+.1} / {:+.1}, sound {:.1} dB",
            said.0,
            said.1,
            m[0],
            m[1],
            said.0 - m[0],
            said.1 - m[1],
            m[5]
        );
    }
    Ok(o)
}
