//! The control thread: owns the hardware, runs `Control` every second, follows the running programs.

use crate::{
    calibrate::{self, Found, LiveRig, Next, Progress, Report, Rig, SimRig, Stop},
    config::{Config, Role},
    control::{Control, Status},
    hw::{Hw, Real, sim::Sim},
    model::Model,
    shell,
};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex, MutexGuard,
        mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError, channel},
    },
    thread::{JoinHandle, spawn},
    time::{Duration, Instant},
};
use windows::Win32::System::Power::{ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState};

const TICK: Duration = Duration::from_secs(1);
/// How often to look at the running programs, in ticks.
const PROCESSES: u32 = 5;

enum Cmd {
    Configure(Box<Config>, Option<Box<Model>>),
    /// Gives all fans back, then answers.
    Pause(Sender<()>),
    Resume,
    /// With this microphone, or without sound.
    Calibrate(Option<String>),
    StopCalibration,
    DismissCalibration,
    Check,
    /// One fan at full speed, for this many seconds after the last change.
    Spin(String, f32),
}

/// What the window and the tray show.
#[derive(Clone, Debug, Default)]
pub struct Shared {
    pub status: Status,
    /// The profile in force, which a running program may have chosen.
    pub profile: String,
    /// rpm only watches: paused by the user, or another fan program is running.
    pub idle: bool,
    /// `None` when no calibration was started, or its result was dealt with.
    pub calibration: Option<Calibration>,
    /// The fan check and the spin. `None` when none was started, or its result was dismissed.
    pub setup: Option<Setup>,
}

#[derive(Clone, Debug)]
pub enum Calibration {
    Running(Progress),
    Done(Arc<Report>),
    /// Why it stopped, for the user.
    Failed(String),
}

#[allow(dead_code)] // until the window uses it
#[derive(Clone, Debug)]
pub enum Setup {
    Checking(Progress),
    Found(Arc<Vec<Found>>),
    Spinning {
        fan: String,
        left: f32,
    },
    /// Why it stopped, for the user.
    Failed(String),
}

/// Dropping it gives the fans back and ends the thread.
pub struct App {
    tx: Option<Sender<Cmd>>,
    shared: Arc<Mutex<Shared>>,
    thread: Option<JoinHandle<()>>,
}

impl App {
    /// `note` is where to remember the fans that rpm holds, see `Real::open_with_note`. `None` runs on a
    /// simulated PC and touches no hardware.
    pub fn start(cfg: Config, model: Option<Model>, note: Option<PathBuf>) -> Self {
        let (tx, rx) = channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let out = shared.clone();
        // The hardware handles must be opened and dropped on the thread that uses them.
        let thread = spawn(move || run(cfg, model, note, &rx, &out));
        Self { tx: Some(tx), shared, thread: Some(thread) }
    }

    /// Takes effect within a second.
    pub fn configure(&self, cfg: &Config, model: Option<&Model>) {
        self.send(Cmd::Configure(Box::new(cfg.clone()), model.cloned().map(Box::new)));
    }

    /// Returns when the fans are back with the firmware, or after 3 s. For sleep, logoff and the tray menu.
    pub fn pause(&self) {
        let (tx, rx) = channel();
        self.send(Cmd::Pause(tx));
        let _ = rx.recv_timeout(Duration::from_secs(3));
    }

    pub fn resume(&self) {
        self.send(Cmd::Resume);
    }

    pub fn calibrate(&self, mic: Option<String>) {
        self.send(Cmd::Calibrate(mic));
    }

    /// Also ends a fan check or a spin.
    pub fn stop_calibration(&self) {
        self.send(Cmd::StopCalibration);
    }

    pub fn dismiss_calibration(&self) {
        self.send(Cmd::DismissCalibration);
    }

    /// Finds the fans. The result comes as `Setup::Found`.
    #[allow(dead_code)] // until the window uses it
    pub fn check_fans(&self) {
        self.send(Cmd::Check);
    }

    /// Runs `fan` at full speed and the others quietly. See `calibrate::spin`.
    #[allow(dead_code)] // until the window uses it
    pub fn spin(&self, fan: &str, seconds: f32) {
        self.send(Cmd::Spin(fan.into(), seconds));
    }

    pub fn shared(&self) -> Shared {
        let mut s = lock(&self.shared).clone();
        if self.thread.as_ref().is_none_or(JoinHandle::is_finished) {
            s.idle = true;
            s.status.alerts.push("rpm stopped controlling the fans. Please restart it.".into());
        }
        s
    }

    fn send(&self, c: Cmd) {
        // Fails only when the thread is gone, which `shared` reports.
        let _ = self.tx.as_ref().map(|tx| tx.send(c));
    }
}

impl Drop for App {
    fn drop(&mut self) {
        self.tx = None;
        let _ = self.thread.take().map(JoinHandle::join);
    }
}

fn lock(m: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

enum Pc {
    Real(Box<Real>),
    Sim(Box<Sim>),
}

fn open(note: &Option<PathBuf>) -> Pc {
    match note {
        Some(n) => Pc::Real(Box::new(Real::open_with_note(n.clone()))),
        None => Pc::Sim(Box::new(Sim::new(1))),
    }
}

fn run(mut cfg: Config, mut model: Option<Model>, note: Option<PathBuf>, rx: &Receiver<Cmd>, out: &Mutex<Shared>) {
    let mut pc = open(&note);
    let mut active = cfg.active.clone();
    let mut control = Control::new(&cfg, model.as_ref());
    let (mut paused, mut rival) = (false, None);
    let (mut calibration, mut setup) = (None, None);
    let (mut last, mut next) = (Instant::now(), Instant::now());
    for n in 0u32.. {
        // Commands first, then one tick when it is due.
        loop {
            match rx.recv_timeout(next.saturating_duration_since(Instant::now())) {
                Ok(Cmd::Configure(c, m)) => {
                    (cfg, model) = (*c, m.map(|m| *m));
                    active = pick(&cfg, &shell::processes().unwrap_or_default()).into();
                    control.configure(&with_active(&cfg, &active), model.as_ref());
                }
                Ok(Cmd::Pause(done)) => {
                    paused = true;
                    give_back(&mut control, &mut pc);
                    let _ = done.send(());
                }
                Ok(Cmd::Resume) if paused => {
                    paused = false;
                    if let Pc::Real(old) = pc {
                        // Handles may be dead after a sleep. The old value goes first, it gives back what it holds.
                        drop(old);
                        pc = open(&note);
                    }
                }
                Ok(Cmd::Resume | Cmd::StopCalibration) => {}
                Ok(Cmd::DismissCalibration) => {
                    calibration = None;
                    setup = None;
                }
                Ok(Cmd::Calibrate(mic)) => {
                    give_back(&mut control, &mut pc);
                    let j = job(&mut pc, mic, false, rx, out, |rig, w| {
                        calibrate::run(rig, &cfg, &mut |p, snap| {
                            let (p, snap) = (p.clone(), snap.clone());
                            matches!(
                                w.tick(false, |s| {
                                    s.status.snapshot = snap;
                                    s.calibration = Some(Calibration::Running(p));
                                }),
                                Next::Go
                            )
                        })
                    });
                    let (outcome, interrupted) = j.outcome();
                    calibration = match outcome {
                        Ok(r) => r.map(|r| Calibration::Done(Arc::new(r))),
                        Err(e) => Some(Calibration::Failed(e)),
                    };
                    apply_interrupted(interrupted, &mut paused, &mut cfg, &mut model, &mut control, &active);
                    (last, next) = (Instant::now(), Instant::now());
                }
                Ok(Cmd::Check) => {
                    give_back(&mut control, &mut pc);
                    let j = job(&mut pc, None, false, rx, out, |rig, w| {
                        calibrate::check(rig, &cfg, &mut |p, snap| {
                            let (p, snap) = (p.clone(), snap.clone());
                            matches!(
                                w.tick(false, |s| {
                                    s.status.snapshot = snap;
                                    s.setup = Some(Setup::Checking(p));
                                }),
                                Next::Go
                            )
                        })
                    });
                    let (outcome, interrupted) = j.outcome();
                    setup = match outcome {
                        Ok(found) => found.map(|f| Setup::Found(Arc::new(f))),
                        Err(e) => Some(Setup::Failed(e)),
                    };
                    apply_interrupted(interrupted, &mut paused, &mut cfg, &mut model, &mut control, &active);
                    (last, next) = (Instant::now(), Instant::now());
                }
                Ok(Cmd::Spin(fan, seconds)) => {
                    give_back(&mut control, &mut pc);
                    // However the spin ends, the window goes back to the check's result it had before.
                    let before = setup.clone();
                    let mut shown = fan.clone();
                    // A pump may be slow by now. The check saw its top speed, so it counts as one here.
                    let mut safe = cfg.clone();
                    if let Some(Setup::Found(found)) = &setup {
                        mark_pumps(&mut safe, found);
                    }
                    let j = job(&mut pc, None, true, rx, out, |rig, w| {
                        calibrate::spin(rig, &safe, &fan, seconds, &mut |left, snap| {
                            let answer = w.tick(true, |s| {
                                s.status.snapshot = snap.clone();
                                s.setup = Some(Setup::Spinning { fan: shown.clone(), left });
                            });
                            if let Next::To(id) = &answer
                                && snap.fans.iter().any(|f| f.id == *id)
                            {
                                shown = id.clone();
                            }
                            answer
                        })
                    });
                    let (outcome, interrupted) = j.outcome();
                    setup = match outcome {
                        Ok(_) => before,
                        Err(e) => Some(Setup::Failed(e)),
                    };
                    apply_interrupted(interrupted, &mut paused, &mut cfg, &mut model, &mut control, &active);
                    (last, next) = (Instant::now(), Instant::now());
                }
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return give_back(&mut control, &mut pc),
            }
        }
        // After a sleep or a stall, go on from now instead of catching up.
        next = (next + TICK).max(Instant::now());
        if n.is_multiple_of(PROCESSES) {
            let names = shell::processes().unwrap_or_default();
            let now = if note.is_none() { None } else { shell::rival(&names) };
            if now.is_some() && rival.is_none() {
                give_back(&mut control, &mut pc);
            }
            rival = now;
            let want = pick(&cfg, &names);
            if want != active {
                active = want.into();
                control.configure(&with_active(&cfg, &active), model.as_ref());
            }
        }
        let dt = last.elapsed().as_secs_f32();
        last = Instant::now();
        let idle = paused || rival.is_some();
        let mut status = match &mut pc {
            _ if idle => Status { snapshot: hw(&mut pc).read(), ..Default::default() },
            Pc::Real(r) => control.tick(&mut **r, dt),
            Pc::Sim(s) => control.tick(&mut **s, dt),
        };
        if idle && let Err(e) = hw(&mut pc).beat() {
            status.alerts.push(e);
        }
        match &mut pc {
            Pc::Real(r) => status.alerts.extend(r.problems.iter().cloned()),
            Pc::Sim(s) => s.advance(dt),
        }
        if let Some(r) = &rival {
            status.alerts.push(format!("{r} is running, so rpm only watches."));
        }
        *lock(out) =
            Shared { status, profile: active.clone(), idle, calibration: calibration.clone(), setup: setup.clone() };
    }
}

/// What a job left behind: its result, and what else came in and ended it.
struct Job<T> {
    result: Result<T, Stop>,
    /// A rival fan program started.
    rival: Option<String>,
    interrupted: Option<Cmd>,
}

impl<T> Job<T> {
    /// `Ok(None)`: the user stopped it. Otherwise the result, or why it did not finish. Also the command that ended it.
    fn outcome(self) -> (Result<Option<T>, String>, Option<Cmd>) {
        let r = match (self.result, self.rival) {
            (Ok(t), _) => Ok(Some(t)),
            (Err(Stop::Failed(e)), _) => Err(e),
            (_, Some(app)) => Err(format!("{app} is running. Close it and try again.")),
            (Err(Stop::User), None) if matches!(self.interrupted, Some(Cmd::Pause(_))) => {
                Err("The PC went to sleep or rpm was paused.".into())
            }
            (Err(Stop::User), None) => Ok(None),
        };
        (r, self.interrupted)
    }
}

/// What a job watches twice a second: rival programs and the commands that come in while it runs.
struct Watch<'a> {
    rx: &'a Receiver<Cmd>,
    out: &'a Mutex<Shared>,
    /// Real hardware, where rival programs matter.
    real: bool,
    n: u32,
    rival: Option<String>,
    /// A pause or a new configuration. Done after the job ends.
    interrupted: Option<Cmd>,
}

impl Watch<'_> {
    /// Called with what the job shows now. `Go` carries on. `To` only for a spin, when a `Spin` command came in.
    fn tick(&mut self, spin: bool, show: impl FnOnce(&mut Shared)) -> Next {
        show(&mut lock(self.out));
        self.n += 1;
        if self.real && self.n % (2 * PROCESSES) == 1 {
            self.rival = shell::processes().ok().and_then(|p| shell::rival(&p));
        }
        let next = match self.rx.try_recv() {
            Ok(Cmd::Spin(fan, _)) if spin => Next::To(fan),
            Ok(Cmd::Resume | Cmd::DismissCalibration | Cmd::Calibrate(_) | Cmd::Check | Cmd::Spin(..))
            | Err(TryRecvError::Empty) => Next::Go,
            Ok(Cmd::StopCalibration) | Err(TryRecvError::Disconnected) => Next::Stop,
            Ok(c) => {
                self.interrupted = Some(c);
                Next::Stop
            }
        };
        if self.rival.is_some() { Next::Stop } else { next }
    }
}

/// Runs `work` with the fans for itself. Calibration, the check and the spin all go through here, so they give the
/// fans back and keep the PC awake in the same way. `real_time` is for the simulated PC only.
fn job<T>(
    pc: &mut Pc,
    mic: Option<String>,
    real_time: bool,
    rx: &Receiver<Cmd>,
    out: &Mutex<Shared>,
    work: impl FnOnce(&mut dyn Rig, &mut Watch<'_>) -> Result<T, Stop>,
) -> Job<T> {
    let mut w = Watch { rx, out, real: matches!(pc, Pc::Real(_)), n: 0, rival: None, interrupted: None };
    let (mut live, mut sim);
    let rig: &mut dyn Rig = match pc {
        Pc::Real(r) => {
            live = LiveRig::new(&mut **r, mic);
            &mut live
        }
        Pc::Sim(s) => {
            sim = SimRig::new(s, real_time);
            &mut sim
        }
    };
    // Nobody touches the mouse for half an hour, and the PC must not fall asleep.
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
    let result = work(rig, &mut w);
    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    Job { result, rival: w.rival, interrupted: w.interrupted }
}

/// What may be a pump is never slowed down like a case fan.
fn mark_pumps(cfg: &mut Config, found: &[Found]) {
    for f in cfg.fans.iter_mut().filter(|f| f.role == Role::Case) {
        if found.iter().any(|x| x.pump && x.id == f.id) {
            f.role = Role::Unknown;
        }
    }
}

/// A pause or a new configuration that ended a job is done now, as if it had come in while idle.
fn apply_interrupted(
    interrupted: Option<Cmd>,
    paused: &mut bool,
    cfg: &mut Config,
    model: &mut Option<Model>,
    control: &mut Control,
    active: &str,
) {
    match interrupted {
        Some(Cmd::Pause(done)) => {
            *paused = true;
            let _ = done.send(());
        }
        Some(Cmd::Configure(c, m)) => {
            (*cfg, *model) = (*c, m.map(|m| *m));
            control.configure(&with_active(cfg, active), model.as_ref());
        }
        _ => {}
    }
}

fn hw(pc: &mut Pc) -> &mut dyn Hw {
    match pc {
        Pc::Real(r) => &mut **r,
        Pc::Sim(s) => &mut **s,
    }
}

fn give_back(control: &mut Control, pc: &mut Pc) {
    // Retried because another program can hold the bus for a moment. The watchdog is the last resort.
    for _ in 0..5 {
        if control.release(hw(pc)).is_ok() {
            return;
        }
    }
}

/// The first profile with a running program wins, else the user's choice.
fn pick<'a>(cfg: &'a Config, running: &[String]) -> &'a str {
    let runs = |app: &String| running.iter().any(|r| r.eq_ignore_ascii_case(app));
    cfg.profiles.iter().find(|p| p.apps.iter().any(runs)).map_or(&cfg.active, |p| &p.name)
}

fn with_active(cfg: &Config, active: &str) -> Config {
    Config { active: active.into(), ..cfg.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn running_program_picks_the_profile() {
        let mut cfg = Config::default();
        cfg.profiles[2].apps = vec!["Game.exe".into()];
        assert_eq!(pick(&cfg, &["explorer.exe".into()]), "Balanced");
        assert_eq!(pick(&cfg, &["explorer.exe".into(), "game.EXE".into()]), "Gaming");
    }

    #[test]
    fn calibrates_the_simulated_pc_and_stops_for_a_pause() {
        let app = App::start(Config::default(), None, None);
        let wait = |what: &str, ok: &dyn Fn(&Shared) -> bool| {
            let t = Instant::now();
            while !ok(&app.shared()) {
                assert!(t.elapsed() < Duration::from_secs(60), "no {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        app.calibrate(None);
        wait("progress", &|s| matches!(s.calibration, Some(Calibration::Running(_))));
        app.pause();
        wait("pause", &|s| s.idle && matches!(s.calibration, Some(Calibration::Failed(_))));
        app.resume();
        app.dismiss_calibration();
        wait("dismissal", &|s| !s.idle && s.calibration.is_none());
        app.calibrate(None);
        wait("report", &|s| matches!(s.calibration, Some(Calibration::Done(_))));
        let Some(Calibration::Done(r)) = app.shared().calibration else { unreachable!() };
        app.configure(&r.config, Some(&r.model));
        app.dismiss_calibration();
        wait("control", &|s| s.calibration.is_none() && s.status.snapshot.fans.iter().any(|f| f.duty.is_some()));
    }

    #[test]
    fn a_pump_found_by_the_check_is_not_a_case_fan() {
        use crate::config::FanCfg;
        let fan = |id: &str, role| FanCfg {
            id: id.into(),
            name: id.into(),
            role,
            min: 0.0,
            max: 100.0,
            start: 0.0,
            stop: 0.0,
        };
        let mut cfg =
            Config { fans: vec![fan("a", Role::Case), fan("b", Role::Case), fan("c", Role::Cpu)], ..Config::default() };
        let found =
            ["a", "c"].map(|id| Found { id: id.into(), name: id.into(), max_rpm: 4800.0, reacts: true, pump: true });
        mark_pumps(&mut cfg, &found);
        assert_eq!(cfg.fans.iter().map(|f| f.role).collect::<Vec<_>>(), [Role::Unknown, Role::Case, Role::Cpu]);
    }

    /// Waits, for at most a minute, until the window shows what `ok` wants.
    fn until(app: &App, what: &str, ok: impl Fn(&Shared) -> bool) {
        let t = Instant::now();
        while !ok(&app.shared()) {
            assert!(t.elapsed() < Duration::from_secs(60), "no {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn finds_and_spins_fans_and_a_pause_gives_them_back() {
        use crate::hw::Mode;
        let app = App::start(Config::default(), None, None);
        app.check_fans();
        until(&app, "the fans", |s| matches!(s.setup, Some(Setup::Found(_))));
        let Some(Setup::Found(found)) = app.shared().setup else { unreachable!() };
        let ids: Vec<&str> = found.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(ids, ["nvml0/0", "ite/0", "ite/1", "ite/2", "ite/3", "ite/4"]);

        app.spin("ite/3", 60.0);
        until(&app, "the spin", |s| matches!(&s.setup, Some(Setup::Spinning { fan, .. }) if fan == "ite/3"));
        // A second spin moves on to the other fan, without a new check.
        app.spin("ite/1", 60.0);
        until(&app, "the move", |s| matches!(&s.setup, Some(Setup::Spinning { fan, .. }) if fan == "ite/1"));
        app.stop_calibration();
        until(&app, "the result again", |s| matches!(s.setup, Some(Setup::Found(_))));
        app.dismiss_calibration();
        until(&app, "nothing", |s| s.setup.is_none());

        // A pause during a spin gives the fans back within 3 s, and the pause stays in force.
        app.check_fans();
        until(&app, "the fans again", |s| matches!(s.setup, Some(Setup::Found(_))));
        app.spin("ite/3", 60.0);
        until(&app, "the spin", |s| matches!(s.setup, Some(Setup::Spinning { .. })));
        let t = Instant::now();
        app.pause();
        assert!(t.elapsed() < Duration::from_secs(3), "pause took {:?}", t.elapsed());
        until(&app, "idle", |s| s.idle);
        let s = app.shared();
        assert!(s.status.snapshot.fans.iter().all(|f| f.mode == Mode::Firmware), "{:?}", s.status.snapshot.fans);
        assert!(!matches!(s.setup, Some(Setup::Spinning { .. })));

        // A check still works while paused.
        app.check_fans();
        until(&app, "a check while paused", |s| matches!(s.setup, Some(Setup::Found(_))));
        assert!(app.shared().idle);
        app.resume();
        app.dismiss_calibration();

        // And a calibration afterwards still works.
        app.calibrate(None);
        until(&app, "the report", |s| matches!(s.calibration, Some(Calibration::Done(_))));
    }

    #[test]
    fn controls_pauses_and_resumes_in_real_time() {
        use crate::{config::Drive, hw::Mode};
        let mut cfg = Config::default();
        cfg.profiles[1].fans = [("ite/3".to_string(), Drive::Manual(60.0))].into();
        let app = App::start(cfg, None, None);
        let mode_is = |want: Mode| {
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(8) {
                if app.shared().status.snapshot.fans.iter().any(|f| f.id == "ite/3" && f.mode == want) {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            false
        };
        assert!(mode_is(Mode::Software));
        app.pause();
        assert!(mode_is(Mode::Firmware));
        assert!(app.shared().idle);
        app.resume();
        assert!(mode_is(Mode::Software));
        assert_eq!(app.shared().profile, "Balanced");
    }
}
