//! One-click calibration: what to do in which order.

use crate::{
    audio::Capture,
    config::{Config, Drive, FanCfg, Profile, Role},
    dsp,
    hw::{Fan, Hw, Mode, Res, Snapshot, sim::Sim},
    limits,
    load::Load,
    model::{FanModel, Model, NoiseLaw, Run, Sample, Thermal},
    optimize, unmix,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
};

pub mod validate;

/// The PC as calibration sees it. Nothing here may block for more than about 0.5 s, because the fans need
/// a `beat` every second and the limits need checking all the time, also while recording.
pub trait Rig {
    fn hw(&mut self) -> &mut dyn Hw;
    /// Lets this much time pass, at most 0.5 s.
    fn wait(&mut self, seconds: f32);
    /// Starts recording. Fails at once if there is no usable microphone.
    fn listen(&mut self, seconds: f32) -> Res<()>;
    /// The recording, once it is complete. `None` while it is still running.
    fn heard(&mut self) -> Option<Res<Vec<f32>>>;
    /// Starts a load of this share of all CPU threads and of the GPU's time (0-1 each), or changes it. `(0.0, 0.0)`
    /// stops all load before it returns. Starting may take some seconds; the watts in `Snapshot` show the real heat.
    fn load(&mut self, cpu: f32, gpu: f32) -> Res<()>;
    /// Allows the load one more second. Call only right after the limits were checked. False while it is starting.
    fn extend(&mut self) -> Res<bool>;
}

/// For the progress panel, about twice a second.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    /// 1-5, as in the table of section 5.4, and what is happening in plain words.
    pub step: u8,
    pub text: String,
    /// 0-1 over the whole run.
    pub done: f32,
    pub seconds_left: f32,
    /// dB above the room, from the last recording.
    pub level: Option<f32>,
}

/// What one fan does, for the report. Both at the Balanced speeds for full load.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: String,
    pub name: String,
    /// dB above the room if it ran alone. `None`: inaudible here (less than 3 dB), or the mic was not usable.
    pub noise: Option<f32>,
    /// How many degrees hotter the CPU and GPU would get with this fan at its lowest allowed speed.
    pub cooling: [f32; 2],
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub model: Model,
    /// The given config with `fans` measured and the drives of every profile replaced. Passes `Config::check`.
    pub config: Config,
    pub rows: Vec<Row>,
    /// Predicted and measured `[cpu, gpu]` in the final check.
    pub check: [[f32; 2]; 2],
    /// Things the user should know, one sentence each: throbbing, unusable mic, odd fans.
    pub notes: Vec<String>,
}

impl Report {
    /// Writes the model and the config into this folder.
    pub fn save(&self, dir: &Path) -> Res<()> {
        let text = toml::to_string(&self.model).map_err(|e| e.to_string())?;
        std::fs::write(dir.join("model.toml"), text).map_err(|e| e.to_string())?;
        self.config.save(&dir.join("config.toml"))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stop {
    /// `progress` returned false.
    User,
    /// Why it gave up, for the user.
    Failed(String),
}

/// Runs the whole sequence, about 10 minutes. `progress` returns false to stop. Whatever happens, also on a panic,
/// the load is off and every fan is back with the firmware when this returns.
/// A panic inside `progress` (or anywhere else) is turned into `Stop::Failed` after the fans are released.
pub fn run(
    rig: &mut dyn Rig,
    cfg: &Config,
    progress: &mut dyn FnMut(&Progress, &Snapshot) -> bool,
) -> Result<Report, Stop> {
    guarded(rig, progress, |c| plan(c, cfg))
}

/// A fan that the quick check found.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub id: String,   // first fan of its group: a graphics card with two fans is one entry
    pub name: String, // from the config if listed, else as preflight names it
    pub max_rpm: f32,
    /// It follows its duty. Otherwise it stays under the firmware.
    pub reacts: bool,
    /// So fast that it may be a pump.
    pub pump: bool,
}

/// What a spin does next, answered twice a second.
#[derive(Clone, Debug, PartialEq)]
pub enum Next {
    Go,
    To(String),
    Stop,
}

/// Every fan to 100 %, then to 50 %. No load, no microphone, under a minute. Never stops a fan.
pub fn check(
    rig: &mut dyn Rig,
    cfg: &Config,
    progress: &mut dyn FnMut(&Progress, &Snapshot) -> bool,
) -> Result<Vec<Found>, Stop> {
    guarded(rig, progress, |c| quick(c, cfg))
}

/// Runs one fan at 100 % and stops the others, so that the user can find it. `next` is asked twice a second, with the
/// seconds left, and can move on to another fan without giving the fans back in between. Ends by itself `seconds` after
/// the last change.
pub fn spin(
    rig: &mut dyn Rig,
    cfg: &Config,
    fan: &str,
    seconds: f32,
    next: &mut dyn FnMut(f32, &Snapshot) -> Next,
) -> Result<(), Stop> {
    let seconds = if seconds.is_finite() { seconds.clamp(1.0, 60.0) } else { 10.0 };
    let (left, answer) = (Cell::new(seconds), RefCell::new(Next::Go));
    // The progress of `tick` only keeps time here: `spin_run` acts on the answer after each tick.
    let mut progress = |_: &Progress, snap: &Snapshot| {
        let a = next(left.get(), snap);
        let go = a != Next::Stop;
        *answer.borrow_mut() = a;
        go
    };
    guarded(rig, &mut progress, |c| spin_run(c, cfg, fan, seconds, &left, &answer))
}

/// Runs `body` with the fans for itself, and gives them back however it ends: a stop, an error, a limit or a panic
/// (which becomes `Stop::Failed`). Shared by calibration, the check and the spin.
fn guarded<T>(
    rig: &mut dyn Rig,
    progress: &mut dyn FnMut(&Progress, &Snapshot) -> bool,
    body: impl FnOnce(&mut Cal) -> R<T>,
) -> R<T> {
    let mut c = Cal::new(rig, progress);
    let result = match catch_unwind(AssertUnwindSafe(|| body(&mut c))) {
        Ok(r) => r,
        Err(p) => Err(Stop::Failed(format!("calibration crashed: {}", panic_text(&p)))),
    };
    c.finish(matches!(result, Err(Stop::Failed(_))));
    result
}

fn panic_text(p: &Box<dyn std::any::Any + Send>) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "unknown error".into())
}

/// The simulated PC. Runs as fast as it can compute; `real_time` makes `wait` sleep as well.
pub struct SimRig<'a> {
    pub sim: &'a mut Sim,
    pub real_time: bool,
    // Private: the recording in progress, the finished one, and the load's deadline.
    rec: Vec<f32>,
    rec_left: f32,
    done: Option<Vec<f32>>,
    load_on: bool,
    since_extend: f32,
    dead: bool,
}

/// The real PC: `audio::Capture` on a thread of its own, `load::Load` started on a helper thread.
type MicPipe = (Sender<f32>, Receiver<Res<Vec<f32>>>);

pub struct LiveRig<'a> {
    hw: &'a mut dyn Hw,
    mic_id: Option<String>,
    /// Created on the first `listen`. The thread owns the COM objects of `Capture`.
    mic: Option<MicPipe>,
    pending: bool,
    /// Load starts still running on helpers. A stale one is dropped as soon as it arrives.
    starting: Vec<(Receiver<Res<Load>>, bool)>,
    load: Option<Load>,
    load_err: Option<String>,
}

impl<'a> LiveRig<'a> {
    /// `mic` is an `audio::Mic::id`. `None` means calibrate without sound.
    pub fn new(hw: &'a mut dyn Hw, mic: Option<String>) -> Self {
        Self { hw, mic_id: mic, mic: None, pending: false, starting: Vec::new(), load: None, load_err: None }
    }

    /// Picks up finished load starts. Never blocks.
    fn pick_up(&mut self) {
        for (rx, stale) in std::mem::take(&mut self.starting) {
            match rx.try_recv() {
                Ok(Ok(load)) if !stale => self.load = Some(load),
                Ok(Err(e)) if !stale => self.load_err = Some(e),
                Ok(_) => {}
                Err(TryRecvError::Empty) => self.starting.push((rx, stale)),
                Err(TryRecvError::Disconnected) if !stale => self.load_err = Some("load thread ended".into()),
                Err(TryRecvError::Disconnected) => {}
            }
        }
    }
}

/// Owns the microphone on its own thread. Opens it at the first recording, not before.
fn mic_thread(id: String, secs: Receiver<f32>, out: Sender<Res<Vec<f32>>>) {
    let mut cap: Option<Capture> = None;
    while let Ok(seconds) = secs.recv() {
        if cap.is_none() {
            match Capture::open(&id) {
                Ok(c) => cap = Some(c),
                Err(e) => {
                    let _ = out.send(Err(e));
                    continue;
                }
            }
        }
        let r = cap.as_mut().map_or(Err("no microphone".into()), |c| c.record(seconds));
        if out.send(r).is_err() {
            break;
        }
    }
}

impl Rig for LiveRig<'_> {
    fn hw(&mut self) -> &mut dyn Hw {
        self.hw
    }

    fn wait(&mut self, seconds: f32) {
        self.pick_up();
        std::thread::sleep(std::time::Duration::from_secs_f32(seconds));
    }

    fn listen(&mut self, seconds: f32) -> Res<()> {
        let id = self.mic_id.clone().ok_or("no microphone chosen")?;
        if self.mic.is_none() {
            let (secs_tx, secs_rx) = mpsc::channel();
            let (out_tx, out_rx) = mpsc::channel();
            thread::spawn(move || mic_thread(id, secs_rx, out_tx));
            self.mic = Some((secs_tx, out_rx));
        }
        let (tx, _) = self.mic.as_ref().unwrap();
        tx.send(seconds).map_err(|_| "microphone thread ended")?;
        self.pending = true;
        Ok(())
    }

    fn heard(&mut self) -> Option<Res<Vec<f32>>> {
        if !self.pending {
            return None;
        }
        let (_, rx) = self.mic.as_ref()?;
        match rx.try_recv() {
            Ok(r) => {
                self.pending = false;
                Some(r)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                self.pending = false;
                Some(Err("microphone thread ended".into()))
            }
        }
    }

    fn load(&mut self, cpu: f32, gpu: f32) -> Res<()> {
        // The old load goes first, and any start still in flight may not leave a load behind.
        self.load = None;
        self.load_err = None;
        for s in &mut self.starting {
            s.1 = true;
        }
        if cpu <= 0.0 && gpu <= 0.0 {
            return Ok(());
        }
        let threads = if cpu > 0.0 {
            let n = std::thread::available_parallelism().map_or(1, |n| n.get());
            ((cpu.min(1.0) * n as f32).round() as usize).max(1)
        } else {
            0
        };
        // Starting may block while the GPU sets up, so it runs on a helper.
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ = tx.send(Load::start(threads, gpu));
        });
        self.starting.push((rx, false));
        Ok(())
    }

    fn extend(&mut self) -> Res<bool> {
        self.pick_up();
        if let Some(e) = &self.load_err {
            return Err(e.clone());
        }
        match &self.load {
            Some(l) => l.extend().map(|()| true),
            None => Ok(false),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// State shared by all steps. Every wait goes through `tick`.

type R<T> = Result<T, Stop>;
/// Recordings of all fans at 100% and at 50%. `None` without a usable microphone.
type Loud = Option<[Vec<f32>; 2]>;

const TICK_S: f32 = 0.5;
/// Sensors with an abort limit, and their labels. A reading at or above `Snapshot::limit` stops the run.
const LIMITS: [(&str, &str); 3] = [("cpu", "CPU"), ("gpu0", "GPU"), ("vrm", "VRM")];
/// A limit sensor without a reading for this long stops the run.
const SENSOR_LOST_S: f32 = 2.0;
/// A fan that should turn but reads 0 RPM this long is stalled.
const STALL_S: f32 = 8.0;
/// Time a fan needs to follow a new duty before we check it, and how long a mismatch may last.
const SETTLE_S: f32 = 3.0;
const DRIFT_S: f32 = 3.0;
/// Failed hardware calls in a row before the run gives up.
const HW_TRIES: u32 = 3;
/// Recordings that may fail in a row before the run goes on without sound.
const MIC_TRIES: u32 = 4;
/// Fans that are still changing speed after this are measured as they are.
const STEADY_MAX_S: f32 = 25.0;
/// After a limit abort: fans at 100% until both temperatures are below these, or the time is up.
const COOL_CPU_C: f32 = 75.0;
const COOL_GPU_C: f32 = 70.0;
const COOL_MAX_S: f32 = 60.0;
const RELEASE_TRIES: u32 = 20;
/// Length of the steps in seconds, for the progress bar: everything but the wave, and the wave per group.
const FIXED_S: f32 = 430.0;
const GROUP_S: f32 = WAVE_STEP_S;
/// This far below the limits that abort, a cooling run stops early and is repeated with less heat or more air.
const HOT_MARGIN_C: f32 = 3.0;
const LEAST_SHARE: f32 = 0.25;
/// Lowest duty for CPU, pump and unknown fans, and for the GPU, which the card refuses below.
const FLOOR_PCT: f32 = 20.0;
const GPU_FLOOR_PCT: f32 = 30.0;
/// The search for the lowest speed of case fans starts here, in these steps.
const CASE_LOW_PCT: f32 = 25.0;
const STOP_STEP_PCT: f32 = 4.0;
/// Starts any fan from a standstill.
const KICK_PCT: f32 = 60.0;
/// Length of a recording. The level of steady noise then repeats within about 0.2 dB.
const LISTEN_S: f32 = 4.0;
/// The wave: each fan in turn gets these duties, one step after the fan before it, so that up to three are heard at
/// once. The microphone listens three times a step, also while the speeds change.
const WAVE: [f32; 3] = [100.0, 62.0, 40.0];
const WAVE_GPU: [f32; 3] = [100.0, 60.0, 30.0];
const WAVE_STEP_S: f32 = 10.0;
const WAVE_LISTEN_S: f32 = 3.0;
/// The level of the recordings may be this far from that of the fans that were found in them.
const WAVE_OFF_DB: f32 = 2.0;
/// The heat test: share of the CPU's threads, GPU, whether the coolers and the case fans are fast, and seconds. Nothing
/// settles, the fit follows it all. 220 s of this told the temperatures of later 7 minute holds to about 3 °C.
const HEAT: [(f32, f32, bool, bool, f32); 4] =
    [(1.0, 1.0, false, false, 60.0), (1.0, 1.0, false, true, 40.0), (0.5, 0.0, false, false, 45.0), (0.25, 1.0, true, false, 35.0)];
const FAST_PCT: [f32; 3] = [80.0, 65.0, 50.0];
/// Length of the check of the new curves.
const CHECK_S: f32 = 90.0;
/// The check listens this long with the load on, and again this long after it stopped, at the same fan speeds.
const CHECK_LISTEN_S: f32 = 2.0 * LISTEN_S;
const LOAD_OFF_S: f32 = 5.0;
/// The PC must be this much louder with the load on before the report blames something other than the fans.
const LOAD_NOISE_DB: f32 = 2.0;
/// Room level used without a microphone (a guess on the same scale as the fans).
const NO_MIC_ROOM_DB: f32 = 30.0;
/// Fallback watts when the PC does not report them, as the plan says.
const FALLBACK_W: [f32; 2] = [75.0, 105.0];
const IDLE_W: [f32; 2] = [30.0, 10.0];
const GPU_IDLE_MAX_W: f32 = 15.0;

/// Case fans are slower than this. A faster one may be a pump, which must never stop.
const PUMP_RPM: f32 = 3500.0;

/// What calibration knows about one fan group while it runs.
#[derive(Clone, Debug)]
struct Unit {
    /// The first fan of the group; the model uses its id.
    id: String,
    name: String,
    role: Role,
    /// Every fan that takes this duty, the leader first.
    members: Vec<String>,
    /// Filled in while measuring.
    map: Vec<[f32; 2]>,
    max_rpm: f32,
    start: f32,
    stop: f32,
    /// `[rpm, dB]` of the fan alone, from recordings clearly above the room.
    pts: Vec<[f32; 2]>,
}

impl Unit {
    /// A steady speed at this duty takes the place of what the map said near it. The full speed stays.
    fn saw(&mut self, pct: f32, rpm: f32) {
        let Some(&[to, high]) = self.map.last() else { return };
        if pct <= 0.0 || rpm <= 0.0 || pct >= to - 1.0 || rpm >= high {
            return;
        }
        let [from, low] = self.map[0];
        self.map.retain(|p| p[0] == to || (p[0] - pct).abs() > 3.0 && (p[0] < pct) == (p[1] < rpm));
        self.map.push([pct, rpm]);
        // Without this the map would start at `pct`.
        if from < pct - 1.0 {
            self.map.retain(|p| p[0] != from);
            self.map.push([from, if low < rpm { low } else { rpm * from / pct }]);
        }
        self.map.sort_by(|a, b| a[0].total_cmp(&b[0]));
    }
}

struct Held {
    duty: f32,
    set_at: f32,
    /// A fan that should turn at this duty. Not during the stop search.
    spins: bool,
    zero_since: Option<f32>,
    drift_since: Option<f32>,
}

/// State of one calibration run. Dropped after `finish`.
struct Cal<'a, 'b> {
    rig: &'a mut dyn Rig,
    progress: &'b mut dyn FnMut(&Progress, &Snapshot) -> bool,
    /// Simulated or real seconds since the start, summed from `tick`.
    now: f32,
    p: Progress,
    held: BTreeMap<String, Held>,
    /// Every fan we ever wrote to. Released at the end.
    touched: BTreeSet<String>,
    /// Required temperature sensors and the time since each last gave no reading.
    sensors: Vec<&'static str>,
    lost: BTreeMap<&'static str, f32>,
    notes: Vec<String>,
    snap: Snapshot,
    load: bool,
    /// The load is really running, not just starting.
    load_up: bool,
    /// Share of the CPU threads that full load uses, and that have work now.
    share: f32,
    cpu_on: f32,
    gpu_on: bool,
    /// Slow settings of the CPU and GPU fan in the heat test. A hot PC gets faster ones.
    low: [f32; 2],
    total: f32,
    /// Sum and count of the watts without load.
    idle: ([f32; 2], f32),
    /// Everything that happened since the last clear, with the speeds of these fans as parts of their fastest.
    line: Vec<Sample>,
    tops: Vec<(String, f32)>,
    /// Set by a temperature or sensor limit. Such a run cools down before the fans are released.
    limit_abort: bool,
}

fn fail<T>(msg: impl Into<String>) -> R<T> {
    Err(Stop::Failed(msg.into()))
}

fn temp(s: &Snapshot, id: &str) -> Option<f32> {
    s.temps.iter().find(|t| t.id == id).and_then(|t| t.celsius)
}

fn rpm_of(s: &Snapshot, id: &str) -> Option<f32> {
    s.fans.iter().find(|f| f.id == id).and_then(|f| f.rpm)
}

impl<'a, 'b> Cal<'a, 'b> {
    fn new(rig: &'a mut dyn Rig, progress: &'b mut dyn FnMut(&Progress, &Snapshot) -> bool) -> Self {
        Self {
            rig,
            progress,
            now: 0.0,
            p: Progress::default(),
            held: BTreeMap::new(),
            touched: BTreeSet::new(),
            sensors: Vec::new(),
            lost: BTreeMap::new(),
            notes: Vec::new(),
            snap: Snapshot::default(),
            load: false,
            load_up: false,
            share: 1.0,
            cpu_on: 0.0,
            gpu_on: false,
            low: [45.0, 35.0],
            total: FIXED_S + 6.0 * GROUP_S,
            idle: ([0.0; 2], 0.0),
            line: vec![],
            tops: vec![],
            limit_abort: false,
        }
    }

    fn note(&mut self, s: impl Into<String>) {
        self.notes.push(s.into());
    }

    /// Sets what the progress panel shows.
    fn say(&mut self, step: u8, text: impl Into<String>) {
        self.p.step = step;
        self.p.text = text.into();
    }

    /// The one place time passes during calibration: 0.5 s, then the checks, then extend and beat, then progress.
    fn tick(&mut self) -> R<()> {
        self.rig.wait(TICK_S);
        self.now += TICK_S;
        let snap = self.rig.hw().read();
        self.check(&snap)?;
        self.snap = snap;
        if self.load {
            match self.rig.extend() {
                Ok(up) => self.load_up = up,
                Err(e) => return self.heat_abort(format!("the load stopped: {e}")),
            }
        } else if let Some((c, g)) = self.snap.cpu_watts.zip(self.snap.gpu_watts) {
            self.idle = ([self.idle.0[0] + c, self.idle.0[1] + g], self.idle.1 + 1.0);
        }
        if self.load_up || !self.load {
            self.sample();
        }
        // After an error every fan is back with the firmware, so there is nothing left to measure.
        self.rig.hw().beat().or_else(|e| fail(format!("the fans were given back: {e}")))?;
        self.p.done = self.p.done.max((self.now / self.total).min(0.99));
        self.p.seconds_left = (self.total - self.now).max(5.0);
        if !(self.progress)(&self.p, &self.snap) {
            return Err(Stop::User);
        }
        Ok(())
    }

    /// Keeps this moment for the cooling model.
    fn sample(&mut self) {
        if self.tops.is_empty() {
            return;
        }
        let Some((c, g)) = temp(&self.snap, "cpu").zip(temp(&self.snap, "gpu0")) else { return };
        let mut watts = self.snap.cpu_watts.zip(self.snap.gpu_watts).map_or(FALLBACK_W, |(c, g)| [c, g]);
        if !self.gpu_on {
            watts[1] = watts[1].min(GPU_IDLE_MAX_W);
        }
        let speed = |(id, top): &(String, f32)| rpm_of(&self.snap, id).unwrap_or(0.0) / top.max(1.0);
        let speeds = self.tops.iter().map(speed).collect();
        self.line.push(Sample { t: self.now, watts, speeds, temps: [c, g], share: self.cpu_on });
    }

    /// Waits `secs` in ticks.
    fn wait(&mut self, secs: f32) -> R<()> {
        for _ in 0..(secs / TICK_S).round() as u32 {
            self.tick()?;
        }
        Ok(())
    }

    /// Waits until every fan has reached its speed. Real fans ramp: from 100% to 25% takes about 15 s.
    fn steady(&mut self) -> R<()> {
        let speeds = |s: &Snapshot| -> Vec<f32> { s.fans.iter().map(|f| f.rpm.unwrap_or(0.0)).collect() };
        self.wait(3.0)?;
        let t0 = self.now;
        while self.now - t0 < STEADY_MAX_S {
            let was = speeds(&self.snap);
            self.wait(2.0)?;
            if speeds(&self.snap).iter().zip(&was).all(|(n, w)| (n - w).abs() <= (0.01 * w).max(15.0)) {
                break;
            }
        }
        Ok(())
    }

    fn heat_abort<T>(&mut self, msg: String) -> R<T> {
        self.limit_abort = true;
        fail(msg)
    }

    fn check(&mut self, s: &Snapshot) -> R<()> {
        for (id, label) in LIMITS {
            let limit = s.limit(id);
            if !self.sensors.contains(&id) {
                continue;
            }
            match temp(s, id) {
                None => {
                    let since = *self.lost.entry(id).or_insert(self.now);
                    if self.now - since >= SENSOR_LOST_S {
                        return self.heat_abort(format!("the {label} sensor gives no reading (it was needed)"));
                    }
                }
                Some(t) => {
                    self.lost.remove(id);
                    if t >= limit {
                        return self.heat_abort(format!("the {label} reached {t:.0} C; the limit is {limit:.0} C"));
                    }
                }
            }
        }
        let ids: Vec<String> = self.held.keys().cloned().collect();
        for id in ids {
            let fan = s.fans.iter().find(|f| f.id == id);
            let h = self.held.get_mut(&id).unwrap();
            let Some(fan) = fan else { continue };
            // Another program took the fan if it is in software mode at another duty, or not in software mode.
            let taken = fan.mode != Mode::Software || fan.duty.is_none_or(|d| (d - h.duty).abs() > 3.0);
            if self.now >= h.set_at + SETTLE_S && taken {
                let since = *h.drift_since.get_or_insert(self.now);
                if self.now - since >= DRIFT_S {
                    return fail(format!("{id} is controlled by another program; close it and try again"));
                }
            } else {
                h.drift_since = None;
            }
            if h.spins && fan.rpm == Some(0.0) {
                let since = *h.zero_since.get_or_insert(self.now);
                if self.now - since >= STALL_S {
                    return fail(format!("{id} should turn at {:.0}% but reads 0 RPM", h.duty));
                }
            } else {
                h.zero_since = None;
            }
        }
        Ok(())
    }

    /// Writes one duty, retrying a failing write up to `HW_TRIES` times with time in between.
    fn set(&mut self, id: &str, pct: f32, spins: bool) -> R<()> {
        // Before the write: a failed one may have taken the fan already.
        self.touched.insert(id.into());
        let mut last = String::new();
        for attempt in 0..HW_TRIES {
            match self.rig.hw().set(id, pct) {
                Ok(()) => {
                    let h = Held { duty: pct, set_at: self.now, spins, zero_since: None, drift_since: None };
                    self.held.insert(id.into(), h);
                    return Ok(());
                }
                Err(e) => {
                    last = e;
                    if attempt + 1 < HW_TRIES {
                        self.tick()?;
                    }
                }
            }
        }
        fail(format!("could not set {id}: {last}"))
    }

    /// Gives the fans of a group back to the card or the firmware. `finish` tries again if that fails.
    fn give_back(&mut self, u: &Unit) {
        for id in &u.members {
            let _ = self.rig.hw().release(id);
            self.held.remove(id);
        }
    }

    /// Turns the load on or off. `cpu` is the share of all threads, `gpu` of its time.
    fn set_load(&mut self, cpu: f32, gpu: f32) -> R<()> {
        self.load = cpu > 0.0 || gpu > 0.0;
        (self.cpu_on, self.gpu_on) = (cpu, gpu > 0.0);
        match self.rig.load(cpu, gpu) {
            Ok(()) => Ok(()),
            Err(e) => fail(format!("could not start the test load: {e}")),
        }
    }

    /// Ends the run: load off first, then a cool-down after a limit abort, then every fan back to the firmware.
    fn finish(&mut self, failed: bool) {
        let _ = self.rig.load(0.0, 0.0);
        self.load = false;
        if failed && self.limit_abort {
            self.cool_down();
        }
        self.held.clear();
        for _ in 0..RELEASE_TRIES {
            self.touched.retain(|id| self.rig.hw().release(id).is_err());
            if self.touched.is_empty() {
                return;
            }
            // Without beats the watchdog would take this for a hung app.
            self.rig.wait(TICK_S);
            let _ = self.rig.hw().beat();
        }
    }

    /// Fans to 100% and beats, until both temperatures are low or the time is up.
    fn cool_down(&mut self) {
        for id in self.touched.clone() {
            let _ = self.rig.hw().set(&id, 100.0);
        }
        let mut t = 0.0;
        while t < COOL_MAX_S {
            self.rig.wait(TICK_S);
            t += TICK_S;
            let snap = self.rig.hw().read();
            if self.rig.hw().beat().is_err() {
                break;
            }
            let cpu = temp(&snap, "cpu").unwrap_or(f32::MAX);
            let gpu = temp(&snap, "gpu0").unwrap_or(0.0);
            if cpu < COOL_CPU_C && gpu < COOL_GPU_C {
                break;
            }
        }
    }
}

/// Whether two readings, 1 s apart, come from a fan that turns. A fan that barely moves gives no reading, or one
/// that jumps about far above what it can do.
fn turns([was, now]: [Option<f32>; 2], most: f32) -> bool {
    was.zip(now).is_some_and(|(w, n)| w > 0.0 && n > 0.0 && w <= most && n <= most && n > 0.8 * w && n < 2.0 * w)
}

/// Fan duty while other groups are measured. What may stop does: four case fans at 25% hid the quieter speeds of the
/// measured fan. 0 gives GPU fans back to the card.
fn quiet_pct(role: Role) -> f32 {
    match role {
        Role::Case | Role::Gpu => 0.0,
        Role::Cpu | Role::Pump | Role::Unknown => FLOOR_PCT,
    }
}

/// Lowest percent a fan takes at all, for the config (0 for fans that may stop).
fn config_min(role: Role) -> f32 {
    match role {
        Role::Case | Role::Gpu => 0.0,
        Role::Cpu | Role::Pump | Role::Unknown => FLOOR_PCT,
    }
}

/// Group key: the GPU fans of one card form one group ("/gpu-nvidia/0/control/1" and ".../2" are "/gpu-nvidia/0").
fn group_key(id: &str) -> String {
    if !crate::hw::is_gpu(id) {
        return id.to_string();
    }
    id.rsplit_once('/').map_or(id, |(card, _)| card).trim_end_matches("/control").to_string()
}

/// Starting from a list of fan ids, what each board fan does: its role and whether it reacts at all.
impl Cal<'_, '_> {
    /// Step 1: every fan with a readable RPM is nudged. Empty headers and fans that ignore the duty are left out.
    /// Also records all fans at 100% and 50% for `mic_check`.
    fn preflight(&mut self, cfg: &Config) -> R<(Vec<Unit>, Loud)> {
        let fans: Vec<Fan> = self.snap.fans.iter().filter(|f| f.rpm.is_some()).cloned().collect();
        // All at once, and slowly enough for a graphics card that has to start its fans first.
        let mut seen = Vec::new();
        let mut loud = Vec::new();
        for pct in [100.0, 50.0] {
            for f in &fans {
                self.set(&f.id, pct, false)?;
            }
            self.steady()?;
            seen.push(self.snap.clone());
            if loud.len() + 1 == seen.len() {
                loud.extend(self.record(LISTEN_S)?);
            }
        }
        let mut units: Vec<Unit> = Vec::new();
        for f in &fans {
            let listed = cfg.fans.iter().find(|c| c.id == f.id);
            let mut u = Unit {
                id: f.id.clone(),
                name: match listed {
                    Some(c) => c.name.clone(),
                    None if crate::hw::is_gpu(&f.id) => "GPU".into(),
                    None => f.name.clone(),
                },
                role: match listed {
                    Some(c) => c.role,
                    None if crate::hw::is_gpu(&f.id) => Role::Gpu,
                    None if crate::hw::is_cpu_fan(&f.name) => Role::Cpu,
                    None => Role::Case,
                },
                members: vec![f.id.clone()],
                map: Vec::new(),
                max_rpm: 0.0,
                start: 0.0,
                stop: 0.0,
                pts: Vec::new(),
            };
            let group = group_key(&f.id);
            if let Some(first) = units.iter_mut().find(|u| group_key(&u.id) == group) {
                first.members.push(f.id.clone());
                continue;
            }
            let [top, half] = [0, 1].map(|i| rpm_of(&seen[i], &f.id).unwrap_or(0.0));
            if top <= 0.0 {
                self.give_back(&u);
                continue; // empty header, no note
            }
            if (top - half).abs() < 0.05 * top {
                self.note(format!("{} does not respond to speed changes, so it stays under the firmware.", u.name));
                self.give_back(&u);
                continue;
            }
            u.max_rpm = top;
            if u.role == Role::Case && top > PUMP_RPM {
                u.role = Role::Unknown;
                self.note(format!("{} is very fast and may be a pump, so it is never stopped.", u.name));
            }
            units.push(u);
        }
        // More than 7 groups cannot be told apart in the short tests, so surplus case fans share one duty.
        while units.len() > 7 {
            let case: Vec<usize> = (0..units.len()).filter(|&i| units[i].role == Role::Case).collect();
            let [.., a, b] = case[..] else { return fail("too many fan groups to calibrate") };
            let extra = units.remove(b);
            self.note(format!(
                "{} and {} share one speed: the PC has more than 7 fan groups.",
                units[a].name, extra.name
            ));
            units[a].members.extend(extra.members);
        }
        if !units.iter().any(|u| u.role == Role::Cpu) {
            return fail("No CPU fan was found. Mark one as the CPU fan in My Rig: calibration needs it to model the CPU.");
        }
        if !units.iter().any(|u| u.role == Role::Gpu) {
            return fail("No GPU fan was found. Calibration needs the GPU fans to model the GPU.");
        }
        self.total = FIXED_S + GROUP_S * units.len() as f32;
        Ok((units, loud.try_into().ok()))
    }

    /// Sets every fan of the group to `pct`. A GPU fan below the card's lowest duty goes back to the card.
    fn hold(&mut self, u: &Unit, pct: f32, spins: bool) -> R<()> {
        if u.role == Role::Gpu && pct < GPU_FLOOR_PCT {
            self.give_back(u);
            return Ok(());
        }
        for m in &u.members {
            self.set(m, pct, spins)?;
        }
        Ok(())
    }

    /// Every group except those at `skip` goes to its quiet duty, and the GPU fans go back to the card. Waits
    /// until the fans have slowed down.
    fn quiet_others(&mut self, units: &[Unit], skip: &[usize]) -> R<()> {
        for (_, u) in units.iter().enumerate().filter(|(i, _)| !skip.contains(i)) {
            let pct = quiet_pct(u.role);
            self.hold(u, pct, pct > 0.0)?;
        }
        self.steady()
    }

    fn no_sound(&mut self, why: &str) {
        self.note(format!("Calibration went on without sound: {why}. The noise numbers are guesses."));
    }

    /// Records `secs` of sound while ticking. `None` if the mic is not usable (a note explains why).
    fn record(&mut self, secs: f32) -> R<Option<Vec<f32>>> {
        let mut why = String::new();
        // A busy PC may lose some samples, which is no reason to go on without sound.
        for _ in 0..MIC_TRIES {
            if let Err(e) = self.rig.listen(secs) {
                why = e;
                break;
            }
            let limit = self.now + secs + 10.0;
            let got = loop {
                match self.rig.heard() {
                    Some(r) => break Some(r),
                    None if self.now > limit => break None,
                    None => self.tick()?,
                }
            };
            match got {
                Some(Ok(v)) => return Ok(Some(v)),
                Some(Err(e)) => why = e,
                None => {
                    why = "the microphone did not answer".into();
                    break;
                }
            }
        }
        self.no_sound(why.trim_end_matches('.'));
        Ok(None)
    }

    /// Step 2: the quiet room, against all fans at 100% and 50% from step 1. Any problem means no sound at all, with a
    /// note. Also tells whether similar fans throb at equal settings.
    fn mic_check(&mut self, units: &[Unit], loud: Loud) -> R<Option<dsp::Spectrum>> {
        let Some([top, mid]) = &loud else { return Ok(None) };
        self.say(2, "Listening to the room");
        self.quiet_others(units, &[])?;
        let Some(room) = self.record(LISTEN_S)? else {
            return Ok(None);
        };
        let room_spec = dsp::Spectrum::of(&room);
        let room_db = room_spec.level();
        self.p.level = Some(dsp::Spectrum::of(top).level() - room_db);
        let mut problem = None;
        if dsp::clipped(mid) || dsp::clipped(top) {
            problem = Some("the microphone is too loud and clips");
        } else if dsp::per_second(top).first().zip(dsp::per_second(top).last()).is_some_and(|(a, b)| a - b > 3.0) {
            problem = Some("the microphone suppresses steady noise");
        } else if dsp::Spectrum::of(mid).level() - room_db < 3.0 {
            problem = Some("the fans are not clearly louder than the room");
        } else if dsp::Spectrum::of(top).level() - dsp::Spectrum::of(mid).level() < 3.0 {
            problem = Some("the microphone changes its volume by itself");
        }
        match problem {
            Some(p) => {
                self.no_sound(p);
                Ok(None)
            }
            None => {
                let case: Vec<f32> = units.iter().filter(|u| u.role == Role::Case).map(|u| u.max_rpm).collect();
                let alike = |a: f32, b: f32| (a - b).abs() < 0.1 * a.max(b);
                let similar = (0..case.len()).any(|i| case[..i].iter().any(|&b| alike(case[i], b)));
                if let Some((hz, _)) = dsp::beat(mid).filter(|(_, d)| similar && *d > 0.15) {
                    self.note(format!("Case fans throb together {hz:.1} times a second at equal settings."));
                }
                Ok(Some(room_spec))
            }
        }
    }

    /// Lowest duty at which each case fan keeps turning, all at once: down in steps until each one stops. Then they all
    /// turn again, a little faster than that.
    fn stops(&mut self, units: &mut [Unit]) -> R<()> {
        let case: Vec<usize> = (0..units.len()).filter(|&i| units[i].role == Role::Case).collect();
        // Lowest duty seen turning, and the speed there.
        let mut low: Vec<[f32; 2]> = units.iter().map(|u| u.map[0]).collect();
        let mut turning = case.clone();
        let mut d = CASE_LOW_PCT;
        while d >= STOP_STEP_PCT && !turning.is_empty() {
            for &i in &turning {
                self.hold(&units[i], d, false)?;
            }
            self.steady()?;
            let before = self.snap.clone();
            self.wait(1.0)?;
            let (on, off): (Vec<usize>, Vec<usize>) = turning.iter().partition(|&&i| {
                // Less duty cannot make it faster.
                let pair = [&before, &self.snap].map(|s| rpm_of(s, &units[i].id));
                turns(pair, 1.1 * low[i][1])
            });
            for &i in &on {
                low[i] = [d, rpm_of(&self.snap, &units[i].id).unwrap_or(0.0)];
                if d == CASE_LOW_PCT && low[i][1] < units[i].map[0][1] {
                    units[i].map.insert(0, low[i]);
                }
            }
            for &i in &off {
                self.hold(&units[i], KICK_PCT, false)?;
            }
            turning = on;
            d -= STOP_STEP_PCT;
        }
        for &i in &case {
            let u = &mut units[i];
            if low[i][0] < u.map[0][0] && low[i][1] < u.map[0][1] {
                u.map.insert(0, low[i]);
            }
            // `control` starts it with a kick, so this only has to be clearly above the stop.
            (u.stop, u.start) = (low[i][0], low[i][0] + STOP_STEP_PCT);
        }
        // The kick of the last one.
        self.wait(5.0)
    }

    /// Step 3: the speed and the sound of every fan, from a wave that goes through them all.
    fn wave(&mut self, units: &mut [Unit], room: &mut Option<dsp::Spectrum>) -> R<()> {
        self.say(3, "Listening to the fans");
        self.quiet_others(units, &[])?;
        let rpms = |s: &Snapshot, units: &[Unit]| -> Vec<f32> {
            units.iter().map(|u| rpm_of(s, &u.id).unwrap_or(0.0)).collect()
        };
        // From here on everything tells something about the cooling, the idle PC about the room above all.
        self.tops = units.iter().map(|u| (u.id.clone(), u.max_rpm)).collect();
        // What turns now is part of the room.
        let idle = rpms(&self.snap, units);
        for (u, &rpm) in units.iter_mut().zip(&idle) {
            if quiet_pct(u.role) > 0.0 {
                u.map.push([quiet_pct(u.role), rpm]);
            }
        }
        // The slow ones first: what comes late is heard next to fewer others.
        let mut order: Vec<usize> = (0..units.len()).collect();
        order.sort_by(|&a, &b| units[a].max_rpm.total_cmp(&units[b].max_rpm));
        let mut heard: Vec<unmix::Heard> = Vec::new();
        for step in 0..units.len() + WAVE.len() - 1 {
            let t0 = self.now;
            let mut on = Vec::new();
            for (k, &i) in order.iter().enumerate() {
                let u = &units[i];
                let wave = if u.role == Role::Gpu { WAVE_GPU } else { WAVE };
                match step.checked_sub(k).map(|s| wave.get(s)) {
                    Some(Some(&d)) => {
                        self.hold(u, d, true)?;
                        on.push((i, d));
                    }
                    Some(None) => self.hold(u, quiet_pct(u.role), quiet_pct(u.role) > 0.0)?,
                    None => {}
                }
            }
            while self.now - t0 < WAVE_STEP_S - 0.1 {
                let before = rpms(&self.snap, units);
                let Some(r) = room.as_ref() else {
                    self.tick()?;
                    continue;
                };
                let Some(s) = self.record(WAVE_LISTEN_S)? else {
                    *room = None;
                    continue;
                };
                let after = rpms(&self.snap, units);
                let s = dsp::Spectrum::of(&s);
                self.p.level = Some((s.level() - r.level()).max(0.0));
                // Speeds that change a lot within one recording say little.
                if before.iter().zip(&after).any(|(a, b)| a.max(*b) > 300.0 && (a - b).abs() > 0.3 * a.max(*b)) {
                    continue;
                }
                let rpm = (0..units.len()).map(|i| (before[i] + after[i]) / 2.0);
                let rpm = rpm.zip(&idle).map(|(r, i)| if r <= 1.15 * i || r < 100.0 { 0.0 } else { f64::from(r) });
                heard.push(unmix::Heard { power: s.bands(), rpm: rpm.collect() });
            }
            for (i, d) in on {
                let rpm = rpm_of(&self.snap, &units[i].id).unwrap_or(0.0);
                units[i].map.push([d, rpm]);
            }
        }
        for u in units.iter_mut() {
            // Its full speed is known, from a longer look.
            u.map.retain(|p| p[0] < 100.0 && p[1] < u.max_rpm);
            u.map.push([100.0, u.max_rpm]);
            u.map.sort_by(|a, b| a[0].total_cmp(&b[0]));
            // Keep only points that rise in both speed and RPM. A bad reading drops out.
            let mut kept: Vec<[f32; 2]> = Vec::new();
            for p in u.map.drain(..) {
                if p[1] > 0.0 && kept.last().is_none_or(|l| p[1] > l[1]) {
                    kept.push(p);
                }
            }
            if kept.len() < 2 {
                return fail(format!("{} did not show a steady speed at several duties", u.name));
            }
            // Case fans: `stops` refines these.
            (u.start, u.stop) =
                if u.role == Role::Gpu { (GPU_FLOOR_PCT, GPU_FLOOR_PCT) } else { (FLOOR_PCT, FLOOR_PCT) };
            u.max_rpm = kept.last().map_or(0.0, |p| p[1]);
            u.map = kept;
        }
        if let Some(r) = room.as_ref().filter(|_| !heard.is_empty()) {
            let (alone, off) = unmix::unmix(&heard, &r.bands());
            for (u, a) in units.iter_mut().zip(&alone) {
                u.pts = [0.4, 0.6, 0.8, 1.0].map(|s| s * u.max_rpm).map(|r| [r, a.db(f64::from(r)) as f32]).to_vec();
            }
            if off as f32 > WAVE_OFF_DB {
                self.note(format!("The room was not steady while the fans were heard, so their noise is only right to about {off:.0} dB."));
            }
            // Others drowned it out: a short listen to it alone.
            for i in (0..units.len()).filter(|&i| !alone[i].clear) {
                self.alone(units, i, r)?;
            }
        }
        Ok(())
    }

    /// Its noise at full speed with every other fan quiet. It moves what the wave said by the difference.
    fn alone(&mut self, units: &mut [Unit], i: usize, room: &dsp::Spectrum) -> R<()> {
        self.say(3, format!("Listening to {} alone", units[i].name));
        self.quiet_others(units, &[i])?;
        self.hold(&units[i], 100.0, true)?;
        self.steady()?;
        let rpm = rpm_of(&self.snap, &units[i].id).unwrap_or(0.0);
        let s = self.record(WAVE_LISTEN_S)?;
        let u = &units[i];
        self.hold(u, quiet_pct(u.role), quiet_pct(u.role) > 0.0)?;
        let room: f64 = room.bands().iter().sum();
        let over = s.map(|s| dsp::Spectrum::of(&s).bands().iter().sum::<f64>() - room);
        // At least 3 dB above the room, or it is too quiet to matter.
        if let (Some(over), Some(w)) = (over.filter(|&o| rpm > 0.0 && o >= room), NoiseLaw::fit(&u.pts)) {
            let shift = (10.0 * over.log10()) as f32 - (w.a + w.k * rpm.log10());
            units[i].pts.iter_mut().for_each(|p| p[1] += shift);
        }
        Ok(())
    }
}

impl Cal<'_, '_> {
    /// Full load, and a moment for its heat to settle.
    fn start_load(&mut self) -> R<()> {
        self.load_at(self.share, 1.0)
    }

    fn load_at(&mut self, cpu: f32, gpu: f32) -> R<()> {
        self.load_up = false;
        self.set_load(cpu, gpu)?;
        let t0 = self.now;
        while !self.load_up {
            if self.now - t0 > 30.0 {
                return fail("the test load did not start");
            }
            self.tick()?;
        }
        self.wait(8.0)
    }

    /// All fans at 100%, until a hot PC is cool enough for another run.
    fn air(&mut self, units: &[Unit]) -> R<()> {
        for u in units {
            self.hold(u, 100.0, true)?;
        }
        let t0 = self.now;
        while self.now - t0 < COOL_MAX_S
            && ["cpu", "gpu0"].iter().any(|id| temp(&self.snap, id).is_none_or(|t| t > self.snap.limit(id) - 10.0))
        {
            self.tick()?;
        }
        Ok(())
    }

    /// Holds these duties for a while and adds what happens to `line`. `None` if it got too hot and there is a way to
    /// make the next try cooler.
    fn watch(&mut self, units: &mut [Unit], duties: &[f32], secs: f32) -> R<Option<Run>> {
        for (u, &pct) in units.iter().zip(duties) {
            self.hold(u, pct, pct > 0.0)?;
        }
        let (t0, from) = (self.now, self.line.len());
        let mut too_hot = false;
        while self.now - t0 < secs - 1e-3 {
            self.tick()?;
            let hot = |id| temp(&self.snap, id).is_some_and(|c| c >= self.snap.limit(id) - HOT_MARGIN_C);
            if hot("cpu") && (self.low[0] < 85.0 || self.share > LEAST_SHARE) {
                if self.low[0] < 85.0 {
                    self.low[0] += 20.0;
                } else {
                    self.share = (self.share - 0.25).max(LEAST_SHARE);
                }
                too_hot = true;
                break;
            }
            if hot("gpu0") && self.low[1] < 85.0 {
                self.low[1] += 15.0;
                too_hot = true;
                break;
            }
        }
        // By now they turn at a steady speed, which the short sound test did not wait for.
        if self.now - t0 >= 15.0 {
            for (u, &pct) in units.iter_mut().zip(duties) {
                u.saw(pct, rpm_of(&self.snap, &u.id).unwrap_or(0.0));
            }
        }
        if too_hot {
            return Ok(None);
        }
        let line = &self.line[from..];
        if line.len() < 5 {
            return fail("the test load did not start");
        }
        if line.iter().all(|s| s.temps[0] == line[0].temps[0]) {
            return fail("the CPU sensor reads the same value for a whole run; it is stuck");
        }
        let mean = |v: &[Sample], f: &dyn Fn(&Sample) -> f32| v.iter().map(f).sum::<f32>() / v.len() as f32;
        let tail = &line[line.len().saturating_sub((20.0 / TICK_S) as usize)..];
        Ok(Some(Run {
            p_cpu: mean(line, &|s| s.watts[0]),
            p_gpu: mean(line, &|s| s.watts[1]),
            speeds: (0..units.len()).map(|i| mean(tail, &|s| s.speeds[i])).collect(),
            cpu: mean(tail, &|s| s.temps[0]),
            gpu: mean(tail, &|s| s.temps[1]),
        }))
    }

    /// Step 4: the heat test, with the search for the lowest speeds of the case fans while the PC warms up. Returns the
    /// idle and the full watts.
    fn heat(&mut self, units: &mut [Unit]) -> R<[[f32; 2]; 2]> {
        let (sum, n) = self.idle;
        let idle = if n > 0.0 {
            // ponytail: an RTX 4060 says 52 W at idle and cannot mean it, so no card is believed above this.
            [sum[0] / n, (sum[1] / n).min(GPU_IDLE_MAX_W)]
        } else {
            self.note("The PC does not report its power use, so typical values were used.");
            IDLE_W
        };
        self.say(4, "Heating the PC, and finding the lowest speeds of the case fans");
        let duties = |c: &Self, units: &[Unit], coolers: bool, case: bool| -> Vec<f32> {
            let of = |u: &Unit| match u.role {
                Role::Cpu if coolers => FAST_PCT[0],
                Role::Cpu => c.low[0],
                Role::Gpu if coolers => FAST_PCT[1],
                Role::Gpu => c.low[1],
                Role::Case if case => FAST_PCT[2].max(u.start),
                Role::Case => u.stop + 2.0,
                // May be a pump.
                Role::Pump | Role::Unknown => KICK_PCT,
            };
            units.iter().map(of).collect()
        };
        for (u, d) in units.iter().zip(duties(self, units, true, true)) {
            self.hold(u, d, true)?;
        }
        self.start_load()?;
        self.stops(units)?;
        let mut full = None;
        for (k, (cpu, gpu, coolers, case, secs)) in HEAT.into_iter().enumerate() {
            self.say(4, format!("Measuring the cooling: step {} of {}", k + 1, HEAT.len()));
            let share = |c: &Self| if cpu == 1.0 { c.share } else { cpu };
            let t0 = self.now;
            loop {
                if (self.cpu_on, self.gpu_on) != (share(self), gpu > 0.0) {
                    self.set_load(share(self), gpu)?;
                }
                // Nothing is lost when it got too hot: `line` has that too. It goes on with faster fans.
                let left = (secs - (self.now - t0)).max(25.0);
                let want = duties(self, units, coolers, case);
                if let Some(run) = self.watch(units, &want, left)? {
                    if cpu == 1.0 {
                        full = Some([run.p_cpu, run.p_gpu]);
                    }
                    break;
                }
                self.air(units)?;
            }
        }
        self.set_load(0.0, 0.0)?;
        if self.share < 1.0 {
            self.note(format!("The CPU got hot, so the test went down to {:.0}% of its load.", self.share * 100.0));
        }
        let full = full.unwrap_or(FALLBACK_W);
        Ok([idle, [0, 1].map(|i| full[i].max(idle[i]))])
    }
}

/// The model's fan for one group: its map and noise law. Which tones it makes cannot be told while several turn.
fn fan_model(u: &Unit, room: Option<f32>) -> FanModel {
    let noise = NoiseLaw::fit(&u.pts)
        // Without usable sound: 50 dB at full speed.
        .unwrap_or(NoiseLaw { a: room.unwrap_or(50.0) - 50.0 * u.max_rpm.max(1.0).log10(), k: 50.0 });
    FanModel {
        id: u.id.clone(),
        role: u.role,
        map: u.map.clone(),
        start: u.start,
        stop: u.stop,
        noise,
        tones: vec![],
        avoid: vec![],
        blades: None,
    }
}

/// The config with every profile solved for `heat`, and the calibrated fans written into it.
fn with_solutions(m: &Model, cfg: &Config, heat: optimize::Heat, units: &[Unit]) -> R<Config> {
    let mut out = cfg.clone();
    for p in &mut out.profiles {
        let sol = optimize::solve(m, p, heat).map_err(|e| Stop::Failed(format!("{}: {e}", p.name)))?;
        p.fans.extend(sol.drives);
        for u in units {
            for f in u.members.iter().skip(1) {
                p.fans.insert(f.clone(), Drive::Same { fan: u.id.clone(), offset: 0.0 });
            }
        }
    }
    let name = |id: &str, u: &Unit| cfg.fans.iter().find(|f| f.id == id).map_or(u.name.clone(), |f| f.name.clone());
    out.fans.retain(|f| !units.iter().any(|u| u.members.contains(&f.id)));
    for u in units {
        for id in &u.members {
            out.fans.push(FanCfg {
                id: id.clone(),
                name: name(id, u),
                role: u.role,
                min: config_min(u.role),
                max: 100.0,
                start: u.start,
                stop: u.stop,
            });
        }
    }
    out.check().map_err(|e| Stop::Failed(format!("the result is not a valid config: {e}")))?;
    Ok(out)
}

/// What the check heard, all in dB above the quiet room: with the load on, with it off at the same fan speeds, and what
/// the model expects of the fans. It tells noise of the graphics card or power supply from a wrong fan forecast.
fn noise_notes(name: &str, on: f32, off: f32, model: f32) -> Vec<String> {
    let mut notes = vec![format!(
        "{name} at full load: {on:+.1} dB over the quiet room, {off:+.1} dB with the load off at the same fan speeds, {model:+.1} dB expected."
    )];
    if on - off >= LOAD_NOISE_DB {
        notes.push(
            "Something other than the fans got louder under load, probably the graphics card or the power supply. No fan curve can remove that."
                .into(),
        );
    }
    notes
}

/// The profile that the check runs and the report is about.
fn main_profile(cfg: &Config) -> &Profile {
    let p = cfg.profiles.iter().find(|p| p.flat);
    p.or_else(|| cfg.profiles.iter().find(|p| p.name == cfg.active)).unwrap_or(&cfg.profiles[0])
}

/// The speeds of the main profile under full load in percent, what was measured there, and the noise in dB above the
/// room with the load on and off.
type Check = (Vec<f32>, Run, Option<[f32; 2]>);

/// Runs the main profile at the speeds where it settles under full load. `None` if it got too hot.
fn run_check(
    c: &mut Cal,
    m: &Model,
    cfg: &Config,
    units: &mut [Unit],
    heat: optimize::Heat,
    room: Option<f32>,
) -> R<Option<Check>> {
    let p = main_profile(cfg);
    let (_, _, pcts) = optimize::settle(m, &p.fans, heat.cpu[1], heat.gpu[1])
        .ok_or_else(|| Stop::Failed(format!("the curves of {} do not settle", p.name)))?;
    c.say(5, "Checking the new curves under load");
    for (u, &pct) in units.iter().zip(&pcts) {
        c.hold(u, pct, pct > 0.0)?;
    }
    c.line.clear();
    c.start_load()?;
    let Some(run) = c.watch(units, &pcts, CHECK_S)? else {
        c.set_load(0.0, 0.0)?;
        c.air(units)?;
        return Ok(None);
    };
    let on = if room.is_some() { c.record(CHECK_LISTEN_S)? } else { None };
    c.set_load(0.0, 0.0)?;
    let off = if on.is_some() {
        c.say(5, "Listening to the same fans without load");
        c.wait(LOAD_OFF_S)?;
        c.record(CHECK_LISTEN_S)?
    } else {
        None
    };
    let noise = room.zip(on).zip(off).map(|((room, on), off)| [on, off].map(|s| dsp::Spectrum::of(&s).level() - room));
    Ok(Some((pcts, run, noise)))
}

/// Step 5: fit, solve every profile, run the main one under full load and fit again with what that showed. Once more if
/// it was off by more than 3 °C, or got too hot.
fn solve_and_check(
    c: &mut Cal,
    cfg: &Config,
    units: &mut [Unit],
    room: Option<f32>,
    [idle, full]: [[f32; 2]; 2],
) -> R<Report> {
    c.say(5, "Working out the best curves");
    let roles: Vec<Role> = units.iter().map(|u| u.role).collect();
    let fit = |parts: &[Vec<Sample>]| {
        Thermal::fit_line(parts, &roles, None).map(|f| f.0).map_err(|e| Stop::Failed(format!("cooling model: {e}")))
    };
    let mut parts = vec![std::mem::take(&mut c.line)];
    let fans = |units: &[Unit]| units.iter().map(|u| fan_model(u, room)).collect::<Vec<_>>();
    let mut model =
        Model { room_db: room.unwrap_or(NO_MIC_ROOM_DB), heat: None, fans: fans(units), thermal: fit(&parts)? };
    let [cpu, gpu] = [0, 1].map(|i| [idle[i], full[i]]);
    let heat = optimize::Heat { cpu, gpu, limit: ["cpu", "gpu0"].map(|id| c.snap.limit(id)) };
    model.heat = Some([cpu, gpu]);
    let (mut again, mut hot) = (true, 0);
    let (check, pcts, noise) = loop {
        let out = with_solutions(&model, cfg, heat, units)?;
        let done = run_check(c, &model, &out, units, heat, room)?;
        parts.push(std::mem::take(&mut c.line));
        let Some((pcts, run, noise)) = done else {
            if hot == 2 {
                return fail("the new curves let the PC get too hot");
            }
            hot += 1;
            c.total += CHECK_S;
            model.thermal = fit(&parts)?;
            model.fans = fans(units);
            continue;
        };
        let said = model.thermal.temps(run.p_cpu, run.p_gpu, &run.speeds);
        model.thermal = fit(&parts)?;
        model.fans = fans(units);
        // Not the last reading: the PC was still getting warmer.
        let seen = model.thermal.temps(run.p_cpu, run.p_gpu, &run.speeds);
        let good = (said.0 - seen.0).abs() <= 3.0 && (said.1 - seen.1).abs() <= 3.0;
        if good || !again {
            if !good {
                c.note("The PC did not warm up as expected even after a correction. Watch the temperatures at first.");
            }
            break ([[said.0, said.1], [seen.0, seen.1]], pcts, noise);
        }
        again = false;
        c.total += CHECK_S;
    };
    let out = with_solutions(&model, cfg, heat, units)?;
    c.note(format!("Full load is {:.0}+{:.0} W.", full[0], full[1]));
    let (best_c, best_g) = model.thermal.temps(full[0], full[1], &vec![1.0; units.len()]);
    c.note(format!("All fans at 100%: CPU {best_c:.0}°, GPU {best_g:.0}°."));
    for p in &out.profiles {
        let Some((cpu, gpu, pcts)) = optimize::settle(&model, &p.fans, heat.cpu[1], heat.gpu[1]) else { continue };
        let db = room.map_or(String::new(), |r| format!(", {:+.0} dB", model.level(&pcts) - r));
        c.note(format!("{}: CPU {cpu:.0}°, GPU {gpu:.0}°{db}.", p.name));
    }
    if let Some(([on, off], room)) = noise.zip(room) {
        for n in noise_notes(&main_profile(&out).name, on, off, model.level(&pcts) - room) {
            c.note(n);
        }
    }
    let speed = |f: &FanModel, pct: f32| f.rpm(pct) / f.max_rpm();
    let at: Vec<f32> = model.fans.iter().zip(&pcts).map(|(f, &p)| speed(f, p)).collect();
    let (c0, g0) = model.thermal.temps(heat.cpu[1], heat.gpu[1], &at);
    let rows = units.iter().zip(&model.fans).enumerate().map(|(i, (u, f))| {
        let noise = f.db(f.rpm(pcts[i])).zip(room).map(|(d, room)| d - room).filter(|d| *d >= 3.0);
        let mut less = at.clone();
        less[i] = speed(f, u.stop).min(at[i]);
        let (c1, g1) = model.thermal.temps(heat.cpu[1], heat.gpu[1], &less);
        Row { id: u.id.clone(), name: u.name.clone(), noise, cooling: [c1 - c0, g1 - g0] }
    });
    Ok(Report { rows: rows.collect(), config: out, check, notes: Vec::new(), model })
}

/// Reads the PC and arms the temperature limits. The CPU sensor is required, the others are used when the PC has them.
fn arm(c: &mut Cal) -> R<()> {
    c.snap = c.rig.hw().read();
    if temp(&c.snap, "cpu").is_none() {
        return fail("The CPU temperature sensor gives no reading. Calibration needs it for its safety limit.");
    }
    c.sensors =
        ["cpu", "gpu0", "vrm"].into_iter().filter(|id| c.snap.temps.iter().any(|t| t.id == *id)).collect();
    Ok(())
}

/// Finds the fans of the PC. Empty headers are left out, and a fan that ignores its duty is listed with `reacts` false.
fn quick(c: &mut Cal, cfg: &Config) -> R<Vec<Found>> {
    arm(c)?;
    // Each step may wait for the speeds to settle, see `steady`.
    c.total = 2.0 * (3.0 + STEADY_MAX_S);
    c.say(1, "Looking for fans");
    let fans: Vec<Fan> = c.snap.fans.iter().filter(|f| f.rpm.is_some()).cloned().collect();
    let mut seen = Vec::new();
    for pct in [100.0, 50.0] {
        for f in &fans {
            c.set(&f.id, pct, false)?;
        }
        c.steady()?;
        seen.push(c.snap.clone());
    }
    let mut groups = BTreeSet::new();
    let mut found = Vec::new();
    for f in &fans {
        let group = group_key(&f.id);
        if groups.contains(&group) {
            continue;
        }
        let top = rpm_of(&seen[0], &f.id).unwrap_or(0.0);
        if top <= 0.0 {
            continue;
        }
        groups.insert(group);
        let half = rpm_of(&seen[1], &f.id).unwrap_or(0.0);
        let name = match cfg.fans.iter().find(|x| x.id == f.id) {
            Some(x) => x.name.clone(),
            None if crate::hw::is_gpu(&f.id) => "GPU".into(),
            None => f.name.clone(),
        };
        let reacts = (top - half).abs() >= 0.05 * top;
        found.push(Found { id: f.id.clone(), name, max_rpm: top, reacts, pump: top > PUMP_RPM });
    }
    Ok(found)
}

/// Starts the spin: `fan` at 100 %, and then one answer per tick, until the time after the last change is up.
fn spin_run(c: &mut Cal, cfg: &Config, fan: &str, seconds: f32, left: &Cell<f32>, answer: &RefCell<Next>) -> R<()> {
    arm(c)?;
    c.say(1, "Finding the fan");
    if !readable(c, fan) {
        return fail(format!("no fan called {fan}"));
    }
    // Which fans turn, and how fast, before any of them is stopped.
    let start = c.snap.clone();
    let mut fan = fan.to_string();
    let mut warm = is_warm(c, false);
    apply(c, cfg, &start, &fan, warm)?;
    let mut until = c.now + seconds;
    while c.now < until {
        left.set(until - c.now);
        c.tick()?;
        let was = (fan.clone(), warm);
        warm = is_warm(c, warm);
        // An unknown fan is ignored: nothing is written to it, and the spin goes on as before.
        if let Next::To(id) = answer.replace(Next::Go)
            && readable(c, &id)
        {
            fan = id;
            until = c.now + seconds;
        }
        if was != (fan.clone(), warm) {
            apply(c, cfg, &start, &fan, warm)?;
        }
    }
    Ok(())
}

/// The other fans turn again well before a limit ends the spin, until the PC has cooled down. `was`: they do now.
fn is_warm(c: &Cal, was: bool) -> bool {
    let below = if was { 35.0 } else { 20.0 };
    c.sensors.iter().any(|id| temp(&c.snap, id).is_some_and(|t| t >= c.snap.limit(id) - below))
}

fn readable(c: &Cal, id: &str) -> bool {
    c.snap.fans.iter().any(|f| f.id == id && f.rpm.is_some())
}

/// `fan` at 100 %, and every other fan off. They turn at a quiet speed while the PC is `warm`, and what may be a pump
/// always does. A graphics card's fan that is not `fan` goes back to the card. `start`: before the spin.
fn apply(c: &mut Cal, cfg: &Config, start: &Snapshot, fan: &str, warm: bool) -> R<()> {
    let group = group_key(fan);
    let plan: Vec<(String, Option<f32>, bool)> = start
        .fans
        .iter()
        .filter_map(|f| {
            let rpm = f.rpm?;
            if group_key(&f.id) == group {
                return Some((f.id.clone(), Some(100.0), true));
            }
            let floor = match cfg.fans.iter().find(|x| x.id == f.id) {
                Some(x) if x.role == Role::Gpu => None,
                Some(x) if !warm && matches!(x.role, Role::Cpu | Role::Case) && rpm <= PUMP_RPM => Some(0.0),
                // Case fans may go down to 30 %, unless they are fast enough to be a pump.
                Some(x) if x.role == Role::Case && rpm <= PUMP_RPM => Some(30f32.max(x.min).max(x.start + 10.0)),
                Some(x) => Some(50f32.max(x.min)),
                // At the first start no fan is listed, and the card looks after its own.
                None if crate::hw::is_gpu(&f.id) => None,
                None => Some(50.0),
            };
            // An empty header reads 0 rpm at any duty, and that must not end the search.
            Some((f.id.clone(), floor.map(|d| d.min(100.0)), rpm > 0.0 && floor != Some(0.0)))
        })
        .collect();
    for (id, duty, spins) in plan {
        match duty {
            Some(d) => c.set(&id, d, spins)?,
            None => {
                let _ = c.rig.hw().release(&id);
                c.held.remove(&id);
            }
        }
    }
    Ok(())
}

/// The five steps of section 5.4, in order.
fn plan(c: &mut Cal, cfg: &Config) -> R<Report> {
    arm(c)?;
    let mut cfg = cfg.clone();
    if !cfg.profiles.iter().any(|p| p.flat) {
        let mut p = Profile::one_curve();
        while cfg.profiles.iter().any(|o| o.name == p.name) {
            p.name.push('+');
        }
        cfg.active = p.name.clone();
        cfg.profiles.insert(0, p);
    }
    if limits::fit(&mut cfg, &c.snap) {
        c.note("The temperature ceilings of the profiles were lowered to suit this CPU and graphics card.");
    }
    let cfg = &cfg;
    c.say(1, "Checking the fans");
    let (mut units, loud) = c.preflight(cfg)?;
    let mut room = c.mic_check(&units, loud)?;
    c.wave(&mut units, &mut room)?;
    let watts = c.heat(&mut units)?;
    let mut rep = solve_and_check(c, cfg, &mut units, room.as_ref().map(dsp::Spectrum::level), watts)?;
    rep.notes = c.notes.clone();
    Ok(rep)
}

/// Simulated seconds that may pass without an `extend` while load is on, as in `load::Load`.
const LOAD_DEADLINE_S: f32 = 1.0;

impl<'a> SimRig<'a> {
    pub fn new(sim: &'a mut Sim, real_time: bool) -> Self {
        Self {
            sim,
            real_time,
            rec: Vec::new(),
            rec_left: 0.0,
            done: None,
            load_on: false,
            since_extend: 0.0,
            dead: false,
        }
    }
}

impl Rig for SimRig<'_> {
    fn hw(&mut self) -> &mut dyn Hw {
        &mut *self.sim
    }

    fn wait(&mut self, seconds: f32) {
        // While recording, the sound and the clock come from the same `record` call, so they agree.
        let took = if self.rec_left > 0.0 {
            let s = self.sim.record(seconds);
            self.rec.extend(s.iter());
            self.rec_left -= s.len() as f32 / dsp::RATE;
            if self.rec_left <= 0.0 {
                self.done = Some(std::mem::take(&mut self.rec));
            }
            s.len() as f32 / dsp::RATE
        } else {
            self.sim.advance(seconds);
            seconds
        };
        if self.real_time {
            std::thread::sleep(std::time::Duration::from_secs_f32(took));
        }
        self.since_extend += took;
        if self.load_on && self.since_extend > LOAD_DEADLINE_S {
            self.load_on = false;
            self.dead = true;
            self.sim.load(30.0, 10.0);
        }
    }

    fn listen(&mut self, seconds: f32) -> Res<()> {
        self.rec = Vec::new();
        self.rec_left = seconds;
        self.done = None;
        Ok(())
    }

    fn heard(&mut self) -> Option<Res<Vec<f32>>> {
        self.done.take().map(Ok)
    }

    fn load(&mut self, cpu: f32, gpu: f32) -> Res<()> {
        self.since_extend = 0.0;
        if cpu <= 0.0 && gpu <= 0.0 {
            self.load_on = false;
            self.sim.load(30.0, 10.0);
            return Ok(());
        }
        // Idle 30/10 W, full 75/105 W, as in the plan.
        let c = 30.0 + 45.0 * cpu.clamp(0.0, 1.0);
        let g = 10.0 + 95.0 * gpu.clamp(0.0, 1.0);
        self.sim.load(c, g);
        self.load_on = true;
        self.dead = false;
        Ok(())
    }

    fn extend(&mut self) -> Res<bool> {
        if self.dead {
            return Err("load stopped: deadline passed without extend".into());
        }
        self.since_extend = 0.0;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hw::sim::Fault;
    use std::collections::BTreeSet;

    /// What the calibration asked of the PC, in order.
    #[derive(Clone, Debug, PartialEq)]
    enum Ev {
        Read,
        Set(String, f32),
        Release(String),
        Beat,
        Load(f32, f32),
        Extend,
    }

    /// Something that happens to the simulated PC at a simulated time.
    #[derive(Clone)]
    enum Inject {
        Fault(Fault),
        /// Watts that stay on the PC whatever the calibration asks for.
        Watts(f32, f32),
    }

    /// Wraps the simulator: logs every call, counts the simulated time, and checks the timing promises.
    struct Spy<'a> {
        rig: SimRig<'a>,
        t: f32,
        log: Vec<Ev>,
        held: BTreeSet<String>,
        last_beat: f32,
        /// Longest gap between two beats while a fan was held.
        max_gap: f32,
        read_since_extend: bool,
        /// Extends with no snapshot read since the previous one.
        bad_extend: u32,
        inject: Vec<(f32, Inject)>,
        watts: Option<(f32, f32)>,
        load_on: bool,
        fade: bool,
        whine: f32,
        no_mic: bool,
        /// So many calls of `release` fail first.
        bad_releases: u32,
        /// Fans whose id starts with one of these are not reported at all, as on a PC without them.
        hide: Vec<&'static str>,
    }

    impl<'a> Spy<'a> {
        fn new(sim: &'a mut Sim) -> Self {
            Self {
                rig: SimRig::new(sim, false),
                t: 0.0,
                log: Vec::new(),
                held: BTreeSet::new(),
                last_beat: 0.0,
                max_gap: 0.0,
                read_since_extend: true,
                bad_extend: 0,
                inject: Vec::new(),
                watts: None,
                load_on: false,
                fade: false,
                whine: 0.0,
                no_mic: false,
                bad_releases: 0,
                hide: Vec::new(),
            }
        }
        fn at(mut self, t: f32, what: Inject) -> Self {
            self.inject.push((t, what));
            self
        }
    }

    impl Rig for Spy<'_> {
        fn hw(&mut self) -> &mut dyn Hw {
            self
        }
        fn wait(&mut self, seconds: f32) {
            self.t += seconds;
            let t = self.t;
            let due: Vec<Inject> = self.inject.iter().filter(|(at, _)| *at <= t).map(|(_, w)| w.clone()).collect();
            self.inject.retain(|(at, _)| *at > t);
            for w in due {
                match w {
                    Inject::Fault(f) => self.rig.sim.fault(f),
                    Inject::Watts(c, g) => self.watts = Some((c, g)),
                }
            }
            // Extra heat only while the calibration load is on, as a stuck or faulty load would produce.
            if let (Some((c, g)), true) = (self.watts, self.load_on) {
                self.rig.sim.load(c, g);
            }
            self.rig.wait(seconds);
        }
        fn listen(&mut self, seconds: f32) -> Res<()> {
            if self.no_mic {
                return Err("no microphone".into());
            }
            self.rig.listen(seconds)
        }
        fn heard(&mut self) -> Option<Res<Vec<f32>>> {
            let (fade, whine, load_on) = (self.fade, self.whine, self.load_on);
            self.rig.heard().map(|r| {
                r.map(|mut v| {
                    // Noise suppression: the steady sound fades by 6 dB over the recording.
                    if fade {
                        let n = v.len() as f32;
                        for (i, x) in v.iter_mut().enumerate() {
                            *x *= 1.0 - 0.5 * i as f32 / n;
                        }
                    }
                    // Coil whine: 3 kHz, only under load.
                    if load_on {
                        for (i, x) in v.iter_mut().enumerate() {
                            *x += whine * (i as f32 * 3000.0 / dsp::RATE * std::f32::consts::TAU).sin();
                        }
                    }
                    v
                })
            })
        }
        fn load(&mut self, cpu: f32, gpu: f32) -> Res<()> {
            self.log.push(Ev::Load(cpu, gpu));
            self.load_on = cpu > 0.0 || gpu > 0.0;
            self.rig.load(cpu, gpu)
        }
        fn extend(&mut self) -> Res<bool> {
            self.log.push(Ev::Extend);
            if !self.read_since_extend {
                self.bad_extend += 1;
            }
            self.read_since_extend = false;
            self.rig.extend()
        }
    }

    impl Hw for Spy<'_> {
        fn read(&mut self) -> Snapshot {
            self.log.push(Ev::Read);
            self.read_since_extend = true;
            let mut s = self.rig.sim.read();
            s.fans.retain(|f| !self.hide.iter().any(|h| f.id.starts_with(h)));
            s
        }
        fn set(&mut self, fan: &str, percent: f32) -> Res<()> {
            self.log.push(Ev::Set(fan.into(), percent));
            if self.held.is_empty() {
                self.last_beat = self.t;
            }
            let r = self.rig.sim.set(fan, percent);
            if r.is_ok() {
                self.held.insert(fan.into());
            }
            r
        }
        fn release(&mut self, fan: &str) -> Res<()> {
            self.log.push(Ev::Release(fan.into()));
            if self.bad_releases > 0 {
                self.bad_releases -= 1;
                return Err("the bus is busy".into());
            }
            self.held.remove(fan);
            self.rig.sim.release(fan)
        }
        fn beat(&mut self) -> Res<()> {
            self.log.push(Ev::Beat);
            if !self.held.is_empty() {
                self.max_gap = self.max_gap.max(self.t - self.last_beat);
            }
            self.last_beat = self.t;
            self.rig.sim.beat()
        }
    }

    /// Every fan is back with the firmware and the load is off.
    fn back_to_normal(sim: &mut Sim) {
        sim.clear_faults();
        let s = Hw::read(sim);
        assert!(s.fans.iter().all(|f| f.mode == Mode::Firmware), "a fan is not under firmware control");
        assert_eq!(s.cpu_watts, Some(IDLE_W[0]), "the load is still on");
    }

    /// The simulated RPM of every sim fan (in its order), from fractions of each group's top speed.
    fn sim_rpm(m: &Model, frac: &[f32], ids: &[String]) -> Vec<f32> {
        ids.iter()
            .map(|id| {
                let g = group_key(id);
                let i = m.fans.iter().position(|f| group_key(&f.id) == g).unwrap();
                frac[i] * m.fans[i].max_rpm()
            })
            .collect()
    }

    fn sim_ids(sim: &mut Sim) -> Vec<String> {
        Hw::read(sim).fans.iter().map(|f| f.id.clone()).collect()
    }

    #[test]
    fn knows_a_turning_fan() {
        // Readings of the dev PC. Its System Fan 4 cannot do more than 1660.
        assert!(turns([Some(398.0), Some(397.0)], 500.0));
        assert!(turns([Some(684.0), Some(890.0)], 1660.0), "spinning up");
        for (was, now) in [(Some(645.0), Some(330.0)), (Some(0.0), Some(0.0)), (None, None), (Some(684.0), None)] {
            assert!(!turns([was, now], 1500.0), "{was:?} {now:?}");
        }
        assert!(!turns([Some(8133.0), Some(8882.0)], 1660.0));
    }

    #[test]
    fn full_run_on_three_pcs() {
        for seed in [1u64, 2, 3] {
            let mut sim = Sim::new(seed);
            let ids = sim_ids(&mut sim);
            let mut spy = Spy::new(&mut sim);
            let mut last = -1.0f32;
            let mut mono = true;
            let mut calls = 0;
            let res = run(&mut spy, &Config::default(), &mut |p: &Progress, _: &Snapshot| {
                mono &= p.done >= last;
                last = p.done;
                calls += 1;
                true
            });
            let total = spy.t;
            let bad_extend = spy.bad_extend;
            drop(spy);
            let rep = res.unwrap_or_else(|e| panic!("seed {seed}: {e:?}"));
            assert!(mono, "progress went back");
            assert_eq!(bad_extend, 0);
            // With a fan heard alone and a second check, as PC 1 needs.
            assert!(total < 12.5 * 60.0, "seed {seed}: {total} s of simulated time");
            for p in &rep.config.profiles {
                for f in &rep.model.fans {
                    assert!(p.fans.contains_key(&f.id), "{}: no drive for {}", p.name, f.id);
                }
            }
            back_to_normal(&mut sim);

            // The simulated case fans start 6% above their stop point.
            for f in rep.model.fans.iter().filter(|f| f.role == Role::Case) {
                let stop = sim.stop_of(&f.id);
                assert!((stop..stop + 3.5).contains(&f.stop), "{}: stop {} instead of {stop}", f.id, f.stop);
                assert!((stop + 3.5..stop + 8.0).contains(&f.start), "{}: start {}, stops at {stop}", f.id, f.start);
            }
            assert!(!rep.notes.iter().any(|n| n.contains("room changed")), "{:?}", rep.notes);

            // Predictions against the simulator's truth at unseen speeds.
            let n = rep.model.fans.len();
            let mut errs = Vec::new();
            let mut x = 0.37f32;
            for k in 0..200 {
                let frac: Vec<f32> = (0..n)
                    .map(|_| {
                        x = (x * 7.31 + 0.19).fract();
                        0.2 + 0.8 * x
                    })
                    .collect();
                let (pc, pg) = [(75.0, 105.0), (75.0, 15.0), (30.0, 105.0)][k % 3];
                let (tc, tg) = sim.truth(pc, pg, &sim_rpm(&rep.model, &frac, &ids));
                let (fc, fg) = rep.model.thermal.temps(pc, pg, &frac);
                errs.push((fc - tc).abs());
                errs.push((fg - tg).abs());
            }
            let mae = errs.iter().sum::<f32>() / errs.len() as f32;
            let worst = errs.iter().copied().fold(0.0, f32::max);
            assert!(mae < 2.5, "seed {seed}: mean error {mae} C");

            // At full load the forecast is near, and the ceilings hold plus 2 C.
            assert_eq!(rep.config.active, "One Curve");
            let mut said = vec![];
            for (name, ceiling) in [("One Curve", [85.0, 78.0]), ("Balanced", [82.0, 74.0])] {
                let p = rep.config.profiles.iter().find(|p| p.name == name).unwrap();
                let (pc, pg, pcts) = optimize::settle(&rep.model, &p.fans, 75.0, 105.0).unwrap();
                let frac: Vec<f32> = rep.model.fans.iter().zip(&pcts).map(|(f, &p)| f.rpm(p) / f.max_rpm()).collect();
                let (tc, tg) = sim.truth(75.0, 105.0, &sim_rpm(&rep.model, &frac, &ids));
                said.push(format!("{name} at full load {pc:.1}/{pg:.1} C, really {tc:.1}/{tg:.1} C, {pcts:.0?}"));
                assert!(tc <= ceiling[0] + 2.0 && tg <= ceiling[1] + 2.0, "seed {seed}: {said:?}");
                assert!((pc - tc).abs() < 3.0 && (pg - tg).abs() < 3.0, "seed {seed}: {said:?}");
                // Quiet when the PC idles.
                let (_, _, pcts) = optimize::settle(&rep.model, &p.fans, 30.0, 10.0).unwrap();
                let idle = rep.model.level(&pcts) - rep.model.room_db;
                // Balanced needs every fan at 100% for PC 1 and cannot fall far enough from there.
                assert!(idle < 3.0 || (seed, name) == (1, "Balanced"), "seed {seed}: {name} is {idle} dB above the room at idle");
            }
            println!(
                "seed {seed}: sim time {:.0} s, {calls} progress calls, mean error {mae:.2} C, worst {worst:.2} C, \
                 {said:?}, notes {:?}",
                total, rep.notes
            );
        }
    }

    #[test]
    fn noise_that_comes_with_the_load_is_not_blamed_on_the_fans() {
        for whine in [0.0, 0.1] {
            let mut sim = Sim::new(1);
            let mut spy = Spy::new(&mut sim);
            spy.whine = whine;
            let rep = run(&mut spy, &Config::default(), &mut |_: &Progress, _: &Snapshot| true).unwrap();
            println!("{:?}", rep.notes);
            assert!(rep.notes.iter().any(|n| n.contains("with the load off")), "{:?}", rep.notes);
            assert_eq!(rep.notes.iter().any(|n| n.contains("other than the fans")), whine > 0.0, "{:?}", rep.notes);
        }
    }

    #[test]
    fn user_stop_at_twelve_moments() {
        let mut sim = Sim::new(4);
        for k in 1..=12u32 {
            let stop_at = 80 * k; // progress calls, every 0.5 s of simulated time
            let mut calls = 0;
            let mut spy = Spy::new(&mut sim);
            let res = run(&mut spy, &Config::default(), &mut |_: &Progress, _: &Snapshot| {
                calls += 1;
                calls < stop_at
            });
            let stop_t = stop_at as f32 * TICK_S;
            let after = spy.t - stop_t;
            drop(spy);
            assert_eq!(res, Err(Stop::User), "stop {k}");
            assert!(after <= 2.0, "stop {k} took {after} s");
            back_to_normal(&mut sim);
        }
    }

    #[test]
    fn every_abort_path_gives_up_with_help_and_cools_first() {
        // Injection times: 100 s is in the sweep, 250 s in the heat test.
        let cases: Vec<(&str, Vec<Inject>, &str, f32)> = vec![
            ("cpu sensor", vec![Inject::Fault(Fault::SensorMissing("cpu".into()))], "CPU", 100.0),
            ("cpu sensor", vec![Inject::Fault(Fault::SensorMissing("cpu".into()))], "CPU", 250.0),
            ("stalled", board_gpu(Fault::Stalled), "0 RPM", 100.0),
            // At 250 s the GPU may already be near its limit, which stops the run first.
            ("stalled", board_gpu(Fault::Stalled), "reached", 250.0),
            ("stolen", board_gpu(|id| Fault::Stolen(id, 33.0)), "another program", 100.0),
            ("stolen", board_gpu(|id| Fault::Stolen(id, 33.0)), "another program", 250.0),
            ("write", board_gpu(Fault::WriteFails), "could not set", 100.0),
            ("write", board_gpu(Fault::WriteFails), "could not set", 250.0),
            ("overheat", vec![Inject::Watts(400.0, 400.0)], "reached", 100.0),
            ("overheat", vec![Inject::Watts(400.0, 400.0)], "reached", 250.0),
            ("stuck", vec![Inject::Fault(Fault::SensorStuck("cpu".into()))], "stuck", 250.0),
        ];
        for (name, faults, word, at) in cases {
            let mut sim = Sim::new(5);
            let mut spy = Spy::new(&mut sim);
            for f in faults {
                spy = spy.at(at, f);
            }
            let res = run(&mut spy, &Config::default(), &mut |_: &Progress, _: &Snapshot| true);
            let log = spy.log.clone();
            drop(spy);
            let Err(Stop::Failed(msg)) = res else { panic!("{name} at {at}: {res:?}") };
            assert!(msg.contains(word), "{name} at {at}: '{msg}' does not say '{word}'");
            assert!(log.contains(&Ev::Load(0.0, 0.0)), "{name}: the load was never switched off");
            back_to_normal(&mut sim);
        }
    }

    /// The same fault on every board fan and both GPU fans.
    fn board_gpu(f: impl Fn(String) -> Fault) -> Vec<Inject> {
        ["ite/1", "ite/2", "ite/3", "ite/4", "nvml0/0", "nvml0/1"]
            .into_iter()
            .map(|id| Inject::Fault(f(id.into())))
            .collect()
    }

    #[test]
    fn panic_in_progress_releases_everything() {
        let mut sim = Sim::new(6);
        let mut spy = Spy::new(&mut sim);
        let res = run(&mut spy, &Config::default(), &mut |p: &Progress, _: &Snapshot| {
            assert!(p.step != 3, "panic at step 3 for the test");
            true
        });
        drop(spy);
        let Err(Stop::Failed(msg)) = res else { panic!("{res:?}") };
        assert!(msg.contains("panic at step 3"), "{msg}");
        back_to_normal(&mut sim);
    }

    #[test]
    fn failed_release_is_retried_and_the_watchdog_kept_calm() {
        let mut sim = Sim::new(9);
        let mut spy = Spy::new(&mut sim);
        let mut calls = 0;
        let mut progress = |_: &Progress, _: &Snapshot| {
            calls += 1;
            calls < 100
        };
        spy.bad_releases = 40;
        assert_eq!(run(&mut spy, &Config::default(), &mut progress), Err(Stop::User));
        assert!(spy.max_gap <= 1.0, "{} s without a beat", spy.max_gap);
        drop(spy);
        back_to_normal(&mut sim);
    }

    #[test]
    fn no_microphone_and_a_fading_one_both_finish_with_notes() {
        for (no_mic, fade) in [(true, false), (false, true)] {
            let mut sim = Sim::new(7);
            let mut spy = Spy::new(&mut sim);
            spy.no_mic = no_mic;
            spy.fade = fade;
            let rep = run(&mut spy, &Config::default(), &mut |_: &Progress, _: &Snapshot| true);
            drop(spy);
            let rep = rep.unwrap_or_else(|e| panic!("no_mic {no_mic} fade {fade}: {e:?}"));
            assert!(rep.notes.iter().any(|n| n.contains("sound") || n.contains("microphone")), "{:?}", rep.notes);
            assert!(rep.config.profiles.iter().all(|p| rep.model.fans.iter().all(|f| p.fans.contains_key(&f.id))));
            back_to_normal(&mut sim);
        }
    }

    #[test]
    fn beats_are_never_a_second_apart_and_extend_always_follows_a_read() {
        let mut sim = Sim::new(8);
        let mut spy = Spy::new(&mut sim);
        let res = run(&mut spy, &Config::default(), &mut |_: &Progress, _: &Snapshot| true);
        let (gap, bad) = (spy.max_gap, spy.bad_extend);
        drop(spy);
        assert!(res.is_ok(), "{res:?}");
        assert!(gap <= 1.0, "beat gap {gap} s while a fan was held");
        assert_eq!(bad, 0);
    }

    /// Every (fan, duty) written, in order.
    fn sets(log: &[Ev]) -> Vec<(String, f32)> {
        log.iter()
            .filter_map(|e| match e {
                Ev::Set(id, p) => Some((id.clone(), *p)),
                _ => None,
            })
            .collect()
    }

    /// Every fan that was written is given back after its last write.
    fn assert_released(log: &[Ev]) {
        for (i, e) in log.iter().enumerate() {
            if let Ev::Set(id, _) = e {
                assert!(log[i..].contains(&Ev::Release(id.clone())), "{id} was never given back");
            }
        }
    }

    /// The top speeds of the simulated fans, as `check` must find them.
    const TOP_RPM: [(&str, f32); 6] = [
        ("nvml0/0", 3291.0),
        ("ite/0", 1500.0),
        ("ite/1", 3184.0),
        ("ite/2", 1607.0),
        ("ite/3", 1480.0),
        ("ite/4", 1658.0),
    ];

    #[test]
    fn check_finds_the_fans_of_three_pcs() {
        for seed in [1u64, 2, 3] {
            let mut sim = Sim::new(seed);
            let mut spy = Spy::new(&mut sim);
            let mut last = -1.0f32;
            let mut mono = true;
            let res = check(&mut spy, &Config::default(), &mut |p: &Progress, _: &Snapshot| {
                mono &= p.done >= last;
                last = p.done;
                true
            });
            let (total, log) = (spy.t, spy.log.clone());
            drop(spy);
            let found = res.unwrap_or_else(|e| panic!("seed {seed}: {e:?}"));
            assert!(mono, "progress went back");
            assert!(total < 90.0, "seed {seed}: {total} s of simulated time");
            assert!(sets(&log).iter().all(|(_, d)| *d >= 50.0), "seed {seed}: a duty below 50 %");
            assert_released(&log);
            back_to_normal(&mut sim);

            let ids: Vec<&str> = found.iter().map(|f| f.id.as_str()).collect();
            assert_eq!(ids, TOP_RPM.map(|t| t.0), "seed {seed}");
            for (f, (id, top)) in found.iter().zip(TOP_RPM) {
                assert!((f.max_rpm - top).abs() <= 0.05 * top, "{id}: {} rpm, really {top}", f.max_rpm);
                assert!(f.reacts && !f.pump, "{id}");
            }
        }
    }

    #[test]
    fn check_needs_no_cpu_or_graphics_fan() {
        let mut sim = Sim::new(2);
        let mut spy = Spy::new(&mut sim);
        spy.hide = vec!["ite/0", "nvml"];
        let found = check(&mut spy, &Config::default(), &mut |_: &Progress, _: &Snapshot| true);
        drop(spy);
        let ids: Vec<String> = found.unwrap().iter().map(|f| f.id.clone()).collect();
        assert_eq!(ids, ["ite/1", "ite/2", "ite/3", "ite/4"]);
        back_to_normal(&mut sim);
    }

    #[test]
    fn check_stopped_by_the_user_at_ten_moments() {
        let mut sim = Sim::new(4);
        for k in 1..=10u32 {
            let stop_at = 4 * k; // progress calls, every 0.5 s of simulated time
            let mut calls = 0;
            let mut spy = Spy::new(&mut sim);
            let res = check(&mut spy, &Config::default(), &mut |_: &Progress, _: &Snapshot| {
                calls += 1;
                calls < stop_at
            });
            let log = spy.log.clone();
            drop(spy);
            assert_eq!(res, Err(Stop::User), "stop {k}");
            assert_released(&log);
            back_to_normal(&mut sim);
        }
    }

    #[test]
    fn check_gives_up_and_releases_on_every_fault() {
        // (name, the PC is hot, what goes wrong at 3 s, the message must say)
        let cases: Vec<(&str, bool, Vec<Inject>, &str)> = vec![
            ("cpu sensor", false, vec![Inject::Fault(Fault::SensorMissing("cpu".into()))], "CPU"),
            ("stolen", false, board_gpu(|id| Fault::Stolen(id, 33.0)), "another program"),
            ("write", false, board_gpu(Fault::WriteFails), "could not set"),
            ("overheat", true, vec![], "reached"),
        ];
        for (name, hot, faults, word) in cases {
            let mut sim = Sim::new(5);
            if hot {
                sim.load(400.0, 400.0);
            }
            let mut spy = Spy::new(&mut sim);
            for f in faults {
                spy = spy.at(3.0, f);
            }
            let res = check(&mut spy, &Config::default(), &mut |_: &Progress, _: &Snapshot| true);
            let log = spy.log.clone();
            drop(spy);
            let Err(Stop::Failed(msg)) = res else { panic!("{name}: {res:?}") };
            assert!(msg.contains(word), "{name}: '{msg}' does not say '{word}'");
            assert_released(&log);
            back_to_normal(&mut sim);
        }
    }

    /// `Config` with these fans listed. `start` and `min` in percent.
    fn listed(id: &str, role: Role, min: f32, start: f32) -> FanCfg {
        FanCfg { id: id.into(), name: id.into(), role, min, max: 100.0, start, stop: 0.0 }
    }

    /// Case fans start at 16 %, so their floor in a warm PC is 30 %. The CPU fan's is 50 %. One may be a pump.
    fn spin_config() -> Config {
        Config {
            fans: vec![
                listed("ite/0", Role::Cpu, 0.0, 0.0),
                listed("ite/1", Role::Case, 0.0, 16.0),
                listed("ite/2", Role::Case, 0.0, 16.0),
                listed("ite/3", Role::Case, 0.0, 16.0),
                listed("ite/4", Role::Unknown, 0.0, 16.0),
                listed("nvml0/0", Role::Gpu, 0.0, 0.0),
                listed("nvml0/1", Role::Gpu, 0.0, 0.0),
            ],
            ..Config::default()
        }
    }

    #[test]
    fn spin_gives_the_chosen_fan_full_speed_and_stops_the_others() {
        let mut sim = Sim::new(1);
        let mut spy = Spy::new(&mut sim);
        let mut last: Vec<(String, f32)> = vec![];
        let res = spin(&mut spy, &spin_config(), "ite/1", 10.0, &mut |_, snap: &Snapshot| {
            last = snap.fans.iter().map(|f| (f.id.clone(), f.rpm.unwrap_or(0.0))).collect();
            Next::Go
        });
        let log = spy.log.clone();
        drop(spy);
        res.unwrap();
        let rpm = |id: &str| last.iter().find(|f| f.0 == id).unwrap().1;
        for (id, r) in &last {
            if id != "ite/1" {
                assert!(*r < rpm("ite/1"), "{id} at {r} rpm is as fast as the chosen fan");
            }
        }
        for (id, pct) in sets(&log) {
            let want = match id.as_str() {
                "ite/1" => 100.0,
                "ite/4" => 50.0,
                _ => 0.0,
            };
            assert_eq!(pct, want, "{id}");
        }
        assert!(log.contains(&Ev::Release("nvml0/0".into())), "the card's fan was not given back");
        assert!(sets(&log).iter().all(|(id, _)| !id.starts_with("nvml")), "a card fan was written");
        assert_released(&log);
        back_to_normal(&mut sim);
    }

    #[test]
    fn the_other_fans_turn_again_while_the_pc_is_warm() {
        let mut sim = Sim::new(1);
        // Hot without its fans, and fine with them.
        sim.load(60.0, 10.0);
        let mut spy = Spy::new(&mut sim);
        let mut left = 1200;
        let res = spin(&mut spy, &spin_config(), "ite/1", 60.0, &mut |_, _| {
            left -= 1;
            // Asked for again and again, as the window does.
            if left == 0 { Next::Stop } else { Next::To("ite/1".into()) }
        });
        let log = spy.log.clone();
        drop(spy);
        assert_eq!(res, Err(Stop::User), "ten minutes without reaching a limit");
        let cpu: Vec<f32> = sets(&log).into_iter().filter(|s| s.0 == "ite/0").map(|s| s.1).collect();
        assert!(cpu.contains(&0.0) && cpu.contains(&50.0), "{cpu:?}");
        assert!(cpu.len() < 60, "not at every tick: {}", cpu.len());
        back_to_normal(&mut sim);
    }

    #[test]
    fn moving_on_gives_nothing_back_and_the_time_starts_again() {
        let mut sim = Sim::new(3);
        let mut spy = Spy::new(&mut sim);
        let mut calls = 0;
        let res = spin(&mut spy, &Config::default(), "ite/3", 3.0, &mut |_, _| {
            calls += 1;
            if calls == 4 { Next::To("ite/1".into()) } else { Next::Go }
        });
        let (t, log) = (spy.t, spy.log.clone());
        drop(spy);
        res.unwrap();
        // The move comes at 2 s, so the spin ends 3 s later, at 5 s.
        assert!((t - 5.0).abs() < 0.01, "ended at {t} s");
        // Between the first and the last write nothing is given back. The releases at the end come from `finish`.
        let first = log.iter().position(|e| matches!(e, Ev::Set(..))).unwrap();
        let last_set = log.iter().rposition(|e| matches!(e, Ev::Set(..))).unwrap();
        assert!(
            !log[first..last_set].iter().any(|e| matches!(e, Ev::Release(f) if !f.starts_with("nvml"))),
            "a fan was given back"
        );
        let last = |id: &str| sets(&log).iter().rev().find(|(i, _)| i == id).map(|(_, p)| *p);
        assert_eq!(last("ite/1"), Some(100.0));
        assert_eq!(last("ite/3"), Some(50.0));
        assert_released(&log);
        back_to_normal(&mut sim);
    }

    #[test]
    fn spin_seconds_are_clamped_and_not_a_number_means_ten() {
        for (secs, want) in [(0.1, 1.0), (1000.0, 60.0), (f32::NAN, 10.0)] {
            let mut sim = Sim::new(1);
            let mut spy = Spy::new(&mut sim);
            spin(&mut spy, &Config::default(), "ite/1", secs, &mut |_, _| Next::Go).unwrap();
            let t = spy.t;
            drop(spy);
            assert!((t - want).abs() < 0.01, "{secs} s asked, {t} s run");
            back_to_normal(&mut sim);
        }
    }

    #[test]
    fn spin_stops_on_request_and_ignores_unknown_fans() {
        let mut sim = Sim::new(1);
        let mut spy = Spy::new(&mut sim);
        let mut calls = 0;
        let res = spin(&mut spy, &Config::default(), "ite/1", 30.0, &mut |_, _| {
            calls += 1;
            if calls == 5 { Next::Stop } else { Next::Go }
        });
        let log = spy.log.clone();
        drop(spy);
        assert_eq!(res, Err(Stop::User));
        assert_released(&log);
        back_to_normal(&mut sim);

        // An unknown fan is an error before anything is written.
        let mut spy = Spy::new(&mut sim);
        let res = spin(&mut spy, &Config::default(), "nope", 5.0, &mut |_, _| Next::Go);
        let log = spy.log.clone();
        drop(spy);
        assert!(matches!(res, Err(Stop::Failed(_))), "{res:?}");
        assert!(sets(&log).is_empty(), "something was written");
        back_to_normal(&mut sim);

        // An unknown fan in a move is ignored: nothing is written to it.
        let mut spy = Spy::new(&mut sim);
        let mut calls = 0;
        let res = spin(&mut spy, &Config::default(), "ite/1", 3.0, &mut |_, _| {
            calls += 1;
            if calls == 2 { Next::To("nope".into()) } else { Next::Go }
        });
        let log = spy.log.clone();
        drop(spy);
        res.unwrap();
        assert!(sets(&log).iter().all(|(id, _)| id != "nope"));
        back_to_normal(&mut sim);
    }

    #[test]
    fn spin_gives_up_and_releases_on_every_abort() {
        // (name, the PC is hot, what is wrong from the start, the message must say)
        let cases: Vec<(&str, bool, Option<Fault>, &str)> = vec![
            ("cpu sensor", false, Some(Fault::SensorMissing("cpu".into())), "CPU"),
            ("stalled", false, Some(Fault::Stalled("ite/1".into())), "0 RPM"),
            ("stolen", false, Some(Fault::Stolen("ite/1".into(), 33.0)), "another program"),
            ("write", false, Some(Fault::WriteFails("ite/4".into())), "could not set"),
            ("overheat", true, None, "reached"),
        ];
        for (name, hot, fault, word) in cases {
            let mut sim = Sim::new(5);
            if hot {
                sim.load(400.0, 400.0);
            }
            if let Some(f) = fault {
                sim.fault(f);
            }
            let mut spy = Spy::new(&mut sim);
            let res = spin(&mut spy, &Config::default(), "ite/1", 60.0, &mut |_, _| Next::Go);
            let log = spy.log.clone();
            drop(spy);
            let Err(Stop::Failed(msg)) = res else { panic!("{name}: {res:?}") };
            assert!(msg.contains(word), "{name}: '{msg}' does not say '{word}'");
            assert_released(&log);
            back_to_normal(&mut sim);
        }
    }

    #[test]
    fn an_empty_header_does_not_end_a_spin() {
        let mut sim = Sim::new(5);
        // It reads 0 rpm from the start, as a header without a fan does.
        sim.fault(Fault::Stalled("ite/2".into()));
        for _ in 0..30 {
            Hw::read(&mut sim);
            sim.advance(1.0);
        }
        let mut spy = Spy::new(&mut sim);
        let res = spin(&mut spy, &Config::default(), "ite/1", 20.0, &mut |_, _| Next::Go);
        let log = spy.log.clone();
        drop(spy);
        res.unwrap();
        // No fan is listed, and still no card fan is written.
        assert!(sets(&log).iter().all(|(id, _)| !id.starts_with("nvml")));
        assert_released(&log);
    }

    #[test]
    fn spin_releases_everything_when_next_panics() {
        let mut sim = Sim::new(6);
        let mut spy = Spy::new(&mut sim);
        let mut calls = 0;
        let res = spin(&mut spy, &Config::default(), "ite/1", 30.0, &mut |_, _| {
            calls += 1;
            assert!(calls < 4, "panic in next for the test");
            Next::Go
        });
        let log = spy.log.clone();
        drop(spy);
        let Err(Stop::Failed(msg)) = res else { panic!("{res:?}") };
        assert!(msg.contains("panic in next"), "{msg}");
        assert_released(&log);
        back_to_normal(&mut sim);
    }
}
