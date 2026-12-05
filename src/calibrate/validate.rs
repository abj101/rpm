//! How right is the saved model where calibration never looked? `--validate <dir>` holds loads and fan speeds that no
//! calibration uses, games above all, and compares. Every forecast is written down before the first load starts.
//! Run as administrator. A file called `stop` in the folder stops it. It saves nothing to rpm's own files.
//! `--log <dir>` only watches, for a real game: one line per second next to a running rpm, until there is a file `stop`.

use super::*;
use crate::{
    audio,
    cal_test::{line, take_over},
    hw::Real,
    shell,
};
use std::{
    fmt::Write as _,
    fs::{self, File},
    io::Write as _,
    process::Command,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::CloseHandle,
    System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState},
};

/// Length of a hold. `heading` is tested with this much, and it was up to 7 °C off with half of it.
const HOLD_S: f32 = 180.0;
/// The settled temperatures may be this far from the last ones of the hold, in °C. More is a bad fit.
const REACH_C: f32 = 5.0;
/// The forecast of a hold stays this far below the limits, if need be with faster fans.
const SAFE_C: f32 = 8.0;
/// A forecast this close is good. The same as in the check at the end of a calibration.
const GOOD_C: f32 = 3.0;

/// One hold: share of the CPU threads and of the GPU's time, and the fans in percent. 0 is the lowest speed, and for the
/// GPU fans, the card decides.
struct Plan {
    name: &'static str,
    load: [f32; 2],
    gpu: f32,
    cpu: f32,
    case: f32,
    /// The first case fan alone at this speed.
    one: Option<f32>,
}

const fn hold(name: &'static str, load: [f32; 2], [gpu, cpu, case]: [f32; 3]) -> Plan {
    Plan { name, load, gpu, cpu, case, one: None }
}

/// Calibration knows only the idle PC and both at full load. Neighbours have similar heat, so they settle sooner.
const PLANS: [Plan; 10] = [
    hold("GPU alone, case slow", [0.0, 1.0], [45.0, 30.0, 0.0]),
    hold("GPU alone, case faster", [0.0, 1.0], [45.0, 30.0, 40.0]),
    hold("game, case slow", [0.25, 1.0], [42.0, 44.0, 0.0]),
    hold("game, all moderate", [0.25, 1.0], [55.0, 40.0, 30.0]),
    hold("game, GPU at 70%", [0.25, 0.7], [35.0, 35.0, 20.0]),
    hold("light game, GPU at 40%", [0.15, 0.4], [30.0, 30.0, 0.0]),
    hold("CPU alone at half", [0.5, 0.0], [0.0, 30.0, 0.0]),
    hold("CPU alone, case slow", [1.0, 0.0], [0.0, 45.0, 0.0]),
    hold("both, case slow", [1.0, 1.0], [50.0, 55.0, 0.0]),
    Plan { one: Some(60.0), ..hold("both, one case fan fast", [1.0, 1.0], [50.0, 55.0, 0.0]) },
];

/// `--validate-cpu`: how much do the cooler's fan and the number of busy threads matter? Only one of them changes from
/// one hold to the next, so the steps in the log tell them apart too.
const CPU_PLANS: [Plan; 6] = [
    hold("a quarter, cooler slow", [0.25, 0.0], [0.0, 30.0, 30.0]),
    hold("a quarter, cooler fast", [0.25, 0.0], [0.0, 60.0, 30.0]),
    hold("half, cooler fast", [0.5, 0.0], [0.0, 60.0, 30.0]),
    hold("half, cooler slow", [0.5, 0.0], [0.0, 30.0, 30.0]),
    hold("all, cooler slow", [1.0, 0.0], [0.0, 30.0, 30.0]),
    hold("all, cooler fast", [1.0, 0.0], [0.0, 60.0, 30.0]),
];

/// What a hold showed. Pairs are CPU and GPU.
#[derive(Clone, Debug, PartialEq)]
pub struct Trial {
    pub name: String,
    /// In the order of `Model::fans`.
    pub percent: Vec<f32>,
    /// Before the run, with the watts that the model expects.
    pub said: [f32; 2],
    /// `None` if it got too hot and was cut short.
    pub seen: Option<Seen>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Seen {
    pub watts: [f32; 2],
    /// Mean of the last 20 s.
    pub last: [f32; 2],
    /// Where it settles, see `heading`.
    pub settled: [f32; 2],
    /// What the model says for the watts and speeds that were measured. Its error is this less `settled`.
    pub model: [f32; 2],
    /// dB over the quiet room, heard and by the model.
    pub noise: Option<[f32; 2]>,
}

impl Seen {
    fn off(&self) -> [f32; 2] {
        [0, 1].map(|i| self.model[i] - self.settled[i])
    }
}

/// The fans of the model, as calibration measured them.
fn units(m: &Model, cfg: &Config, s: &Snapshot) -> R<Vec<Unit>> {
    m.fans
        .iter()
        .map(|f| {
            let same = |id: &str| group_key(id) == group_key(&f.id);
            let members: Vec<String> =
                s.fans.iter().filter(|x| x.rpm.is_some() && same(&x.id)).map(|x| x.id.clone()).collect();
            if members.is_empty() {
                return fail(format!("the calibrated fan {} is not there", f.id));
            }
            Ok(Unit {
                id: f.id.clone(),
                name: cfg.fans.iter().find(|c| c.id == f.id).map_or(f.id.clone(), |c| c.name.clone()),
                role: f.role,
                members,
                map: f.map.clone(),
                max_rpm: f.max_rpm(),
                start: f.start.max(f.stop),
                stop: f.stop,
                pts: vec![],
            })
        })
        .collect()
}

/// The speeds of a plan, and what the model expects of them. Too hot a forecast gets faster fans.
fn prepare(p: &Plan, m: &Model, limit: [f32; 2]) -> (Vec<f32>, [f32; 2]) {
    let heat = m.heat.unwrap_or([[IDLE_W[0], FALLBACK_W[0]], [IDLE_W[1], FALLBACK_W[1]]]);
    let w = [0, 1].map(|i| heat[i][0] + (heat[i][1] - heat[i][0]) * p.load[i]);
    let first = m.fans.iter().position(|f| f.role == Role::Case);
    let mut more = 0.0;
    loop {
        let pct: Vec<f32> = m
            .fans
            .iter()
            .enumerate()
            .map(|(i, f)| {
                let (want, low) = match f.role {
                    Role::Case => (p.one.filter(|_| first == Some(i)).unwrap_or(p.case), f.start.max(f.stop)),
                    Role::Gpu if p.load[1] <= 0.0 => return 0.0,
                    Role::Gpu => (p.gpu, GPU_FLOOR_PCT),
                    Role::Cpu => (p.cpu, f.stop.max(FLOOR_PCT)),
                    // May be a pump.
                    Role::Pump | Role::Unknown => (60.0, f.stop),
                };
                (want.max(low) + more).min(100.0)
            })
            .collect();
        let speeds: Vec<f32> = m.fans.iter().zip(&pct).map(|(f, &p)| f.rpm(p) / f.max_rpm()).collect();
        let (c, g) = m.thermal.temps(w[0], w[1], &speeds);
        if (c <= limit[0] - SAFE_C && g <= limit[1] - SAFE_C) || more >= 100.0 {
            return (pct, [c, g]);
        }
        more += 5.0;
    }
}

/// All holds, 3.5 minutes each. `told` gets the forecasts before anything starts, and `done` each hold as it ends.
/// Whatever happens, the load is off and every fan is back with the firmware when this returns.
fn validate(
    rig: &mut dyn Rig,
    plans: &[Plan],
    cfg: &Config,
    m: &Model,
    progress: &mut dyn FnMut(&Progress, &Snapshot) -> bool,
    told: &mut dyn FnMut(&[Trial]),
    done: &mut dyn FnMut(&Trial),
) -> Result<(), Stop> {
    guarded(rig, progress, |c| holds(c, plans, cfg, m, told, done))
}

fn holds(
    c: &mut Cal,
    plans: &[Plan],
    cfg: &Config,
    m: &Model,
    told: &mut dyn FnMut(&[Trial]),
    done: &mut dyn FnMut(&Trial),
) -> R<()> {
    optimize::check_model(m).map_err(Stop::Failed)?;
    arm(c)?;
    let mut units = units(m, cfg, &c.snap)?;
    c.tops = units.iter().map(|u| (u.id.clone(), u.max_rpm)).collect();
    let limit = ["cpu", "nvml0"].map(|id| c.snap.limit(id));
    let mut trials: Vec<Trial> = plans
        .iter()
        .map(|p| {
            let (percent, said) = prepare(p, m, limit);
            Trial { name: p.name.into(), percent, said, seen: None }
        })
        .collect();
    told(&trials);
    c.total = 60.0 + plans.len() as f32 * (HOLD_S + 20.0);

    c.say(1, "Listening to the room");
    c.quiet_others(&units, &[])?;
    let level = |s: Vec<f32>| dsp::Spectrum::of(&s).level();
    let room = c.record(LISTEN_S)?.map(level);

    // From a standstill, a fan may need a kick to turn at its start speed, as `control` gives it.
    for (u, &pct) in units.iter().zip(&trials[0].percent).filter(|(u, _)| u.role == Role::Case) {
        c.hold(u, pct.max(60.0), true)?;
    }
    c.steady()?;

    for (k, (p, t)) in plans.iter().zip(&mut trials).enumerate() {
        c.say(4, format!("{} of {}: {}", k + 1, plans.len(), p.name));
        for (u, &pct) in units.iter().zip(&t.percent) {
            c.hold(u, pct, pct > 0.0)?;
        }
        c.load_at(p.load[0], p.load[1])?;
        // `watch` gives up early near a limit as long as these say that it could be done cooler.
        (c.share, c.low) = (1.0, [0.0; 2]);
        c.line.clear();
        match c.watch(&mut units, &t.percent, HOLD_S)? {
            Some(run) => {
                let noise = match room {
                    Some(r) => c.record(LISTEN_S)?.map(|s| [level(s) - r, m.level(&t.percent) - m.room_db]),
                    None => None,
                };
                t.seen = Some(judge(c, m, &units, run, noise)?);
            }
            None => {
                c.say(4, format!("{} of {}: {}: too hot, cooling down", k + 1, plans.len(), p.name));
                c.set_load(0.0, 0.0)?;
                c.air(&units)?;
                // `air` ends just below the limit, and the next load starts before `watch` looks.
                c.wait(45.0)?;
            }
        }
        done(t);
    }
    c.set_load(0.0, 0.0)
}

/// Where the temperatures of a hold are heading, from the hold alone. One exponential was up to 2 °C off in real
/// recordings, this 0.5 °C.
fn heading(line: &[Sample], run: &Run, roles: &[Role]) -> Result<[f32; 2], String> {
    // The load and its readings need a moment to start. The share of the threads is of no use here.
    let start = line.first().map_or(0.0, |s| s.t) + 3.0;
    let line: Vec<Sample> = line.iter().filter(|s| s.t >= start).map(|s| Sample { share: 1.0, ..s.clone() }).collect();
    let (th, _) = Thermal::fit_line(&[line], roles, None)?;
    let (c, g) = th.temps(run.p_cpu, run.p_gpu, &run.speeds);
    Ok([c.clamp(run.cpu - REACH_C, run.cpu + REACH_C), g.clamp(run.gpu - REACH_C, run.gpu + REACH_C)])
}

fn judge(c: &mut Cal, m: &Model, units: &[Unit], run: Run, noise: Option<[f32; 2]>) -> R<Seen> {
    let roles: Vec<Role> = units.iter().map(|u| u.role).collect();
    let settled = heading(&c.line, &run, &roles).map_err(Stop::Failed)?;
    let (cpu, card) = m.thermal.temps(run.p_cpu, run.p_gpu, &run.speeds);
    Ok(Seen { watts: [run.p_cpu, run.p_gpu], last: [run.cpu, run.gpu], settled, model: [cpu, card], noise })
}

fn percents(t: &Trial) -> String {
    t.percent.iter().map(|p| format!("{p:.0}")).collect::<Vec<_>>().join(" ")
}

/// Written before the run.
fn forecasts(m: &Model, trials: &[Trial]) -> String {
    let ids: Vec<&str> = m.fans.iter().map(|f| f.id.as_str()).collect();
    let mut o = format!("Forecasts of the saved model, made before any load. Fans: {}\n\n", ids.join(" "));
    let _ = writeln!(o, "{:26}{:>8}{:>8}   fans %", "", "CPU C", "GPU C");
    for t in trials {
        let _ = writeln!(o, "{:26}{:8.1}{:8.1}   {}", t.name, t.said[0], t.said[1], percents(t));
    }
    o
}

/// The comparison. Errors are the model less the PC: minus means hotter than the model thinks.
fn report(trials: &[Trial]) -> String {
    let mut o = String::from(
        "The saved model against the PC. `model` is for the measured watts and speeds. Errors are model less PC, so minus\nmeans that the PC is hotter than the model thinks. Noise is dB over the quiet room.\n\n",
    );
    let _ = writeln!(
        o,
        "{:26}{:>11}{:>15}{:>15}{:>15}{:>15}   noise, model   fans %",
        "", "watts", "last 20 s", "settles at", "model", "error"
    );
    let pair = |v: [f32; 2]| format!("{:.1} / {:.1}", v[0], v[1]);
    for t in trials {
        let Some(s) = &t.seen else {
            let _ = writeln!(o, "{:26}too hot, cut short (forecast {})   {}", t.name, pair(t.said), percents(t));
            continue;
        };
        let off = s.off();
        let _ = writeln!(
            o,
            "{:26}{:>11}{:>15}{:>15}{:>15}{:>15}   {:12}   {}",
            t.name,
            format!("{:.0} + {:.0}", s.watts[0], s.watts[1]),
            pair(s.last),
            pair(s.settled),
            pair(s.model),
            format!("{:+.1} / {:+.1}", off[0], off[1]),
            s.noise.map_or("-".into(), |n| format!("{:+.1}, {:+.1}", n[0], n[1])),
            percents(t)
        );
    }
    let seen: Vec<&Seen> = trials.iter().filter_map(|t| t.seen.as_ref()).collect();
    if seen.is_empty() {
        return o;
    }
    let n = seen.len() as f32;
    o.push('\n');
    for (i, who) in ["CPU", "GPU"].into_iter().enumerate() {
        let e: Vec<f32> = seen.iter().map(|s| s.off()[i]).collect();
        let good = e.iter().filter(|e| e.abs() <= GOOD_C).count();
        let _ = writeln!(
            o,
            "{who}: on average {:+.1} C, typically {:.1} C off, at worst {:.1} C, within {GOOD_C:.0} C in {good} of {}",
            e.iter().sum::<f32>() / n,
            (e.iter().map(|e| e * e).sum::<f32>() / n).sqrt(),
            e.iter().fold(0.0f32, |a, e| a.max(e.abs())),
            seen.len()
        );
    }
    let e: Vec<f32> = seen.iter().filter_map(|s| s.noise).map(|n| n[1] - n[0]).collect();
    if !e.is_empty() {
        let k = e.len() as f32;
        let _ = writeln!(
            o,
            "Noise: on average {:+.1} dB, typically {:.1} dB off, in {} holds",
            e.iter().sum::<f32>() / k,
            (e.iter().map(|e| e * e).sum::<f32>() / k).sqrt(),
            e.len()
        );
    }
    o
}

/// `cpu`: only the CPU's holds.
pub fn run(dir: &str, cpu: bool) -> i32 {
    let dir = Path::new(dir);
    let Ok(log) = fs::create_dir_all(dir).and_then(|()| File::create(dir.join("log.txt"))) else { return 3 };
    let _ = fs::remove_file(dir.join("stop"));
    let log = RefCell::new(log);
    let result = take_over().and_then(|one| {
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        let r = session(dir, &log, if cpu { &CPU_PLANS } else { &PLANS });
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        let _ = unsafe { CloseHandle(one) };
        r
    });
    let _ = writeln!(log.borrow_mut(), "RESULT: {result:?}");
    if let Err(e) = &result {
        // The holds before it are still good.
        let said = fs::read_to_string(dir.join("result.txt")).unwrap_or_default();
        let _ = fs::write(dir.join("result.txt"), format!("STOPPED: {e}\n\n{said}"));
    }
    if shell::elevated() {
        let _ = std::env::current_exe().map(|exe| Command::new(exe).spawn());
    }
    i32::from(result.is_err())
}

fn session(dir: &Path, log: &RefCell<File>, plans: &[Plan]) -> Res<()> {
    let data = shell::data_dir()?;
    let text = fs::read_to_string(data.join("model.toml")).map_err(|e| format!("calibrate first: {e}"))?;
    let m: Model = toml::from_str(&text).map_err(|e| format!("model.toml: {e}"))?;
    let cfg = Config::load(&data.join("config.toml"))?;
    for old in ["result.txt", "forecast.txt"] {
        let _ = fs::remove_file(dir.join(old));
    }
    // The model that was judged, as the next calibration replaces it.
    fs::write(dir.join("model.toml"), &text).map_err(|e| e.to_string())?;
    let mic = audio::list().unwrap_or_default().into_iter().find(|m| m.refuse.is_none());
    let _ = writeln!(log.borrow_mut(), "mic: {mic:?}");
    let mut hw = Real::open_with_note(data.join("held.txt"));
    let mut rig = LiveRig::new(&mut hw, mic.map(|m| m.id));
    let (t0, mut last) = (Instant::now(), 0);
    let mut progress = |p: &Progress, s: &Snapshot| {
        let now = t0.elapsed().as_secs();
        if now > last {
            last = now;
            let done = p.done * 100.0;
            let _ = writeln!(log.borrow_mut(), "{now}\t{done:.0}%\t{}\t{}\t- dB\t{}", p.step, p.text, line(s));
        }
        !dir.join("stop").exists()
    };
    let wrote = RefCell::new(Ok(()));
    let mut told = |t: &[Trial]| *wrote.borrow_mut() = fs::write(dir.join("forecast.txt"), forecasts(&m, t));
    let mut all: Vec<Trial> = vec![];
    let mut done = |t: &Trial| {
        all.push(t.clone());
        // After each hold, so that a stop loses at most one.
        let r = fs::write(dir.join("result.txt"), report(&all));
        let _ = writeln!(log.borrow_mut(), "HOLD {t:?} {r:?}");
    };
    let r = validate(&mut rig, plans, &cfg, &m, &mut progress, &mut told, &mut done);
    wrote.into_inner().map_err(|e| format!("forecast.txt: {e}"))?;
    match r {
        Ok(()) => Ok(()),
        Err(Stop::User) => Err("stopped by the user".into()),
        Err(Stop::Failed(e)) => Err(e),
    }
}

/// Reads only. Ends by itself after 6 hours.
pub fn log(dir: &str) -> i32 {
    let dir = Path::new(dir);
    let Ok(mut log) = fs::create_dir_all(dir).and_then(|()| File::create(dir.join("log.txt"))) else { return 3 };
    let _ = fs::remove_file(dir.join("stop"));
    let mut hw = Real::open();
    let _ = writeln!(log, "problems: {:?}", hw.problems);
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(6 * 3600) && !dir.join("stop").exists() {
        if writeln!(log, "{}\t-\t-\tuse\t- dB\t{}", t0.elapsed().as_secs(), line(&hw.read())).is_err() {
            return 1;
        }
        thread::sleep(Duration::from_secs(1));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn calibrated(seed: u64) -> (Sim, Report) {
        let mut sim = Sim::new(seed);
        let mut rig = SimRig::new(&mut sim, false);
        let rep = super::super::run(&mut rig, &Config::default(), &mut |_, _| true).unwrap();
        (sim, rep)
    }

    fn all_back(sim: &mut Sim) {
        assert!(sim.read().fans.iter().all(|f| f.mode == Mode::Firmware), "a fan was not given back");
    }

    #[test]
    fn holds_every_plan_and_finds_the_true_temperatures() {
        let (mut sim, rep) = calibrated(7);
        let mut early = vec![];
        let mut seen = vec![];
        let mut loads = vec![];
        let mut rig = SimRig::new(&mut sim, false);
        let r = validate(
            &mut rig,
            &PLANS,
            &rep.config,
            &rep.model,
            &mut |_, s| {
                loads.push(s.gpu_watts.unwrap_or(0.0));
                true
            },
            &mut |t| early = t.to_vec(),
            &mut |t| seen.push(t.clone()),
        );
        assert_eq!(r, Ok(()));
        all_back(&mut sim);
        assert_eq!((early.len(), seen.len()), (PLANS.len(), PLANS.len()));
        assert!(early.iter().all(|t| t.seen.is_none()), "the forecasts come first");
        for (t, e) in seen.iter().zip(&early) {
            assert_eq!((t.said, &t.percent), (e.said, &e.percent), "a forecast was changed afterwards");
        }
        // The GPU really had loads in between.
        assert!(loads.iter().any(|w| (40.0..60.0).contains(w)) && loads.iter().any(|w| (70.0..85.0).contains(w)));
        // What it finds is what the simulated PC settles at, whatever the model thinks.
        for t in &seen {
            let s = t.seen.as_ref().unwrap_or_else(|| panic!("{} was cut short", t.name));
            let rpm = |id: &str| {
                let i = rep.model.fans.iter().position(|f| group_key(&f.id) == group_key(id)).unwrap();
                rep.model.fans[i].rpm(t.percent[i])
            };
            let rpms: Vec<f32> = sim.read().fans.iter().filter(|f| f.rpm.is_some()).map(|f| rpm(&f.id)).collect();
            let (c, g) = sim.truth(s.watts[0], s.watts[1], &rpms);
            let off = [s.settled[0] - c, s.settled[1] - g];
            assert!(off.iter().all(|o| o.abs() < 2.5), "{}: found {:?}, true {c:.1} / {g:.1}", t.name, s.settled);
            assert!(s.noise.is_some());
        }
        let text = report(&seen);
        assert!(text.contains("CPU: on average") && text.contains("Noise: on average"), "{text}");
        println!("{}\n{text}", forecasts(&rep.model, &early));
    }

    #[test]
    fn stops_cleanly_and_keeps_what_it_has() {
        let (mut sim, rep) = calibrated(8);
        let (mut n, mut ticks) = (0, 0);
        let mut rig = SimRig::new(&mut sim, false);
        let r = validate(
            &mut rig,
            &PLANS,
            &rep.config,
            &rep.model,
            &mut |_, _| {
                ticks += 1;
                ticks < 1000
            },
            &mut |_| {},
            &mut |_| n += 1,
        );
        assert_eq!(r, Err(Stop::User));
        assert!(n >= 1);
        all_back(&mut sim);
    }

    #[test]
    fn cpu_holds_change_one_thing_at_a_time() {
        for w in CPU_PLANS.windows(2) {
            assert!((w[0].load[0] != w[1].load[0]) ^ (w[0].cpu != w[1].cpu), "{}", w[1].name);
        }
        let (mut sim, rep) = calibrated(7);
        let mut n = 0;
        let mut rig = SimRig::new(&mut sim, false);
        let r = validate(&mut rig, &CPU_PLANS, &rep.config, &rep.model, &mut |_, _| true, &mut |_| {}, &mut |t| {
            n += usize::from(t.seen.is_some());
        });
        assert_eq!((r, n), (Ok(()), CPU_PLANS.len()));
        all_back(&mut sim);
    }

    /// A PC whose CPU makes far more heat at full load than the model knows.
    struct Hot<'a>(SimRig<'a>);

    impl Rig for Hot<'_> {
        fn hw(&mut self) -> &mut dyn Hw {
            self.0.hw()
        }
        fn wait(&mut self, seconds: f32) {
            self.0.wait(seconds);
        }
        fn listen(&mut self, seconds: f32) -> Res<()> {
            self.0.listen(seconds)
        }
        fn heard(&mut self) -> Option<Res<Vec<f32>>> {
            self.0.heard()
        }
        fn load(&mut self, cpu: f32, gpu: f32) -> Res<()> {
            self.0.load(cpu, gpu)?;
            if cpu >= 1.0 {
                self.0.sim.load(130.0, 10.0 + 95.0 * gpu);
            }
            Ok(())
        }
        fn extend(&mut self) -> Res<bool> {
            self.0.extend()
        }
    }

    #[test]
    fn a_hot_hold_is_cut_short_and_the_rest_goes_on() {
        let (mut sim, rep) = calibrated(7);
        let (mut seen, mut top, mut limit) = (vec![], 0.0f32, 0.0);
        let mut rig = Hot(SimRig::new(&mut sim, false));
        let mut watch = |_: &Progress, s: &Snapshot| {
            (top, limit) = (top.max(temp(s, "cpu").unwrap()), s.limit("cpu"));
            true
        };
        let r =
            validate(&mut rig, &PLANS, &rep.config, &rep.model, &mut watch, &mut |_| {}, &mut |t| seen.push(t.clone()));
        assert_eq!(r, Ok(()));
        assert!(top < limit, "{top}");
        for (p, t) in PLANS.iter().zip(&seen) {
            assert_eq!(t.seen.is_none(), p.load[0] >= 1.0, "{}", p.name);
        }
        assert_eq!(seen.len(), PLANS.len());
        assert!(report(&seen).contains("too hot, cut short"));
        all_back(&mut sim);
    }

    #[test]
    fn hot_forecasts_get_faster_fans() {
        let (_, rep) = calibrated(7);
        let p = &PLANS[8];
        let (slow, _) = prepare(p, &rep.model, [200.0, 200.0]);
        let (fast, said) = prepare(p, &rep.model, [78.0, 75.0]);
        assert!(slow.iter().zip(&fast).all(|(s, f)| s <= f) && slow != fast);
        assert!(said[0] <= 70.0 || fast.iter().all(|&f| f == 100.0), "{said:?} {fast:?}");
    }
}
