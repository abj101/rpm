//! The control thread: owns the hardware, runs `Control` every second, follows the running programs.

use crate::{
    calibrate::{self, LiveRig, Progress, Report, Rig, SimRig, Stop},
    config::Config,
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
}

#[derive(Clone, Debug)]
pub enum Calibration {
    Running(Progress),
    Done(Arc<Report>),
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

    pub fn stop_calibration(&self) {
        self.send(Cmd::StopCalibration);
    }

    pub fn dismiss_calibration(&self) {
        self.send(Cmd::DismissCalibration);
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
    let mut calibration = None;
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
                Ok(Cmd::DismissCalibration) => calibration = None,
                Ok(Cmd::Calibrate(mic)) => {
                    give_back(&mut control, &mut pc);
                    let c = calibrate(&cfg, &mut pc, mic, rx, out);
                    calibration = c.result;
                    match c.interrupted {
                        Some(Cmd::Pause(done)) => {
                            paused = true;
                            let _ = done.send(());
                        }
                        Some(Cmd::Configure(c, m)) => {
                            (cfg, model) = (*c, m.map(|m| *m));
                            control.configure(&with_active(&cfg, &active), model.as_ref());
                        }
                        _ => {}
                    }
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
        *lock(out) = Shared { status, profile: active.clone(), idle, calibration: calibration.clone() };
    }
}

struct Calibrated {
    /// `None` if the user stopped it.
    result: Option<Calibration>,
    /// What else came in and stopped it. Still to be done.
    interrupted: Option<Cmd>,
}

/// The whole calibration. It has the fans for itself, so the control loop waits until it is over.
fn calibrate(cfg: &Config, pc: &mut Pc, mic: Option<String>, rx: &Receiver<Cmd>, out: &Mutex<Shared>) -> Calibrated {
    let (mut live, mut sim);
    let real = matches!(pc, Pc::Real(_));
    let rig: &mut dyn Rig = match pc {
        Pc::Real(r) => {
            live = LiveRig::new(&mut **r, mic);
            &mut live
        }
        Pc::Sim(s) => {
            sim = SimRig::new(s, false);
            &mut sim
        }
    };
    let (mut interrupted, mut rival) = (None, None);
    let mut n = 0;
    // Nobody touches the mouse for a quarter of an hour, and the PC must not fall asleep.
    unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
    let result = calibrate::run(rig, cfg, &mut |p, snapshot| {
        {
            let mut s = lock(out);
            s.status.snapshot = snapshot.clone();
            s.calibration = Some(Calibration::Running(p.clone()));
        }
        n += 1;
        if real && n % (2 * PROCESSES) == 1 {
            rival = shell::processes().ok().and_then(|p| shell::rival(&p));
        }
        match rx.try_recv() {
            Ok(Cmd::Resume | Cmd::DismissCalibration | Cmd::Calibrate(_)) | Err(TryRecvError::Empty) => rival.is_none(),
            Ok(Cmd::StopCalibration) | Err(TryRecvError::Disconnected) => false,
            Ok(c) => {
                interrupted = Some(c);
                false
            }
        }
    });
    unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    let result = match (result, rival) {
        (Ok(r), _) => Some(Calibration::Done(Arc::new(r))),
        (Err(Stop::Failed(e)), _) => Some(Calibration::Failed(e)),
        (_, Some(app)) => Some(Calibration::Failed(format!("{app} is running. Close it and try again."))),
        (Err(Stop::User), None) if matches!(interrupted, Some(Cmd::Pause(_))) => {
            Some(Calibration::Failed("The PC went to sleep or rpm was paused.".into()))
        }
        (Err(Stop::User), None) => None,
    };
    Calibrated { result, interrupted }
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
