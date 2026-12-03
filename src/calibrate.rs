//! One-click calibration: what to do in which order (docs/PLAN.md section 5.4).
#![allow(dead_code)] // until the window has its Calibrate button

use crate::{
    audio::Capture,
    config::{Config, Drive, FanCfg, Role},
    dsp,
    hw::{Hw, Mode, Res, Snapshot, sim::Sim},
    load::Load,
    model::{self, FanModel, Model, NoiseLaw, Run, Thermal},
    optimize,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    panic::{AssertUnwindSafe, catch_unwind},
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
};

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
    /// Starts a load of this share of all CPU threads (0-1), with or without the GPU, or changes it. `(0.0, false)`
    /// stops all load before it returns. Starting may take some seconds; the watts in `Snapshot` show the real heat.
    fn load(&mut self, cpu: f32, gpu: bool) -> Res<()>;
    /// Allows the load one more second. Call only right after the limits were checked.
    fn extend(&mut self) -> Res<()>;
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
    /// Things the user should know, one sentence each: hum, throbbing, resonance, unusable mic, odd fans.
    pub notes: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stop {
    /// `progress` returned false.
    User,
    /// Why it gave up, for the user.
    Failed(String),
}

/// Runs the whole sequence, about 14 minutes. `progress` returns false to stop. Whatever happens, also on a panic,
/// the load is off and every fan is back with the firmware when this returns.
/// A panic inside `progress` (or anywhere else) is turned into `Stop::Failed` after the fans are released.
pub fn run(rig: &mut dyn Rig, cfg: &Config, progress: &mut dyn FnMut(&Progress) -> bool) -> Result<Report, Stop> {
    let mut c = Cal::new(rig, progress);
    let body = catch_unwind(AssertUnwindSafe(|| plan(&mut c, cfg)));
    let result = match body {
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

    fn load(&mut self, cpu: f32, gpu: bool) -> Res<()> {
        // The old load goes first, and any start still in flight may not leave a load behind.
        self.load = None;
        self.load_err = None;
        for s in &mut self.starting {
            s.1 = true;
        }
        if cpu <= 0.0 && !gpu {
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

    fn extend(&mut self) -> Res<()> {
        self.pick_up();
        if let Some(e) = &self.load_err {
            return Err(e.clone());
        }
        match &self.load {
            Some(l) => l.extend(),
            None => Ok(()),
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// State shared by all steps. Every wait goes through `tick`.

type R<T> = Result<T, Stop>;

const TICK_S: f32 = 0.5;
/// Abort limits: sensor id, label, celsius. A reading at or above the limit stops the run.
const LIMITS: [(&str, &str, f32); 3] = [("cpu", "CPU", 90.0), ("nvml0", "GPU", 83.0), ("ite/temp4", "VRM", 100.0)];
/// A limit sensor without a reading for this long stops the run.
const SENSOR_LOST_S: f32 = 2.0;
/// A fan that should turn but reads 0 RPM this long is stalled.
const STALL_S: f32 = 8.0;
/// Time a fan needs to follow a new duty before we check it, and how long a mismatch may last.
const SETTLE_S: f32 = 3.0;
const DRIFT_S: f32 = 3.0;
/// Failed hardware calls in a row before the run gives up.
const HW_TRIES: u32 = 3;
/// After a limit abort: fans at 100% until both temperatures are below these, or the time is up.
const COOL_CPU_C: f32 = 75.0;
const COOL_GPU_C: f32 = 70.0;
const COOL_MAX_S: f32 = 60.0;
const RELEASE_TRIES: u32 = 20;
/// Nominal length of the run, for the progress bar. Progress never goes back.
const TOTAL_S: f32 = 840.0;
/// Lowest duty for CPU, pump and unknown fans, and for the GPU, which the card refuses below.
const FLOOR_PCT: f32 = 20.0;
const GPU_FLOOR_PCT: f32 = 30.0;
/// Case fans while other groups are measured. Above their stop point, so they keep turning.
const CASE_QUIET_PCT: f32 = 25.0;
/// Room level used without a microphone (a guess on the same scale as the fans).
const NO_MIC_ROOM_DB: f32 = 30.0;
/// Fallback watts when the PC does not report them, as the plan says.
const FALLBACK_W: [f32; 2] = [75.0, 105.0];
const IDLE_W: [f32; 2] = [30.0, 10.0];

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
    /// Recordings at each duty: `(rpm, minus-room spectrum)`.
    spectra: Vec<(f32, dsp::Spectrum)>,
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
    progress: &'b mut dyn FnMut(&Progress) -> bool,
    /// Simulated or real seconds since the start, summed from `tick`.
    now: f32,
    p: Progress,
    held: BTreeMap<String, Held>,
    /// Every fan we ever wrote to. Released at the end.
    touched: BTreeSet<String>,
    /// Required temperature sensors and the time since each last gave no reading.
    sensors: Vec<&'static str>,
    lost: BTreeMap<&'static str, f32>,
    hw_fails: u32,
    notes: Vec<String>,
    snap: Snapshot,
    load: bool,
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
    fn new(rig: &'a mut dyn Rig, progress: &'b mut dyn FnMut(&Progress) -> bool) -> Self {
        Self {
            rig,
            progress,
            now: 0.0,
            p: Progress::default(),
            held: BTreeMap::new(),
            touched: BTreeSet::new(),
            sensors: Vec::new(),
            lost: BTreeMap::new(),
            hw_fails: 0,
            notes: Vec::new(),
            snap: Snapshot::default(),
            load: false,
            limit_abort: false,
        }
    }

    fn note(&mut self, s: impl Into<String>) {
        self.notes.push(s.into());
    }

    /// Sets what the progress panel shows. `left` is the honest estimate of the rest of the run.
    fn say(&mut self, step: u8, text: impl Into<String>, left: f32) {
        self.p.step = step;
        self.p.text = text.into();
        self.p.seconds_left = left;
        self.p.done = self.p.done.max((self.now / TOTAL_S).min(1.0));
    }

    /// The one place time passes during calibration: 0.5 s, then the checks, then extend and beat, then progress.
    fn tick(&mut self) -> R<()> {
        self.rig.wait(TICK_S);
        self.now += TICK_S;
        let snap = self.rig.hw().read();
        self.check(&snap)?;
        self.snap = snap;
        let extended = if self.load { self.rig.extend() } else { Ok(()) };
        if let Err(e) = extended {
            return self.heat_abort(format!("the load stopped: {e}"));
        }
        self.beat()?;
        if !(self.progress)(&self.p) {
            return Err(Stop::User);
        }
        Ok(())
    }

    /// Waits `secs` in ticks.
    fn wait(&mut self, secs: f32) -> R<()> {
        for _ in 0..(secs / TICK_S).round() as u32 {
            self.tick()?;
        }
        Ok(())
    }

    fn heat_abort<T>(&mut self, msg: String) -> R<T> {
        self.limit_abort = true;
        fail(msg)
    }

    fn check(&mut self, s: &Snapshot) -> R<()> {
        for (id, label, limit) in LIMITS {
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

    /// Beats the watchdog. After an error every fan is back with the firmware, so we forget ours.
    fn beat(&mut self) -> R<()> {
        match self.rig.hw().beat() {
            Ok(()) => {
                self.hw_fails = 0;
                Ok(())
            }
            Err(e) => {
                self.held.clear();
                self.hw_fails += 1;
                if self.hw_fails >= HW_TRIES {
                    return fail(format!("the fan controller stopped responding: {e}"));
                }
                Ok(())
            }
        }
    }

    /// Writes one duty, retrying a failing write up to `HW_TRIES` times with time in between.
    fn set(&mut self, id: &str, pct: f32, spins: bool) -> R<()> {
        let mut last = String::new();
        for attempt in 0..HW_TRIES {
            match self.rig.hw().set(id, pct) {
                Ok(()) => {
                    self.touched.insert(id.into());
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

    /// Gives a fan back to the card or the firmware.
    fn give_back(&mut self, id: &str) {
        let _ = self.rig.hw().release(id);
        self.held.remove(id);
    }

    /// Turns the load on or off. `cpu` is the share of all threads.
    fn set_load(&mut self, cpu: f32, gpu: bool) -> R<()> {
        self.load = cpu > 0.0 || gpu;
        match self.rig.load(cpu, gpu) {
            Ok(()) => Ok(()),
            Err(e) => fail(format!("could not start the test load: {e}")),
        }
    }

    /// Ends the run: load off first, then a cool-down after a limit abort, then every fan back to the firmware.
    fn finish(&mut self, failed: bool) {
        let _ = self.rig.load(0.0, false);
        self.load = false;
        if failed && self.limit_abort {
            self.cool_down();
        }
        let ids: Vec<String> = self.touched.iter().cloned().collect();
        for id in ids {
            self.release(&id);
        }
        self.held.clear();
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
            let gpu = temp(&snap, "nvml0").unwrap_or(0.0);
            if cpu < COOL_CPU_C && gpu < COOL_GPU_C {
                break;
            }
        }
    }

    fn release(&mut self, id: &str) {
        for _ in 0..RELEASE_TRIES {
            if self.rig.hw().release(id).is_ok() {
                return;
            }
            self.rig.wait(TICK_S);
        }
    }
}

/// RPM the measured curve (`[duty, rpm]`, ascending duty, at least two points) predicts at `duty`, extended
/// below its lowest point with the slope of its first two.
fn expected_rpm(curve: &[[f32; 2]], duty: f32) -> f32 {
    let (a, b) = (curve[0], curve[1]);
    if duty < a[0] {
        return (a[1] + (b[1] - a[1]) / (b[0] - a[0]) * (duty - a[0])).max(0.0);
    }
    for w in curve.windows(2) {
        if duty <= w[1][0] {
            return w[0][1] + (duty - w[0][0]) / (w[1][0] - w[0][0]) * (w[1][1] - w[0][1]);
        }
    }
    curve[curve.len() - 1][1]
}

/// Fan duty used for a role while other groups are measured. Case fans stay above their stop point.
fn quiet_pct(role: Role) -> f32 {
    match role {
        Role::Case => CASE_QUIET_PCT,
        Role::Gpu => GPU_FLOOR_PCT,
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

/// Group key: the GPU fans of one card form one group ("nvml0/0" and "nvml0/1").
fn group_key(id: &str) -> String {
    match id.split_once('/') {
        Some((dev, _)) if dev.starts_with("nvml") => dev.to_string(),
        _ => id.to_string(),
    }
}

/// Starting from a list of fan ids, what each board fan does: its role and whether it reacts at all.
impl Cal<'_, '_> {
    /// Step 1: every fan with a readable RPM is nudged. Empty headers and fans that ignore the duty are left out.
    fn preflight(&mut self, cfg: &Config) -> R<Vec<Unit>> {
        let fans = self.snap.fans.clone();
        let mut units: Vec<Unit> = Vec::new();
        for f in fans.iter().filter(|f| f.rpm.is_some()) {
            let listed = cfg.fans.iter().find(|c| c.id == f.id);
            let mut role = match listed {
                Some(c) => c.role,
                None if f.id.starts_with("nvml") => Role::Gpu,
                None if f.id == "ite/0" => Role::Cpu,
                None => Role::Case,
            };
            let group = group_key(&f.id);
            if let Some(u) = units.iter_mut().find(|u| group_key(&u.id) == group) {
                u.members.push(f.id.clone());
                continue;
            }
            self.set(&f.id, 100.0, false)?;
            self.wait(2.0)?;
            let top = rpm_of(&self.snap, &f.id).unwrap_or(0.0);
            self.set(&f.id, 50.0, false)?;
            self.wait(2.0)?;
            let half = rpm_of(&self.snap, &f.id).unwrap_or(0.0);
            self.give_back(&f.id);
            if top <= 0.0 {
                continue; // empty header, no note
            }
            if (top - half).abs() < 0.05 * top && listed.is_none() {
                self.note(format!("{} does not respond to speed changes, so it stays under the firmware.", f.name));
                continue;
            }
            if listed.is_none() && role == Role::Case && f.id != "ite/0" && top > 3500.0 {
                role = Role::Unknown;
                self.note(format!("{} turns above 3500 RPM at full speed; treated as a pump, never stopped.", f.name));
            }
            units.push(Unit {
                id: f.id.clone(),
                name: listed.map_or(f.name.clone(), |c| c.name.clone()),
                role,
                members: vec![f.id.clone()],
                map: Vec::new(),
                max_rpm: 0.0,
                start: 0.0,
                stop: 0.0,
                pts: Vec::new(),
                spectra: Vec::new(),
            });
        }
        // More than 7 groups cannot be measured in 8 cooling runs, so surplus case fans share one duty.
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
            return fail("No CPU fan was found (ite/0). Calibration needs it to model the CPU.");
        }
        if !units.iter().any(|u| u.role == Role::Gpu) {
            return fail("No NVIDIA GPU fan was found. Calibration needs the GPU fans to model the GPU.");
        }
        Ok(units)
    }

    /// Sets every fan of the group to `pct`. GPU fans are not held when the group is not the GPU's.
    fn hold(&mut self, u: &Unit, pct: f32, spins: bool) -> R<()> {
        for m in u.members.clone() {
            self.set(&m, pct, spins)?;
        }
        Ok(())
    }

    /// Every fan except those at `skip` goes to its quiet duty. GPU fans go back to the card.
    fn quiet_others(&mut self, units: &[Unit], skip: &[usize]) -> R<()> {
        for (_, u) in units.iter().enumerate().filter(|(i, _)| !skip.contains(i)) {
            if u.role == Role::Gpu {
                for m in &u.members {
                    self.give_back(m);
                }
            } else {
                self.hold(u, quiet_pct(u.role), true)?;
            }
        }
        Ok(())
    }

    /// Records `secs` of sound while ticking. `None` if the mic is not usable (a note explains why).
    fn record(&mut self, secs: f32) -> R<Option<Vec<f32>>> {
        if self.rig.listen(secs).is_err() {
            return Ok(None);
        }
        let limit = self.now + secs + 10.0;
        loop {
            match self.rig.heard() {
                Some(Ok(v)) => return Ok(Some(v)),
                Some(Err(e)) => {
                    self.note(format!("The microphone failed ({e}), so calibration went on without sound."));
                    return Ok(None);
                }
                None => {}
            }
            if self.now > limit {
                return Ok(None);
            }
            self.tick()?;
        }
    }

    /// Step 2: room, then fans at 60% and 100%. Any problem means no sound at all, with a note.
    fn mic_check(&mut self, units: &[Unit]) -> R<Option<dsp::Spectrum>> {
        self.say(2, "Listening to the room", 0.0);
        self.quiet_others(units, &[])?;
        let Some(room) = self.record(6.0)? else {
            self.note("No usable microphone: calibration went on without sound; noise numbers are guesses.");
            return Ok(None);
        };
        let room_spec = dsp::Spectrum::of(&room);
        let room_db = room_spec.level();
        let cases: Vec<&Unit> = units.iter().filter(|u| u.role == Role::Case).collect();
        let mut loud = Vec::new();
        for pct in [60.0, 100.0] {
            for u in &cases {
                self.hold(u, pct, true)?;
            }
            self.say(2, format!("Listening to the case fans at {pct:.0}%"), 0.0);
            self.wait(4.0)?;
            let Some(s) = self.record(6.0)? else { return Ok(None) };
            loud.push(s);
        }
        let (mid, top) = (&loud[0], &loud[1]);
        self.p.level = Some(dsp::Spectrum::of(top).level() - room_db);
        let mut problem = None;
        if dsp::clipped(mid) || dsp::clipped(top) {
            problem = Some("The microphone clips on loud fan noise");
        } else if dsp::per_second(top).first().zip(dsp::per_second(top).last()).is_some_and(|(a, b)| a - b > 3.0) {
            problem = Some("The steady fan noise fades, so the microphone suppresses noise");
        } else if dsp::Spectrum::of(mid).level() - room_db < 3.0 {
            problem = Some("The fans are not clearly louder than the room");
        } else if dsp::Spectrum::of(top).level() - dsp::Spectrum::of(mid).level() < 3.0 {
            problem = Some("A louder setting does not read louder");
        }
        match problem {
            Some(p) => {
                self.note(format!("{p}. Calibration went on without sound; noise numbers are guesses."));
                Ok(None)
            }
            None => Ok(Some(room_spec)),
        }
    }

    /// Stop and start duty of a case fan: step down from 25% until it reads 0 RPM, then up until it turns.
    fn stop_start(&mut self, u: &Unit, curve: &[[f32; 2]]) -> R<(f32, f32)> {
        // The speed falls over seconds, so each step settles for 4 s. A step is below the stop point when the
        // speed is well under what the measured curve predicts for that duty.
        self.set(&u.id, CASE_QUIET_PCT, false)?;
        self.wait(4.0)?;
        let mut stop = CASE_QUIET_PCT;
        let mut d = CASE_QUIET_PCT;
        while d >= 3.0 && rpm_of(&self.snap, &u.id).unwrap_or(0.0) > 0.0 {
            let next = d - 3.0;
            self.set(&u.id, next, false)?;
            self.wait(3.0)?;
            let r = rpm_of(&self.snap, &u.id).unwrap_or(0.0);
            if r <= 0.0 || r < 0.7 * expected_rpm(curve, next) {
                break;
            }
            stop = next;
            d = next;
        }
        let stop = stop.max(5.0);
        // Back up from just below the stop point until it turns, 2 s per step.
        let mut d = (d - 3.0).max(0.0);
        loop {
            self.set(&u.id, d, false)?;
            self.wait(2.0)?;
            if rpm_of(&self.snap, &u.id).unwrap_or(0.0) > 0.0 || d >= 100.0 {
                break;
            }
            d += 3.0;
        }
        let start = (d + 3.0).clamp(stop, 100.0);
        Ok((start, stop))
    }

    /// Step 3 for one group: its room, then 4 duties with recordings, then the stop search for case fans.
    fn measure(&mut self, units: &mut [Unit], gi: usize, room: &mut Option<dsp::Spectrum>) -> R<()> {
        let mut u = units[gi].clone();
        self.quiet_others(units, &[gi])?;
        self.hold(&u, quiet_pct(u.role), true)?;
        self.wait(1.0)?;
        let mut room_db = room.as_ref().map(|r| r.level());
        let mut sound = room.is_some();
        if sound {
            if let Some(r) = self.record(6.0)? {
                let spec = dsp::Spectrum::of(&r);
                let drift = room_db.map_or(0.0, |d| (spec.level() - d).abs());
                if drift > 3.0 {
                    self.note(format!("The room changed by {drift:.1} dB while measuring {}; measured again.", u.name));
                    if let Some(r2) = self.record(6.0)? {
                        *room = Some(dsp::Spectrum::of(&r2));
                    }
                } else {
                    *room = Some(spec);
                }
                room_db = room.as_ref().map(|r| r.level());
            } else {
                sound = false;
            }
        }
        let duties: &[f32] = if u.role == Role::Gpu { &[100.0, 75.0, 50.0, 30.0] } else { &[100.0, 70.0, 45.0, 25.0] };
        self.say(3, format!("Measuring {} at {} duties", u.name, duties.len()), 0.0);
        for &d in duties {
            self.hold(&u, d, true)?;
            self.wait(3.0)?;
            let rpm = rpm_of(&self.snap, &u.id).unwrap_or(0.0);
            let samples = if sound {
                self.record(6.0)?
            } else {
                self.wait(6.0)?;
                None
            };
            match (samples, room.as_ref(), room_db) {
                (Some(s), Some(r), Some(rdb)) if !s.is_empty() => {
                    let raw = dsp::Spectrum::of(&s);
                    let minus = raw.minus(r);
                    if raw.level() - rdb >= 3.0 {
                        u.pts.push([rpm, minus.level()]);
                    }
                    u.spectra.push((rpm, minus));
                }
                _ => {}
            }
            u.map.push([d, rpm]);
        }
        u.map.sort_by(|a, b| a[0].total_cmp(&b[0]));
        // Keep only points that rise in both speed and RPM. A bad reading drops out.
        let mut kept: Vec<[f32; 2]> = Vec::new();
        for p in u.map.clone() {
            if p[1] > 0.0 && kept.last().is_none_or(|l| p[1] > l[1]) {
                kept.push(p);
            }
        }
        if kept.len() < 2 {
            return fail(format!("{} did not show a steady speed at several duties", u.name));
        }
        if u.role == Role::Case {
            let (start, stop) = self.stop_start(&u, &kept)?;
            u.start = start;
            u.stop = stop;
            if kept[0][0] > stop {
                kept.insert(0, [stop, 0.0]);
            }
        } else {
            u.start = FLOOR_PCT.max(kept[0][0]);
            u.stop = if u.role == Role::Gpu { GPU_FLOOR_PCT } else { FLOOR_PCT };
            if u.role == Role::Gpu {
                u.start = GPU_FLOOR_PCT;
            }
        }
        u.max_rpm = kept.last().map_or(0.0, |p| p[1]);
        u.map = kept;
        self.give_back(&u.id);
        units[gi] = u;
        Ok(())
    }

    /// Step 3, all groups, then the pairs of similar case fans that may beat.
    fn sweep(&mut self, units: &mut [Unit], room: &mut Option<dsp::Spectrum>) -> R<()> {
        for gi in 0..units.len() {
            let left = 280.0 - 46.0 * gi as f32;
            self.say(3, format!("Measuring {}", units[gi].name), left.max(0.0));
            self.measure(units, gi, room)?;
        }
        self.beat_pairs(units, room.is_some())
    }

    /// Two case fans with nearly equal top speed are run together, and the throb is measured.
    fn beat_pairs(&mut self, units: &[Unit], sound: bool) -> R<()> {
        for a in 0..units.len() {
            for b in a + 1..units.len() {
                let (x, y) = (&units[a], &units[b]);
                let similar = x.role == Role::Case
                    && y.role == Role::Case
                    && (x.max_rpm - y.max_rpm).abs() < 0.1 * x.max_rpm.max(y.max_rpm);
                if !similar || !sound {
                    continue;
                }
                self.say(3, format!("Listening for throb between {} and {}", x.name, y.name), 0.0);
                self.quiet_others(units, &[a, b])?;
                self.hold(x, 70.0, true)?;
                self.hold(y, 70.0, true)?;
                self.wait(4.0)?;
                let beat = self.record(6.0)?.and_then(|s| dsp::beat(&s)).filter(|(_, d)| *d > 0.15);
                if let Some((hz, depth)) = beat {
                    self.note(format!(
                        "{} and {} throb together at {hz:.1} Hz (depth {depth:.2}); their speeds are too close.",
                        x.name, y.name
                    ));
                }
                self.give_back(&x.id);
                self.give_back(&y.id);
            }
        }
        Ok(())
    }
}

/// The 8 Plackett-Burman runs for up to 7 groups: 7 cyclic shifts of a 7-run design, then all low.
/// `true` is high. Only the first `n` columns are used.
fn design(n: usize) -> Vec<Vec<bool>> {
    let g = [1, 1, 1, 0, 1, 0, 0];
    (0..8).map(|i| (0..n).map(|j| i < 7 && g[(j + 7 - i) % 7] == 1).collect()).collect()
}

/// Settled CPU and GPU temperatures from the samples of a run, with the watts and the speeds it had.
struct CoolRun {
    run: Run,
}

impl Cal<'_, '_> {
    /// Waits, with the load on, until the reported watts stop moving (at most 15 s).
    fn wait_watts(&mut self) -> R<()> {
        let mut same = 0;
        let mut last: Option<(f32, f32)> = None;
        let t0 = self.now;
        while self.now - t0 < 15.0 && same < 4 {
            self.tick()?;
            let w = self.snap.cpu_watts.zip(self.snap.gpu_watts);
            same = match (w, last) {
                (Some((a, b)), Some((c, d))) if (a - c).abs() < 1.0 && (b - d).abs() < 1.0 => same + 1,
                _ => 0,
            };
            last = w;
        }
        Ok(())
    }

    /// One 60 s run with the duties from `high`. Samples every 0.5 s, temperatures from 3 s on.
    /// `None` if the CPU reached `hot` first: the run is dropped, and the caller lightens the load.
    fn cool_run(&mut self, units: &[Unit], high: &[bool], hot: Option<f32>) -> R<Option<CoolRun>> {
        for (u, &h) in units.iter().zip(high) {
            let pct = match (h, u.role) {
                (true, _) => 100.0,
                (false, Role::Gpu) => 40.0,
                (false, _) => 35.0,
            };
            self.hold(u, pct, true)?;
        }
        let t0 = self.now;
        let (mut cpu, mut gpu) = (Vec::new(), Vec::new());
        let (mut watts, mut rpm_sum) = (Vec::new(), vec![0.0f32; units.len()]);
        let mut n_speed = 0;
        while self.now - t0 < 60.0 - 1e-3 {
            self.tick()?;
            let t = self.now - t0;
            if hot.is_some_and(|h| temp(&self.snap, "cpu").is_some_and(|c| c >= h)) {
                return Ok(None);
            }
            if t >= 3.0 {
                if let Some(c) = temp(&self.snap, "cpu") {
                    cpu.push([t, c]);
                }
                if let Some(g) = temp(&self.snap, "nvml0") {
                    gpu.push([t, g]);
                }
            }
            if let Some((a, b)) = self.snap.cpu_watts.zip(self.snap.gpu_watts) {
                watts.push((a, b));
            }
            // Speeds are the mean of the last 20 s.
            if t >= 40.0 {
                n_speed += 1;
                for (s, u) in rpm_sum.iter_mut().zip(units) {
                    *s += rpm_of(&self.snap, &u.id).unwrap_or(0.0) / u.max_rpm.max(1.0);
                }
            }
        }
        if cpu.iter().all(|p| p[1] == cpu[0][1]) {
            return fail("the CPU sensor reads the same value for a whole run; it is stuck");
        }
        let (_, tc) = model::settle(&[cpu.clone()]).map_err(|e| Stop::Failed(format!("CPU cooling fit: {e}")))?;
        let (_, tg) = model::settle(&[gpu]).map_err(|e| Stop::Failed(format!("GPU cooling fit: {e}")))?;
        let mean = |f: fn(&(f32, f32)) -> f32, fallback: f32| -> f32 {
            if watts.is_empty() { fallback } else { watts.iter().map(f).sum::<f32>() / watts.len() as f32 }
        };
        let speeds = rpm_sum.iter().map(|s| s / n_speed.max(1) as f32).collect();
        let run = Run {
            p_cpu: mean(|w| w.0, FALLBACK_W[0]),
            p_gpu: mean(|w| w.1, FALLBACK_W[1]),
            speeds,
            cpu: tc[0],
            gpu: tg[0],
        };
        Ok(Some(CoolRun { run }))
    }

    /// Step 4: 8 loaded runs in Plackett-Burman order. A run that gets too hot is repeated lighter. Returns the
    /// runs and the idle watts, read before the load starts. No separate idle run: it would cost a minute.
    fn cooling(&mut self, units: &[Unit]) -> R<(Vec<Run>, [f32; 2])> {
        let n = units.len();
        let idle = [self.snap.cpu_watts.unwrap_or(IDLE_W[0]), self.snap.gpu_watts.unwrap_or(IDLE_W[1])];
        let mut runs: Vec<Run> = Vec::new();
        self.set_load(1.0, true)?;
        self.wait_watts()?;
        let mut order: Vec<usize> = (0..8).collect();
        let d = design(n);
        order.sort_by_key(|&i| std::cmp::Reverse(d[i].iter().filter(|&&h| h).count()));
        let mut share = 1.0f32;
        for (k, &i) in order.iter().enumerate() {
            self.say(4, format!("Heating the PC: run {} of 8", k + 1), 60.0 * (7 - k) as f32 + 45.0);
            loop {
                // A CPU that nears its limit gives no information about the fans, so the load comes down.
                let hot = (share > 0.5).then_some(87.0);
                match self.cool_run(units, &d[i], hot)? {
                    Some(r) => {
                        runs.push(r.run);
                        break;
                    }
                    None => {
                        share = (share - 0.25).max(0.5);
                        self.note(format!(
                            "The CPU got close to its limit; the load was lowered to {:.0}%.",
                            share * 100.0
                        ));
                        self.set_load(share, true)?;
                    }
                }
            }
        }
        self.set_load(0.0, false)?;
        Ok((runs, idle))
    }

    /// Settled temperatures at the given speeds under full load, with the measured speeds of the end.
    fn verify(&mut self, units: &[Unit], pcts: &[f32], heat: optimize::Heat) -> R<([f32; 2], Vec<f32>)> {
        self.say(5, "Checking the curves under full load", 45.0);
        for (u, &p) in units.iter().zip(pcts) {
            self.hold(u, p, p > 0.0)?;
        }
        self.set_load(1.0, true)?;
        let t0 = self.now;
        let (mut cpu, mut gpu) = (Vec::new(), Vec::new());
        while self.now - t0 < 45.0 - 1e-3 {
            self.tick()?;
            let t = self.now - t0;
            if let Some(c) = temp(&self.snap, "cpu") {
                cpu.push([t, c]);
            }
            if let Some(g) = temp(&self.snap, "nvml0") {
                gpu.push([t, g]);
            }
        }
        self.set_load(0.0, false)?;
        let (_, tc) = model::settle(&[cpu]).map_err(|e| Stop::Failed(format!("check fit: {e}")))?;
        let (_, tg) = model::settle(&[gpu]).map_err(|e| Stop::Failed(format!("check fit: {e}")))?;
        let _ = heat;
        let speeds = units.iter().map(|u| rpm_of(&self.snap, &u.id).unwrap_or(0.0) / u.max_rpm.max(1.0)).collect();
        Ok(([tc[0], tg[0]], speeds))
    }
}

/// The model's fan for one group: its map, noise law, tones, avoid bands and blade count.
fn fan_model(u: &Unit) -> FanModel {
    let noise = NoiseLaw::fit(&u.pts)
        // Without usable sound: 50 dB at each fan's own top speed, with the usual k of 50.
        .unwrap_or(NoiseLaw { a: 50.0 - 50.0 * u.max_rpm.max(1.0).log10(), k: 50.0 });
    let at: Vec<(f32, &dsp::Spectrum)> = u.spectra.iter().map(|(r, s)| (*r, s)).collect();
    let blades = dsp::blades(&at);
    let resonances = dsp::resonances(&at);
    // Tones: blade-pass harmonics and the resonances, less the 6 dB allowance of `model::cost`.
    let mut tones: Vec<[f32; 2]> = u
        .spectra
        .iter()
        .map(|(rpm, s)| {
            let db = s
                .tones()
                .iter()
                .filter(|t| {
                    let blade = blades.is_some_and(|n| {
                        (1..=4).any(|m| (t.hz - m as f32 * n as f32 * rpm / 60.0).abs() <= 0.03 * t.hz)
                    });
                    blade || resonances.iter().any(|f| (t.hz - f).abs() <= 0.03 * f)
                })
                .map(|t| t.prominence - 6.0)
                .fold(0.0f32, f32::max);
            [*rpm, db]
        })
        .collect();
    tones.sort_by(|a, b| a[0].total_cmp(&b[0]));
    tones.dedup_by(|a, b| a[0] == b[0]);
    // Avoid bands: the resonances, and speeds that stand well above the law of the others.
    let mut bands: Vec<[f32; 2]> = Vec::new();
    if let Some(n) = blades {
        bands.extend(resonances.iter().map(|f| f * 60.0 / n as f32).map(|r| [r * 0.95, r * 1.05]));
    }
    for (i, p) in u.pts.iter().enumerate() {
        let others: Vec<[f32; 2]> = u.pts.iter().enumerate().filter(|(j, _)| *j != i).map(|(_, q)| *q).collect();
        let law = NoiseLaw::fit(&others).filter(|_| others.len() >= 2);
        if law.is_some_and(|law| p[1] - (law.a + law.k * p[0].log10()) > 4.0) {
            bands.push([p[0] * 0.95, p[0] * 1.05]);
        }
    }
    bands.sort_by(|a, b| a[0].total_cmp(&b[0]));
    let mut merged: Vec<[f32; 2]> = Vec::new();
    for b in bands {
        match merged.last_mut() {
            Some(l) if b[0] <= l[1] => l[1] = l[1].max(b[1]),
            _ => merged.push(b),
        }
    }
    // Bands may not cover more than a quarter of the fan's RPM range.
    let (lo, hi) = (u.map.first().map_or(0.0, |p| p[1]), u.max_rpm);
    let cap = 0.25 * (hi - lo).max(0.0);
    let mut used = 0.0;
    merged.retain(|b| {
        used += b[1] - b[0];
        used <= cap
    });
    FanModel {
        id: u.id.clone(),
        role: u.role,
        map: u.map.clone(),
        start: u.start,
        stop: u.stop,
        noise,
        tones,
        avoid: merged,
        blades,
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
    out.fans.retain(|f| !units.iter().any(|u| u.members.contains(&f.id)));
    for u in units {
        for id in &u.members {
            out.fans.push(FanCfg {
                id: id.clone(),
                name: u.name.clone(),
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

/// Heat levels: the idle watts read at the start, and the highest watts of the loaded runs.
fn heat_of(runs: &[Run], idle: [f32; 2]) -> optimize::Heat {
    let top = |f: fn(&Run) -> f32, i: usize| runs.iter().map(f).fold(idle[i], f32::max);
    optimize::Heat { cpu: [idle[0], top(|r| r.p_cpu, 0)], gpu: [idle[1], top(|r| r.p_gpu, 1)] }
}

/// Predicted `[cpu, gpu]` of Balanced at full load, the measured ones, and the percents that were run.
fn check_balanced(
    c: &mut Cal,
    m: &Model,
    cfg: &Config,
    units: &[Unit],
    heat: optimize::Heat,
) -> R<([f32; 2], [f32; 2], Vec<f32>)> {
    let p = cfg
        .profiles
        .iter()
        .find(|p| p.name == "Balanced")
        .or_else(|| cfg.profiles.iter().find(|p| p.name == cfg.active))
        .ok_or_else(|| Stop::Failed("no Balanced profile".into()))?;
    let (pc, pg, pcts) = optimize::settle(m, &p.fans, heat.cpu[1], heat.gpu[1])
        .ok_or_else(|| Stop::Failed("the Balanced curves do not settle".into()))?;
    let (meas, _) = c.verify(units, &pcts, heat)?;
    Ok(([pc, pg], meas, pcts))
}

/// Step 5: fit, solve every profile, run Balanced under full load, refit once if it is off by more than 3 C.
fn solve_and_check(
    c: &mut Cal,
    cfg: &Config,
    units: &[Unit],
    mut runs: Vec<Run>,
    room_db: f32,
    idle: [f32; 2],
) -> R<Report> {
    c.say(5, "Fitting the cooling model", 45.0);
    let roles: Vec<Role> = units.iter().map(|u| u.role).collect();
    let (thermal, _) = Thermal::fit(&runs, &roles, 1.0).map_err(|e| Stop::Failed(format!("fit: {e}")))?;
    let mut model = Model { room_db, fans: units.iter().map(fan_model).collect(), thermal };
    let mut heat = heat_of(&runs, idle);
    let mut cfg_out = with_solutions(&model, cfg, heat, units)?;
    let (mut pred, mut meas, mut pcts) = check_balanced(c, &model, &cfg_out, units, heat)?;
    if (pred[0] - meas[0]).abs() > 3.0 || (pred[1] - meas[1]).abs() > 3.0 {
        c.note(format!(
            "The check was off by {:.1} C (CPU) and {:.1} C (GPU); the model was refitted once.",
            pred[0] - meas[0],
            pred[1] - meas[1]
        ));
        let speeds: Vec<f32> = model.fans.iter().zip(&pcts).map(|(f, &p)| f.rpm(p) / f.max_rpm()).collect();
        runs.push(Run { p_cpu: heat.cpu[1], p_gpu: heat.gpu[1], speeds, cpu: meas[0], gpu: meas[1] });
        model.thermal = Thermal::fit(&runs, &roles, 1.0).map_err(|e| Stop::Failed(format!("refit: {e}")))?.0;
        heat = heat_of(&runs, idle);
        cfg_out = with_solutions(&model, cfg, heat, units)?;
        (pred, meas, pcts) = check_balanced(c, &model, &cfg_out, units, heat)?;
    }
    if (pred[0] - meas[0]).abs() > 3.0 || (pred[1] - meas[1]).abs() > 3.0 {
        c.note(format!(
            "Still off after refitting: predicted {:.1}/{:.1} C, measured {:.1}/{:.1} C (CPU/GPU). The curves are a best guess.",
            pred[0], pred[1], meas[0], meas[1]
        ));
    }
    let sound = room_db != NO_MIC_ROOM_DB;
    let full = [heat.cpu[1], heat.gpu[1]];
    let mut rows = Vec::new();
    for (i, u) in units.iter().enumerate() {
        let f = &model.fans[i];
        let rpm = f.rpm(pcts[i]);
        let noise = f.db(rpm).map(|d| d - room_db).filter(|d| sound && *d >= 3.0);
        let mut sp: Vec<f32> = model.fans.iter().zip(&pcts).map(|(f, &p)| f.rpm(p) / f.max_rpm()).collect();
        let (c0, g0) = model.thermal.temps(full[0], full[1], &sp);
        sp[i] = f.rpm(u.stop) / f.max_rpm();
        let (c1, g1) = model.thermal.temps(full[0], full[1], &sp);
        rows.push(Row { id: u.id.clone(), name: u.name.clone(), noise, cooling: [c1 - c0, g1 - g0] });
    }
    Ok(Report { model, config: cfg_out, rows, check: [pred, meas], notes: Vec::new() })
}

/// The five steps of section 5.4, in order.
fn plan(c: &mut Cal, cfg: &Config) -> R<Report> {
    c.snap = c.rig.hw().read();
    if temp(&c.snap, "cpu").is_none() {
        return fail("The CPU temperature sensor gives no reading. Calibration needs it for its safety limit.");
    }
    c.sensors =
        ["cpu", "nvml0", "ite/temp4"].into_iter().filter(|id| c.snap.temps.iter().any(|t| t.id == *id)).collect();
    c.say(1, "Checking the fans", 840.0);
    let mut units = c.preflight(cfg)?;
    let mut room = c.mic_check(&units)?;
    c.sweep(&mut units, &mut room)?;
    let room_db = room.as_ref().map_or(NO_MIC_ROOM_DB, |r| r.level());
    let (runs, idle) = c.cooling(&units)?;
    let mut rep = solve_and_check(c, cfg, &units, runs, room_db, idle)?;
    rep.notes = c.notes.clone();
    Ok(rep)
}

/// Simulated seconds that may pass without an `extend` while load is on, as in `load::Load`.
const LOAD_DEADLINE_S: f32 = 1.0;
/// Sample rate and block of `Sim::record`; durations are rounded to whole blocks.
const SIM_BLOCK_S: f32 = 0.1;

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

    fn load(&mut self, cpu: f32, gpu: bool) -> Res<()> {
        self.since_extend = 0.0;
        if cpu <= 0.0 && !gpu {
            self.load_on = false;
            self.sim.load(30.0, 10.0);
            return Ok(());
        }
        // Idle 30/10 W, full 75/105 W, as in the plan.
        let c = 30.0 + 45.0 * cpu.clamp(0.0, 1.0);
        let g = if gpu { 105.0 } else { 10.0 };
        self.sim.load(c, g);
        self.load_on = true;
        self.dead = false;
        Ok(())
    }

    fn extend(&mut self) -> Res<()> {
        if self.dead {
            return Err("load stopped: deadline passed without extend".into());
        }
        self.since_extend = 0.0;
        Ok(())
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
        Load(f32, bool),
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
        no_mic: bool,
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
                no_mic: false,
            }
        }
        fn at(mut self, t: f32, what: Inject) -> Self {
            self.inject.push((t, what));
            self
        }
        /// Index of the last event of this kind, if any.
        fn last(&self, pred: impl Fn(&Ev) -> bool) -> Option<usize> {
            self.log.iter().rposition(pred)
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
            let fade = self.fade;
            self.rig.heard().map(|r| {
                r.map(|mut v| {
                    // Noise suppression: the steady sound fades by 6 dB over the recording.
                    if fade {
                        let n = v.len() as f32;
                        for (i, x) in v.iter_mut().enumerate() {
                            *x *= 1.0 - 0.5 * i as f32 / n;
                        }
                    }
                    v
                })
            })
        }
        fn load(&mut self, cpu: f32, gpu: bool) -> Res<()> {
            self.log.push(Ev::Load(cpu, gpu));
            self.load_on = cpu > 0.0 || gpu;
            self.rig.load(cpu, gpu)
        }
        fn extend(&mut self) -> Res<()> {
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
            self.rig.sim.read()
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
    fn full_run_on_three_pcs() {
        for seed in [1u64, 2, 3] {
            let mut sim = Sim::new(seed);
            let ids = sim_ids(&mut sim);
            let mut spy = Spy::new(&mut sim);
            let mut last = -1.0f32;
            let mut mono = true;
            let mut calls = 0;
            let res = run(&mut spy, &Config::default(), &mut |p: &Progress| {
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
            assert!(total < 16.0 * 60.0, "seed {seed}: {total} s of simulated time");
            for p in &rep.config.profiles {
                for f in &rep.model.fans {
                    assert!(p.fans.contains_key(&f.id), "{}: no drive for {}", p.name, f.id);
                }
            }
            back_to_normal(&mut sim);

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
            assert!(mae < 2.0, "seed {seed}: mean error {mae} C");

            // Balanced at full load: the true temperatures stay below the ceilings plus 2 C.
            let bal = rep.config.profiles.iter().find(|p| p.name == "Balanced").unwrap();
            let (pc, pg, pcts) = optimize::settle(&rep.model, &bal.fans, 75.0, 105.0).unwrap();
            let frac: Vec<f32> = rep.model.fans.iter().zip(&pcts).map(|(f, &p)| f.rpm(p) / f.max_rpm()).collect();
            let (tc, tg) = sim.truth(75.0, 105.0, &sim_rpm(&rep.model, &frac, &ids));
            assert!(tc <= 82.0 && tg <= 74.0, "seed {seed}: balanced reaches {tc} / {tg} C");
            println!(
                "seed {seed}: sim time {:.0} s, {calls} progress calls, mean error {mae:.2} C, worst {worst:.2} C, \
                 Balanced full load predicted {pc:.1}/{pg:.1} C, true {tc:.1}/{tg:.1} C, notes {:?}",
                total, rep.notes
            );
        }
    }

    #[test]
    fn user_stop_at_twelve_moments() {
        let mut sim = Sim::new(4);
        for k in 1..=12u32 {
            let stop_at = 80 * k; // progress calls, every 0.5 s of simulated time
            let mut calls = 0;
            let mut spy = Spy::new(&mut sim);
            let res = run(&mut spy, &Config::default(), &mut |_: &Progress| {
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
        // Injection times: 100 s is in the sweep, 500 s in the cooling runs.
        let cases: Vec<(&str, Vec<Inject>, &str, f32)> = vec![
            ("cpu sensor", vec![Inject::Fault(Fault::SensorMissing("cpu".into()))], "CPU", 100.0),
            ("cpu sensor", vec![Inject::Fault(Fault::SensorMissing("cpu".into()))], "CPU", 500.0),
            ("stalled", board_gpu(Fault::Stalled), "0 RPM", 100.0),
            // At 500 s the GPU may already be near its limit, which stops the run first.
            ("stalled", board_gpu(Fault::Stalled), "reached", 500.0),
            ("stolen", board_gpu(|id| Fault::Stolen(id, 33.0)), "another program", 100.0),
            ("stolen", board_gpu(|id| Fault::Stolen(id, 33.0)), "another program", 500.0),
            ("write", board_gpu(Fault::WriteFails), "could not set", 100.0),
            ("write", board_gpu(Fault::WriteFails), "could not set", 500.0),
            ("overheat", vec![Inject::Watts(400.0, 400.0)], "reached", 100.0),
            ("overheat", vec![Inject::Watts(400.0, 400.0)], "reached", 500.0),
            ("stuck", vec![Inject::Fault(Fault::SensorStuck("cpu".into()))], "stuck", 500.0),
        ];
        for (name, faults, word, at) in cases {
            let mut sim = Sim::new(5);
            let mut spy = Spy::new(&mut sim);
            for f in faults {
                spy = spy.at(at, f);
            }
            let res = run(&mut spy, &Config::default(), &mut |_: &Progress| true);
            let log = spy.log.clone();
            drop(spy);
            let Err(Stop::Failed(msg)) = res else { panic!("{name} at {at}: {res:?}") };
            assert!(msg.contains(word), "{name} at {at}: '{msg}' does not say '{word}'");
            assert!(log.contains(&Ev::Load(0.0, false)), "{name}: the load was never switched off");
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
        let res = run(&mut spy, &Config::default(), &mut |p: &Progress| {
            assert!(p.step != 3, "panic at step 3 for the test");
            true
        });
        drop(spy);
        let Err(Stop::Failed(msg)) = res else { panic!("{res:?}") };
        assert!(msg.contains("panic at step 3"), "{msg}");
        back_to_normal(&mut sim);
    }

    #[test]
    fn no_microphone_and_a_fading_one_both_finish_with_notes() {
        for (no_mic, fade) in [(true, false), (false, true)] {
            let mut sim = Sim::new(7);
            let mut spy = Spy::new(&mut sim);
            spy.no_mic = no_mic;
            spy.fade = fade;
            let rep = run(&mut spy, &Config::default(), &mut |_: &Progress| true);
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
        let res = run(&mut spy, &Config::default(), &mut |_: &Progress| true);
        let (gap, bad) = (spy.max_gap, spy.bad_extend);
        drop(spy);
        assert!(res.is_ok(), "{res:?}");
        assert!(gap <= 1.0, "beat gap {gap} s while a fan was held");
        assert_eq!(bad, 0);
    }
}
