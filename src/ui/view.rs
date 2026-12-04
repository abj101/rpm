//! The main window without Windows: layout, state, editing and drawing. `ui.rs` feeds it input and shows the canvas.

use super::{
    air::Air,
    draw::{Align, Button, Canvas, Ink, Rect, text_width},
    scene::{Look, Scene},
};
use crate::{
    app::{Calibration, Setup, Shared},
    audio::Mic,
    calibrate::{Progress, Report},
    config::{Config, Drive, FanCfg, Profile, Role},
    hw::{Fan, Mode},
    model::{FanModel, Model},
    monitor::{self, Heard},
    optimize::{self, Forecast, interp},
    rig::{Rig, Slot},
    shell::Startup,
};
use std::{
    cell::RefCell,
    collections::{BTreeMap, VecDeque},
    sync::Arc,
};

/// My Rig: the PC, its popup and dropdowns. See rig_panel.rs.
#[path = "rig_panel.rs"]
mod rig_panel;
use rig_panel::{Ctl, RigPick};

/// Setup: the first start and Settings > Calibrate. See setup.rs.
#[path = "setup.rs"]
mod setup;
use setup::SetupCtl;
pub use setup::first_start;

/// Window content in unscaled pixels.
pub const WIDTH: i32 = 512;
pub const HEIGHT: i32 = 472;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    Tab,
    BackTab,
    Enter,
    Escape,
    Space,
    Delete,
    Backspace,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
}

/// Positions in unscaled pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Input {
    Down(i32, i32),
    /// Second press of a double click, instead of `Down`.
    Double(i32, i32),
    /// Press of the right button.
    Right(i32, i32),
    Move(i32, i32),
    Up(i32, i32),
    Key(Key),
    Char(char),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    /// Use these settings now, without storing them.
    Apply(Box<Config>),
    /// Use and store them.
    Save(Box<Config>),
    Pause,
    Resume,
    /// Listen with the microphone and answer with `View::hear`, or stop listening.
    Listen(bool),
    /// The user wants to calibrate: answer with `View::mics`.
    ListMics,
    /// With this `audio::Mic::id`, or without sound.
    Calibrate(Option<String>),
    /// Stop a running calibration.
    StopCalibration,
    /// The user accepted the report: use and store its config and its model.
    Use(Arc<Report>),
    /// The result was dealt with: clear `Shared::calibration`.
    DismissCalibration,
    /// The user wants the settings: answer with `View::open_settings`.
    Settings,
    /// Start with Windows like this from now on.
    Startup(Startup),
    /// Close the window. rpm goes on in the tray.
    Close,
    /// Drag the window by its title bar from here on.
    MoveWindow,
    /// Spin this fan at full speed for this many seconds after the last change (Find it, and the setup).
    /// The result comes as `Setup`.
    Spin(String, f32),
    /// Check every fan (the setup's first step). The result comes as `Setup`.
    CheckFans,
    /// Store the rig, at once. Not part of Save and Revert.
    SaveRig(Box<Rig>),
}

// Layout, unscaled. Every control has one rect, used for both drawing and hit tests: a constant here, or a
// function of the view for the parts that move with the tab (`list_row`, `stage`, ...).
const TITLE_H: i32 = 20;
const PROFILE: Rect = Rect::new(10, 26, 144, 22);
/// Starts the long run. Drawn disabled while a calibration panel is shown.
const OPTIMIZE: Rect = Rect::new(162, 26, 86, 22);
/// Switches the microphone. Its level is right of it.
const MIC: Rect = Rect::new(256, 26, 27, 22);
/// "+10 dB" is 49 px. Beside it the temperatures get exactly the width of their widest text (three digits), with one
/// space between the two parts: with two spaces the level and the temperatures would not fit in the 191 px before
/// the cog. `widest_texts_fit` checks it.
const LEVEL: Rect = Rect::new(286, 26, 50, 22);
const TEMPS: Rect = Rect::new(338, 26, 133, 22);
const COG: Rect = Rect::new(474, 26, 28, 22);
/// The fan list: two columns of three rows.
const LIST: Rect = Rect::new(8, 52, 496, 70);
const ROW_H: i32 = 22;
const VISIBLE: usize = 6;
/// Top of the tab row, right under the fan list, and the line under the tabs.
const TABS_Y: i32 = 128;
const TAB_LINE: i32 = TABS_Y + 20;
const REVERT: Rect = Rect::new(390, TABS_Y - 1, 56, 18);
const SAVE: Rect = Rect::new(454, TABS_Y - 1, 48, 18);
/// Content of the lower half ends above the footer line.
const FOOT_LINE: i32 = 448;
const CONTENT_END: i32 = 446;
/// Fan picture of a row, and how many of them make it turn by one blade.
const FAN: i32 = 20;
const FRAMES: usize = 32;
const BLADES: f32 = 7.0;
/// A picture cannot show 25 turns a second, so it shows one for this many. At 3300 rpm a blade then moves by a third of
/// the gap to the next one from frame to frame: with more, it would seem to turn backwards.
const SLOWER: f32 = 40.0;

/// Folder tabs of the lower half: name, left edge and width. Their rects come from `View::panel_tabs`.
const TAB_NAMES: [(Panel, &str, i32, i32); 4] = [
    (Panel::Curve, "Fan curve", 12, 88),
    (Panel::Rig, "My Rig", 104, 72),
    (Panel::Sound, "Noise", 180, 64),
    (Panel::Compare, "Compare", 248, 80),
];

// Noise tab: the number on the left, the waveform above the level of the last 80 seconds on the right.
const BIG_Y: i32 = 244;
/// What the number is compared with, below it. Both are in the middle of this width.
const SIDE: Rect = Rect::new(8, 292, 144, 16);
const SOUND_TEXT: Rect = Rect::new(16, 266, 480, 16);
const TURN_ON: Rect = Rect::new(166, 294, 180, 24);
/// Under the number, in the middle of the left column.
const TURN_OFF: Rect = Rect::new(8, 322, 144, 24);
const WAVE: Rect = Rect::new(178, 160, 326, 122);
const HISTORY: Rect = Rect::new(178, 302, 326, 122);
/// Columns of the level graph per second.
const PER_SEC: usize = 4;

// Compare tab: a row of bars per profile, for one thing that the PC does.
/// Name, load of the CPU and of the GPU (1 is as in the calibration), button.
const SCENES: [(&str, [f32; 2], Rect); 4] = [
    ("Idle", [0.0, 0.0], Rect::new(122, 158, 60, 22)),
    ("Light use", [0.3, 0.1], Rect::new(188, 158, 86, 22)),
    ("Gaming", [0.4, 1.0], Rect::new(280, 158, 76, 22)),
    ("Full load", [1.0, 1.0], Rect::new(362, 158, 86, 22)),
];
const CMP_HEAD: i32 = 194;
/// The rows are spread over the height that is left, but not further apart than `CMP_H`.
const CMP_ROW: i32 = 216;
const CMP_H: i32 = 52;
const CMP_ROWS: usize = 6;
/// Longest bar.
const CMP_BAR: i32 = 72;
const CMP_EMPTY: &str = "Optimize first: it measures how loud each fan is and how well it cools. Then this shows the noise and the temperatures of every profile.";

// Fan curve tab: a toolbar, then the plot. Its controls are one row under the tab row.
const MODE: Rect = Rect::new(12, 157, 118, 22);
const TAB_CPU: Rect = Rect::new(138, 157, 80, 22);
const TAB_GPU: Rect = Rect::new(224, 157, 80, 22);
/// Which sensor sets the speed of the selected fan.
const LEADER: Rect = Rect::new(308, 157, 76, 22);
/// Fixed speed and "Same as": the slider, then its value. Both end before `INFO`.
const SLIDER: Rect = Rect::new(138, 159, 170, 18);
const SLIDER_VALUE: Rect = Rect::new(312, 157, 72, 22);
const INFO: Rect = Rect::new(392, 157, 110, 22);
const PLOT: Rect = Rect::new(52, 187, 452, 235);
const PLOT_PAD: i32 = 8;
/// Footer: a line, then the status on the left and the version on the right.
const STATUS: Rect = Rect::new(10, 452, 440, 16);
/// Rows of the Edit fan window. Limits has only the last four.
const FAN_FIELDS: [(Focus, &str, &str); 6] = [
    (Focus::Name, "Name", ""),
    (Focus::Role, "Role", ""),
    (Focus::Min, "Min", "Slowest it may turn"),
    (Focus::Max, "Max", "Fastest, unless the PC is hot"),
    (Focus::Start, "Start", "Enough to start turning"),
    (Focus::Stop, "Stop", "Below this it stands still"),
];
const PROFILE_DLG: Rect = Rect::new(40, 24, 432, 352);
/// Taller than before: the first-start steps are reached from here.
const SETTINGS_DLG: Rect = Rect::new(76, 36, 360, 272);
const SET_BOOT: Rect = Rect::new(96, 74, 320, 18);
const SET_DELAY: Rect = Rect::new(170, 98, 190, 22);
const SET_HIDDEN: Rect = Rect::new(115, 124, 300, 18);
const SET_TURN: Rect = Rect::new(96, 162, 320, 18);
/// Closes the dialog without storing it, and starts the first-start steps.
const SET_CALIBRATE: Rect = Rect::new(96, 226, 120, 24);
const SET_ABOUT: Rect = Rect::new(224, 226, 190, 24);
const SET_OK: Rect = Rect::new(336, 270, 80, 24);
const SET_CANCEL: Rect = Rect::new(244, 270, 80, 24);
/// Seconds between signing in and the start of rpm.
const DELAYS: [(u32, &str); 3] = [(0, "Right after sign-in"), (30, "30 seconds later"), (120, "2 minutes later")];

// Calibration panel, right under the fan list. Its buttons sit on one row, y 440.
const CAL_WIDTH: i32 = 480;
const CAL_TEXT_Y: i32 = 146;
const CAL_MIC_LABEL: Rect = Rect::new(16, 222, 90, 22);
const CAL_MIC: Rect = Rect::new(110, 222, 300, 22);
const CAL_HINT: Rect = Rect::new(16, 254, 480, 16);
const CAL_STEP: Rect = Rect::new(16, 148, 480, 16);
const CAL_BAR: Rect = Rect::new(16, 174, 480, 14);
const CAL_LEFT: Rect = Rect::new(16, 200, 480, 16);
const CAL_LEVEL: Rect = Rect::new(16, 222, 480, 16);
const CAL_CAPTION: Rect = Rect::new(16, 140, 480, 16);
const CAL_HEAD_Y: i32 = 164;
const CAL_ROW_Y: i32 = 184;
const CAL_ROWS: usize = 6;
const CAL_CHECK: Rect = Rect::new(16, 312, 480, 16);
const CAL_NOTE_Y: i32 = 340;
const NOTE_LINES: usize = 5;
const CAL_FAIL_LINES: usize = 8;
const CAL_CANCEL: Rect = Rect::new(328, 440, 80, 24);
const CAL_START: Rect = Rect::new(420, 440, 80, 24);
const CAL_STOP: Rect = Rect::new(420, 440, 80, 24);
const CAL_DISCARD: Rect = Rect::new(16, 440, 80, 24);
const CAL_MORE: Rect = Rect::new(108, 440, 80, 24);
const CAL_COMPARE: Rect = Rect::new(308, 440, 100, 24);
const CAL_USE: Rect = Rect::new(420, 440, 80, 24);
const CAL_OK: Rect = Rect::new(420, 440, 80, 24);
/// Updates without an answer to Start before the panel gives up.
const WAIT_UPDATES: u8 = 10;
/// Longest microphone name in the popup, in characters.
const MAX_MIC: usize = 40;
const ASK_TEXT: &str = "This takes about 20 minutes. The fans will get loud and the PC hot. Put the microphone where your head is, close other programs and keep the room quiet.";

// Starting curves for a fan that leaves BIOS control (PLAN section 8 and the task brief).
const CPU_CURVE: [[f32; 2]; 4] = [[40.0, 30.0], [60.0, 45.0], [75.0, 75.0], [85.0, 100.0]];
const CASE_GPU_CURVE: [[f32; 2]; 3] = [[45.0, 25.0], [60.0, 45.0], [75.0, 80.0]];
const GPU_CURVE: [[f32; 2]; 4] = [[50.0, 0.0], [60.0, 40.0], [75.0, 70.0], [83.0, 100.0]];

const T_MIN: f32 = 20.0;
const T_MAX: f32 = 100.0;
const ROLES: [Role; 5] = [Role::Cpu, Role::Pump, Role::Case, Role::Gpu, Role::Unknown];
const MAX_TEXT: usize = 40;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Tab {
    Cpu,
    Gpu,
}

/// What the lower half shows.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Panel {
    Curve,
    /// Placeholder for now. Its list of fans is short.
    Rig,
    Sound,
    Compare,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Focus {
    Profile,
    Optimize,
    Mic,
    Settings,
    Fans,
    Panel(Panel),
    /// A control of My Rig.
    Rig(Ctl),
    /// A control of the setup.
    Wizard(SetupCtl),
    TurnOn,
    /// Index into `SCENES`.
    Scene(usize),
    Mode,
    CpuTab,
    GpuTab,
    Curve,
    Slider,
    Info,
    Revert,
    Save,
    // Dialogs.
    Name,
    Role,
    Min,
    Max,
    Start,
    Stop,
    CpuCeil,
    GpuCeil,
    Gamma,
    StopCase,
    StopGpu,
    Apps,
    Boot,
    Delay,
    Hidden,
    Turn,
    Ok,
    Cancel,
    /// Settings: starts the first-start steps.
    Setup,
    // Calibration panel.
    CalMic,
    CalCancel,
    CalStart,
    CalStop,
    CalMore,
    CalDiscard,
    CalCompare,
    CalUse,
    CalOk,
}

/// One fan on screen. A card with two fans is one row. `ids` lists every fan of the row.
#[derive(Clone, Debug)]
struct Row {
    ids: Vec<String>,
    rpm: Option<f32>,
    mode: Mode,
    duty: Option<f32>,
}

impl Row {
    fn key(&self) -> &str {
        &self.ids[0]
    }
    fn card(&self) -> bool {
        is_card(self.key())
    }
}

#[derive(Clone, Debug)]
enum Drag {
    Point(usize),
    Slider(Vec<String>),
    Gamma,
    /// A press on the PC: its position, the view's angles then, and whether it has moved.
    Turn {
        at: (i32, i32),
        angles: (f32, f32),
        moved: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
enum Choice {
    Curve,
    Fixed,
    Same(String),
    Firmware,
}

/// What a menu item does when picked.
#[derive(Clone, Debug, PartialEq)]
enum Pick {
    Sep,
    Profile(usize),
    Edit,
    New,
    Delete,
    Pause,
    Mode(Choice),
    Role(Role),
    Delay(u32),
    /// Index into the usable microphones, `None` for "No microphone".
    Mic(Option<usize>),
    Rig(RigPick),
    /// A place of the setup's "Where" popup.
    Where(Slot),
}

#[derive(Clone, Debug)]
struct Menu {
    rect: Rect,
    /// Label, pick, ticked.
    items: Vec<(String, Pick, bool)>,
    hot: usize,
}

#[derive(Clone, Debug)]
enum Dialog {
    Fan {
        /// Only the four numbers, for My Rig, where name and role are beside it.
        limits: bool,
        ids: Vec<String>,
        name: String,
        role: Role,
        min: String,
        max: String,
        start: String,
        stop: String,
        msg: String,
    },
    Profile {
        /// `None` for a new profile, which is only added on OK.
        index: Option<usize>,
        /// The profile being edited, or the copy for a new one. Its fans are kept.
        base: Profile,
        name: String,
        cpu: String,
        gpu: String,
        /// 0 = Cooler, 1 = Quieter. Mapped to gamma on OK.
        slider: f32,
        stop_case: bool,
        stop_gpu: bool,
        apps: String,
        msg: String,
    },
    Settings {
        start: Startup,
        /// rpm starts with Windows at the moment.
        was_on: bool,
        turn: bool,
    },
}

enum Step {
    Keep,
    Close,
    Pick(Pick),
}

/// The calibration panel. Everything but `Off` replaces the lower half of the window.
#[derive(Clone, Debug)]
enum Cal {
    Off,
    /// The question. `mics` are the usable ones, `pick` the chosen one, `reason` why none is usable.
    Ask {
        mics: Vec<Mic>,
        pick: Option<usize>,
        reason: Option<String>,
    },
    /// Start was pressed; counts the updates that came without an answer.
    Starting {
        ticks: u8,
    },
    Running {
        p: Progress,
        stopping: bool,
    },
    /// `old` is the config before calibration. `hear_old` says which one is applied now.
    Done {
        report: Arc<Report>,
        old: Box<Config>,
        old_model: Option<Model>,
        hear_old: bool,
        page: usize,
    },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq)]
enum Listening {
    Off,
    Opening,
    /// The name of the microphone.
    On(String),
}

/// What the microphone heard since it was switched on.
#[derive(Clone, Debug)]
struct Sound {
    state: Listening,
    /// Lowest and highest sample per 10 ms, newest last.
    wave: VecDeque<[f32; 2]>,
    /// Level in dB of full scale, and the profile in force, per column of the graph. Newest last.
    history: VecDeque<(f32, String)>,
    /// Power summed up for the next column, and how many pieces are in it.
    sum: (f32, usize),
    /// Power, averaged over about a second.
    slow: Option<f32>,
    quietest: f32,
}

impl Sound {
    fn new(state: Listening) -> Self {
        let (wave, history) = (VecDeque::new(), VecDeque::new());
        Self { state, wave, history, sum: (0.0, 0), slow: None, quietest: f32::INFINITY }
    }
}

/// One profile in the comparison.
#[derive(Clone, Debug)]
struct Line {
    name: String,
    /// `None` for the stored version of a profile with unsaved changes.
    profile: Option<usize>,
    active: bool,
    at: Option<Forecast>,
}

pub struct View {
    /// What is shown and edited.
    cfg: Config,
    /// What is stored on disk. "Revert" goes back to it.
    stored: Config,
    model: Option<Model>,
    rows: Vec<Row>,
    /// Key of the selected row, so that a new reading does not move the selection.
    sel: Option<String>,
    top: usize,
    tab: Tab,
    point: usize,
    focus: Focus,
    /// The user moves the focus with Tab, so it is shown. A click ends that.
    tabbed: bool,
    drag: Option<Drag>,
    menu: Option<Menu>,
    dialog: Option<Dialog>,
    message: Option<String>,
    /// CPU and GPU temperature, `None` when invalid.
    temps: [Option<f32>; 2],
    alerts: Vec<String>,
    idle: bool,
    /// The profile a running program chose, if any.
    running: String,
    /// Set when a click closed a menu: the second click of a double click is then ignored.
    swallow_double: bool,
    cal: Cal,
    /// Set when a calibration state appeared by itself or by a press: key presses are ignored until
    /// the next update, so that a key held down cannot start or stop anything by surprise.
    guard: bool,
    /// Use, Discard or OK was pressed: a calibration result that `Shared` still has is hidden until
    /// `Shared` has none.
    dismissed: bool,
    panel: Panel,
    sound: Sound,
    /// The fan picture at `FRAMES` angles within one blade.
    frames: Vec<Canvas>,
    /// Speed shown and angle in turns, by row key.
    spins: BTreeMap<String, (f32, f32)>,
    /// What the profiles are compared at: index into `SCENES`.
    scene: usize,
    lines: Vec<Line>,
    /// What `lines` was calculated from.
    lines_of: Option<(Config, Config, usize)>,
    /// My Rig: what the PC has. Stored at once, outside `cfg`.
    rig: Rig,
    /// The PC of My Rig, drawn in `draw(&self)`, so it needs the RefCell.
    pc: RefCell<Scene>,
    air: Air,
    /// The selected slot, normalised: a cooler or the card is one slot. `sel` is its list row.
    slot: Option<Slot>,
    /// The free slot under the pointer.
    hover: Option<Slot>,
    /// The name being typed, while the name field of a fan is open.
    name_edit: Option<String>,
    /// Find it is on for this fan. `spin_seen`: its spin has begun.
    finding: Option<String>,
    spin_seen: bool,
    /// The list has selected a row once. Until then, the first row is selected.
    listed: bool,
    /// The setup, while it is on. Its drafts live in it until its end.
    setup: Option<setup::Wizard>,
    /// What the hardware calls each fan, by id: a name the user has not changed is replaced by a place's name.
    hw_names: BTreeMap<String, String>,
}

impl View {
    /// `cfg` is what is stored. Fans that it does not list yet are added from the first snapshot
    /// with a guessed role, and stay under firmware control until the user changes that.
    pub fn new(cfg: Config, model: Option<Model>) -> Self {
        Self {
            stored: cfg.clone(),
            cfg,
            model,
            rows: Vec::new(),
            sel: None,
            top: 0,
            tab: Tab::Cpu,
            point: 0,
            focus: Focus::Fans,
            tabbed: false,
            drag: None,
            menu: None,
            dialog: None,
            message: None,
            temps: [None, None],
            alerts: Vec::new(),
            idle: false,
            running: String::new(),
            swallow_double: false,
            cal: Cal::Off,
            guard: false,
            dismissed: false,
            panel: Panel::Curve,
            sound: Sound::new(Listening::Off),
            frames: fan_frames(FAN),
            spins: BTreeMap::new(),
            scene: 2,
            lines: Vec::new(),
            lines_of: None,
            rig: Rig::default(),
            pc: RefCell::new(Scene::new()),
            air: Air::default(),
            slot: None,
            hover: None,
            name_edit: None,
            finding: None,
            spin_seen: false,
            listed: false,
            setup: None,
            hw_names: BTreeMap::new(),
        }
    }

    /// Turns the fan pictures on by `dt` seconds. The fans glide to their speeds even when they do not turn, as the
    /// airflow sketch needs their speeds. The sketch moves on only where it is shown.
    pub fn spin(&mut self, dt: f32) {
        let turning = self.turning();
        for row in &self.rows {
            let (rpm, turn) = self.spins.entry(row.key().into()).or_default();
            // Glides to a new speed, as readings come once a second.
            *rpm += (finite(row.rpm).unwrap_or(0.0) - *rpm) * (2.0 * dt).min(1.0);
            if turning {
                *turn = (*turn + *rpm / 60.0 / SLOWER * dt).rem_euclid(1.0);
            }
        }
        if self.air_moves() {
            self.air_step(dt);
        }
    }

    /// From the microphone, after `Action::Listen(true)`.
    pub fn hear(&mut self, h: Heard) {
        let s = &mut self.sound;
        match h {
            Heard::Open(name) => s.state = Listening::On(name),
            Heard::Failed(why) => {
                self.deaf();
                self.message = Some(why);
            }
            Heard::Sound { wave, db } => {
                let power = 10f32.powf(db / 10.0);
                s.slow = Some(s.slow.map_or(power, |p| p + (power - p) / monitor::RATE_HZ as f32));
                s.wave.extend(wave);
                s.sum = (s.sum.0 + power, s.sum.1 + 1);
                if s.sum.1 == monitor::RATE_HZ / PER_SEC {
                    let level = 10.0 * (s.sum.0 / s.sum.1 as f32).log10();
                    s.history.push_back((level, self.running.clone()));
                    s.quietest = s.quietest.min(level);
                    s.sum = (0.0, 0);
                }
                s.wave.drain(..s.wave.len().saturating_sub(WAVE.w as usize - 2));
                s.history.drain(..s.history.len().saturating_sub(HISTORY.w as usize - 2));
            }
        }
    }

    /// The microphone is off.
    pub fn deaf(&mut self) {
        self.sound = Sound::new(Listening::Off);
    }

    /// New readings, once per second. Must not disturb what the user is doing. Returns the actions that a
    /// calibration change needs (the report opens with its config applied).
    pub fn update(&mut self, s: &Shared) -> Vec<Action> {
        self.guard = false;
        let snap = &s.status.snapshot;
        for f in &snap.fans {
            self.hw_names.insert(f.id.clone(), guess(f).name);
            if !self.cfg.fans.iter().any(|c| c.id == f.id) {
                let c = guess(f);
                self.cfg.fans.push(c.clone());
                self.stored.fans.push(c);
            }
        }
        let temp = |pred: fn(&str) -> bool| snap.temps.iter().find(|t| pred(&t.id)).and_then(|t| finite(t.celsius));
        self.temps = [temp(|id| id == "cpu"), temp(|id| is_card(id) && !id.contains('/'))];
        self.idle = s.idle;
        self.running = s.profile.clone();
        self.alerts = s.status.alerts.clone();
        self.rows = build_rows(&snap.fans);
        let keep = self.sel.as_ref().is_some_and(|k| self.rows.iter().any(|r| r.key() == k));
        // No selection is kept when the user made it: My Rig clears it for a slot without a fan.
        // During the setup the list has no selection.
        if self.setup.is_none() && !keep && (self.sel.is_some() || !self.listed) {
            self.sel = None;
            if let Some(k) = self.rows.first().map(|r| r.key().to_string()) {
                self.select(k);
                self.listed = true;
            }
        }
        self.scroll();
        let seen = match &s.calibration {
            None => {
                self.dismissed = false;
                None
            }
            Some(Calibration::Running(p)) => {
                self.dismissed = false;
                Some(Calibration::Running(p.clone()))
            }
            Some(_) if self.dismissed => None,
            Some(c) => Some(c.clone()),
        };
        let mut acts = self.cal_update(seen);
        acts.extend(self.setup_update(&s.setup));
        acts.extend(self.find_update(&s.setup));
        self.compare_profiles();
        acts
    }

    pub fn input(&mut self, i: Input) -> Vec<Action> {
        let acts = self.input_to(i);
        self.compare_profiles();
        acts
    }

    fn input_to(&mut self, i: Input) -> Vec<Action> {
        match i {
            Input::Key(Key::Tab | Key::BackTab) => self.tabbed = true,
            Input::Down(..) | Input::Double(..) | Input::Right(..) => self.tabbed = false,
            _ => {}
        }
        // Any press or key dismisses a message, so it stays until the user has seen it.
        if matches!(i, Input::Down(..) | Input::Key(_)) {
            self.message = None;
        }
        if self.guard && matches!(i, Input::Key(_)) {
            return vec![];
        }
        let acts = self.route(i);
        // First, so that it cannot stop what the other actions start.
        let mut all = self.leave_find();
        all.extend(acts);
        all
    }

    /// To what is on top: the menu, the dialog, the setup, the calibration or the main window.
    fn route(&mut self, i: Input) -> Vec<Action> {
        if self.menu.is_some() {
            return self.menu_input(i);
        }
        if self.dialog.is_some() {
            if matches!(i, Input::Down(..) | Input::Double(..) | Input::Char(_) | Input::Key(_)) {
                self.set_message_in_dialog(String::new());
            }
            return self.dialog_input(match i {
                // A quick second click on a check box counts.
                Input::Double(x, y) => Input::Down(x, y),
                i => i,
            });
        }
        if self.setup.is_some() {
            return self.setup_input(i);
        }
        if self.cal_active() {
            return self.cal_input(i);
        }
        self.main_input(i)
    }

    /// The whole window, always `WIDTH` x `HEIGHT`.
    pub fn draw(&self) -> Canvas {
        let mut c = Canvas::new(WIDTH, HEIGHT);
        c.rings = self.tabbed;
        self.draw_main(&mut c);
        if let Some(d) = &self.dialog {
            self.draw_dialog(&mut c, d);
        }
        if let Some(m) = &self.menu {
            draw_menu(&mut c, m);
        }
        c
    }

    /// The last save failed, or another message for the user. Shown until dismissed.
    pub fn message(&mut self, text: &str) {
        self.message = Some(text.into());
    }

    /// Answer to `Action::ListMics`: opens the question with the usable microphones, the default preselected.
    pub fn mics(&mut self, mics: Vec<Mic>) {
        if self.cal_active() {
            return;
        }
        let reason = mics.iter().find_map(|m| m.refuse.clone());
        let usable: Vec<Mic> = mics.into_iter().filter(|m| m.refuse.is_none()).collect();
        let pick = usable.iter().position(|m| m.default).or((!usable.is_empty()).then_some(0));
        let reason = if usable.is_empty() { reason } else { None };
        self.enter(Cal::Ask { mics: usable, pick, reason });
    }

    /// These settings are on disk now.
    pub fn saved(&mut self, cfg: Config) {
        self.stored = cfg;
    }

    /// For the tray icon: what its tip says.
    pub fn summary(&self) -> String {
        let name = if self.running.is_empty() { &self.cfg.active } else { &self.running };
        let state = if self.idle { "not controlling" } else { name };
        format!("rpm: {state}\nCPU {}°  GPU {}°", temp_text(self.temps[0]), temp_text(self.temps[1]))
    }

    /// For the tray menu: name and whether it is the chosen one.
    pub fn profiles(&self) -> Vec<(String, bool)> {
        self.cfg.profiles.iter().map(|p| (p.name.clone(), p.name == self.cfg.active)).collect()
    }

    /// Belongs to the config of the last action.
    pub fn model(&self) -> Option<&Model> {
        self.model.as_ref()
    }

    /// Calibration is on screen. The tray menu must not interfere. The setup does not count: its Pause still works.
    pub fn busy(&self) -> bool {
        !matches!(self.cal, Cal::Off)
    }

    pub fn idle(&self) -> bool {
        self.idle
    }

    /// The fans in the window turn.
    pub fn turning(&self) -> bool {
        !self.cfg.still_fans
    }

    /// Answer to `Action::Settings`. Its Calibrate button starts the setup.
    pub fn open_settings(&mut self, start: Startup) {
        self.dialog = Some(Dialog::Settings { start, was_on: start.on, turn: self.turning() });
        self.focus = Focus::Boot;
    }

    // ----- layout ------------------------------------------------------------------------

    /// The `j`th row on screen, filled column by column.
    fn list_row(&self, j: usize) -> Rect {
        let (col, row) = ((j / 3) as i32, (j % 3) as i32);
        // Inside the frame with a gap at both sides and at the divider.
        Rect::new(LIST.x + 2 + col * 248, LIST.y + 2 + row * ROW_H, 244, ROW_H)
    }

    /// The folder tabs of the lower half, with their rects.
    fn panel_tabs(&self) -> [(Panel, &'static str, Rect); 4] {
        TAB_NAMES.map(|(p, name, x, w)| (p, name, Rect::new(x, TABS_Y, w, 21)))
    }

    /// The content under the tab row, down to the footer. Its rect for My Rig, and the same for the other tabs.
    fn stage(&self) -> Rect {
        // The setup has no tabs: its content starts right under the line of the short list.
        let y = if self.setup.is_some() { TABS_Y } else { TAB_LINE } + 1;
        Rect::new(1, y, WIDTH - 2, CONTENT_END - y)
    }

    /// Every control of the main window in its current state, in Tab order: top row, list, tabs, then the
    /// content. Drawing and clicks use the same rects. The tests check that none overlaps another.
    fn controls(&self) -> Vec<(Focus, Rect)> {
        if self.setup.is_some() {
            return self.setup_controls();
        }
        let mut v = vec![
            (Focus::Profile, PROFILE),
            (Focus::Optimize, OPTIMIZE),
            (Focus::Mic, MIC),
            (Focus::Settings, COG),
            (Focus::Fans, LIST),
        ];
        v.extend(self.panel_tabs().map(|(p, _, r)| (Focus::Panel(p), r)));
        v.extend([(Focus::Revert, REVERT), (Focus::Save, SAVE)]);
        match self.panel {
            Panel::Curve => {
                v.push((Focus::Mode, MODE));
                match self.drive_kind() {
                    Some(Drive::Curve { .. }) => v.extend([(Focus::CpuTab, TAB_CPU), (Focus::GpuTab, TAB_GPU)]),
                    Some(Drive::Manual(_) | Drive::Same { .. }) => v.push((Focus::Slider, SLIDER)),
                    _ => {}
                }
                v.push((Focus::Info, INFO));
                if self.curve().is_some() {
                    v.push((Focus::Curve, PLOT));
                }
            }
            Panel::Rig => v.extend(self.rig_controls().into_iter().map(|(c, r)| (Focus::Rig(c), r))),
            Panel::Sound => v.push((Focus::TurnOn, self.mic_button())),
            Panel::Compare if !self.lines.is_empty() => {
                v.extend(SCENES.iter().enumerate().map(|(i, s)| (Focus::Scene(i), s.2)));
            }
            Panel::Compare => {}
        }
        v
    }

    // ----- state helpers -------------------------------------------------------------------

    fn active(&self) -> usize {
        self.cfg.profiles.iter().position(|p| p.name == self.cfg.active).unwrap_or(0)
    }

    fn drive(&self, id: &str) -> Drive {
        self.cfg.profiles[self.active()].fans.get(id).cloned().unwrap_or(Drive::Firmware)
    }

    fn name_of(&self, id: &str) -> String {
        if let Some(n) = self.setup.as_ref().and_then(|w| w.named.get(id)) {
            return n.name.clone();
        }
        self.cfg.fans.iter().find(|f| f.id == id).map_or(id.to_string(), |f| f.name.clone())
    }

    fn role_of(&self, id: &str) -> Role {
        self.cfg.fans.iter().find(|f| f.id == id).map_or(Role::Case, |f| f.role)
    }

    fn model_fan(&self, id: &str) -> Option<&FanModel> {
        self.model.as_ref()?.fans.iter().find(|f| f.id == id)
    }

    fn sel_idx(&self) -> Option<usize> {
        let k = self.sel.as_ref()?;
        self.rows.iter().position(|r| r.key() == k)
    }

    fn sel_row(&self) -> Option<&Row> {
        self.rows.get(self.sel_idx()?)
    }

    fn dirty(&self) -> bool {
        self.cfg != self.stored
    }

    fn apply(&self) -> Action {
        Action::Apply(Box::new(self.cfg.clone()))
    }

    /// Selects a list row. On My Rig, also the first slot linked to it.
    fn select(&mut self, key: String) {
        self.tab = self.leader(&key);
        self.slot = self.slot_of_row(&key);
        self.sel = Some(key);
        self.point = 0;
        self.scroll();
    }

    fn scroll(&mut self) {
        let Some(i) = self.sel_idx() else {
            self.top = 0;
            return;
        };
        if i < self.top {
            self.top = i;
        } else if i >= self.top + VISIBLE {
            self.top = i + 1 - VISIBLE;
        }
        self.top = self.top.min(self.rows.len().saturating_sub(VISIBLE));
    }

    fn move_sel(&mut self, d: i32) {
        if self.rows.is_empty() {
            return;
        }
        let i = self.sel_idx().unwrap_or(0) as i32;
        let j = (i + d).clamp(0, self.rows.len() as i32 - 1) as usize;
        let key = self.rows[j].key().to_string();
        self.select(key);
    }

    /// The sensor that sets this fan's speed: with two curves the one that asks for more right now, as in
    /// `control`. A sensor without a reading counts as full speed, also as in `control`.
    fn leader(&self, key: &str) -> Tab {
        let gpu_leads = match self.drive(key) {
            Drive::Curve { cpu, gpu } if !cpu.is_empty() && !gpu.is_empty() => {
                let asks = |c: &[[f32; 2]], t: Option<f32>| t.map_or(100.0, |t| interp(c, t));
                asks(&gpu, self.temps[1]) > asks(&cpu, self.temps[0])
            }
            Drive::Curve { cpu, gpu } if cpu.len() + gpu.len() > 0 => cpu.is_empty(),
            _ => is_card(key),
        };
        if gpu_leads { Tab::Gpu } else { Tab::Cpu }
    }

    /// The curve shown for the selected row and tab, if the row is in curve mode.
    fn curve(&self) -> Option<Vec<[f32; 2]>> {
        let row = self.sel_row()?;
        let Drive::Curve { cpu, gpu } = self.drive(row.key()) else { return None };
        Some(if self.tab == Tab::Cpu { cpu } else { gpu })
    }

    fn mode_label(&self, row: &Row) -> String {
        match self.drive(row.key()) {
            Drive::Curve { .. } => "Curve".into(),
            Drive::Manual(_) => "Fixed speed".into(),
            Drive::Same { fan, .. } => format!("Same as {}", self.name_of(&fan)),
            Drive::Firmware if row.card() => "Card".into(),
            Drive::Firmware => "BIOS".into(),
        }
    }

    fn profile_label(&self) -> String {
        if !self.running.is_empty() && self.running != self.cfg.active {
            format!("{} (by app)", self.running)
        } else if self.idle {
            format!("{} (idle)", self.cfg.active)
        } else {
            self.cfg.active.clone()
        }
    }

    fn status_line(&self) -> String {
        if let Some(m) = &self.message {
            return m.clone();
        }
        if let Some(first) = self.alerts.first() {
            let more = self.alerts.len() - 1;
            return if more > 0 { format!("+{more} more. {first}") } else { first.clone() };
        }
        if let Some(line) = self.spin_status() {
            return line;
        }
        if self.idle {
            return "rpm is not controlling the fans.".into();
        }
        if self.dirty() {
            return "Changes are not saved yet. Save keeps them.".into();
        }
        match (self.panel, &self.sound.state) {
            (Panel::Curve, _) => "Drag points. Double-click adds. Right-click removes.".into(),
            (Panel::Rig, _) => self.rig_status(),
            (Panel::Sound, Listening::On(name)) => format!("{}. Nothing is recorded.", short(name)),
            (Panel::Sound, _) => String::new(),
            (Panel::Compare, _) if self.lines.is_empty() => String::new(),
            (Panel::Compare, _) => "Shorter bars are quieter and cooler. Click a profile to use it.".into(),
        }
    }

    /// Writes `ids` into the active profile, one drive for each fan. A fan that becomes "Same as"
    /// is no longer independent, so fans that followed it go back to the BIOS.
    fn set_drive(&mut self, ids: &[String], d: Drive) {
        let i = self.active();
        let p = &mut self.cfg.profiles[i];
        if let Drive::Same { .. } = d {
            let followers: Vec<String> = p
                .fans
                .iter()
                .filter(|(_, v)| matches!(v, Drive::Same { fan, .. } if ids.contains(fan)))
                .map(|(k, _)| k.clone())
                .collect();
            for k in followers {
                p.fans.insert(k, Drive::Firmware);
            }
        }
        for id in ids {
            p.fans.insert(id.clone(), d.clone());
        }
    }

    /// Edits the curve of the selected row and tab. Every fan of the row gets the same curve.
    /// Returns whether `f` changed something.
    fn with_curve(&mut self, f: impl FnOnce(&mut Vec<[f32; 2]>, &mut usize) -> bool) -> bool {
        let Some(row) = self.sel_row().cloned() else { return false };
        let (tab, pi) = (self.tab, self.active());
        let p = &mut self.cfg.profiles[pi];
        let Some(Drive::Curve { cpu, gpu }) = p.fans.get_mut(row.key()) else { return false };
        let list = if tab == Tab::Cpu { cpu } else { gpu };
        if !f(list, &mut self.point) {
            return false;
        }
        let d = p.fans[row.key()].clone();
        for id in &row.ids[1..] {
            p.fans.insert(id.clone(), d.clone());
        }
        true
    }

    fn set_message_in_dialog(&mut self, text: String) {
        match &mut self.dialog {
            Some(Dialog::Fan { msg, .. } | Dialog::Profile { msg, .. }) => *msg = text,
            Some(Dialog::Settings { .. }) | None => {}
        }
    }

    fn cancel(&mut self) -> Vec<Action> {
        self.dialog = None;
        self.focus = Focus::Fans;
        vec![]
    }

    // ----- main window input ---------------------------------------------------------------

    fn main_input(&mut self, i: Input) -> Vec<Action> {
        if self.name_edit.is_some() {
            // While a name is typed, keys go to it. Any other press leaves the field, and that stores the name.
            match i {
                Input::Char(c) if !c.is_control() => {
                    self.type_name(c);
                    return vec![];
                }
                Input::Key(Key::Space) => {
                    self.type_name(' ');
                    return vec![];
                }
                Input::Key(Key::Backspace) => {
                    if let Some(s) = &mut self.name_edit {
                        s.pop();
                    }
                    return vec![];
                }
                Input::Key(Key::Escape) => {
                    self.name_edit = None;
                    return vec![];
                }
                Input::Key(Key::Enter) => return self.commit_name(),
                // The release of the click that opened the field is not a leave.
                Input::Move(..) | Input::Up(..) => {}
                _ => {
                    let mut acts = self.commit_name();
                    acts.extend(self.main_dispatch(i));
                    return acts;
                }
            }
        }
        self.main_dispatch(i)
    }

    fn main_dispatch(&mut self, i: Input) -> Vec<Action> {
        match i {
            Input::Down(x, y) => self.main_down(x, y),
            Input::Double(x, y) => {
                if std::mem::take(&mut self.swallow_double) {
                    return vec![];
                }
                let plot = self.panel == Panel::Curve && PLOT.contains(x, y);
                if plot { self.add_at(x, y) } else { self.main_down(x, y) }
            }
            Input::Move(x, y) => {
                self.drag_move(x, y);
                self.rig_hover(x, y);
                vec![]
            }
            Input::Right(x, y) => self.remove_at(x, y),
            Input::Up(..) => self.drag_end(),
            Input::Key(k) => self.main_key(k),
            Input::Char(_) => vec![],
        }
    }

    fn main_down(&mut self, x: i32, y: i32) -> Vec<Action> {
        if y < TITLE_H {
            return vec![title_action(x, y)];
        }
        if PROFILE.contains(x, y) {
            self.focus = Focus::Profile;
            self.open_profile_menu();
            return vec![];
        }
        if LIST.contains(x, y) {
            let hit = (0..VISIBLE).find(|&j| self.list_row(j).contains(x, y));
            if let Some(row) = hit.and_then(|j| self.rows.get(self.top + j)) {
                let key = row.key().to_string();
                self.select(key);
            }
            self.focus = Focus::Fans;
            return vec![];
        }
        if MIC.contains(x, y) {
            self.focus = Focus::Mic;
            return self.switch_mic();
        }
        if COG.contains(x, y) {
            self.focus = Focus::Settings;
            return vec![Action::Settings];
        }
        if let Some((p, ..)) = self.panel_tabs().into_iter().find(|p| p.2.contains(x, y)) {
            self.show_panel(p);
            return vec![];
        }
        if OPTIMIZE.contains(x, y) {
            return self.buttons_at(x, y);
        }
        match self.panel {
            Panel::Curve => {}
            Panel::Rig => return self.rig_down(x, y),
            Panel::Sound => return self.sound_down(x, y),
            Panel::Compare => return self.compare_down(x, y),
        }
        if MODE.contains(x, y) {
            self.focus = Focus::Mode;
            self.open_mode_menu();
            return vec![];
        }
        // The slider takes their place in the other modes.
        if self.curve().is_some() && (TAB_CPU.contains(x, y) || TAB_GPU.contains(x, y)) {
            self.set_tab(if TAB_CPU.contains(x, y) { Tab::Cpu } else { Tab::Gpu });
            return vec![];
        }
        if SLIDER.inset(-4).contains(x, y) && self.is_slider_mode() {
            self.focus = Focus::Slider;
            let ids = self.sel_row().map(|r| r.ids.clone()).unwrap_or_default();
            self.drag = Some(Drag::Slider(ids));
            self.slider_to(x);
            return vec![];
        }
        if self.curve().is_some() && PLOT.contains(x, y) {
            self.focus = Focus::Curve;
            let list = self.curve().unwrap_or_default();
            if let Some(i) = point_at(PLOT.inset(PLOT_PAD), &list, x, y) {
                self.point = i;
                self.drag = Some(Drag::Point(i));
            }
            return vec![];
        }
        self.buttons_at(x, y)
    }

    fn show_panel(&mut self, p: Panel) {
        self.panel = p;
        self.focus = Focus::Panel(p);
        if p == Panel::Rig {
            // The current row, as a list click on it would select.
            let key = self.sel.as_deref().filter(|_| !self.rig.clean);
            self.slot = key.and_then(|k| self.slot_of_row(k));
        } else if self.sel.is_none()
            && let Some(k) = self.rows.first().map(|r| r.key().to_string())
        {
            // The other tabs always have a row.
            self.select(k);
        }
    }

    /// Switching it on shows what it hears.
    fn switch_mic(&mut self) -> Vec<Action> {
        let on = self.sound.state == Listening::Off;
        self.sound = Sound::new(if on { Listening::Opening } else { Listening::Off });
        self.focus = Focus::Mic;
        if on {
            self.panel = Panel::Sound;
        }
        vec![Action::Listen(on)]
    }

    /// The button of the Noise tab. It switches the microphone, as the one at the top does.
    fn mic_button(&self) -> Rect {
        if self.sound.state == Listening::Off { TURN_ON } else { TURN_OFF }
    }

    fn sound_down(&mut self, x: i32, y: i32) -> Vec<Action> {
        if self.mic_button().contains(x, y) {
            return self.switch_mic();
        }
        self.buttons_at(x, y)
    }

    fn compare_down(&mut self, x: i32, y: i32) -> Vec<Action> {
        if self.lines.is_empty() {
            return self.buttons_at(x, y);
        }
        if let Some(i) = SCENES.iter().position(|s| s.2.contains(x, y)) {
            self.scene = i;
            self.focus = Focus::Scene(i);
            return vec![];
        }
        let line = self.lines.iter().enumerate().find(|(n, _)| self.compare_row(*n).contains(x, y));
        if let Some((_, l)) = line {
            return l.profile.map_or(vec![], |i| self.choose_profile(i));
        }
        self.buttons_at(x, y)
    }

    /// Recalculates the comparison if it is on screen and something that it depends on has changed.
    fn compare_profiles(&mut self) {
        if self.panel != Panel::Compare || self.cal_active() {
            // The calibration may change the model.
            self.lines_of = None;
            return;
        }
        let same = |o: &(Config, Config, usize)| o.0 == self.cfg && o.1 == self.stored && o.2 == self.scene;
        if self.lines_of.as_ref().is_some_and(same) {
            return;
        }
        self.lines_of = Some((self.cfg.clone(), self.stored.clone(), self.scene));
        self.lines.clear();
        let Some(m) = &self.model else { return };
        let active = self.active();
        let line = |name: &str, p: &Profile, profile: Option<usize>| Line {
            name: name.into(),
            profile,
            active: profile == Some(active),
            at: optimize::forecast(m, &p.fans, SCENES[self.scene].1),
        };
        let mut lines = Vec::new();
        for (i, p) in self.cfg.profiles.iter().enumerate() {
            lines.push(line(&p.name, p, Some(i)));
            let old = self.stored.profiles.iter().find(|o| o.name == p.name && o.fans != p.fans);
            if let Some(old) = old.filter(|_| i == active) {
                lines.push(line("as saved", old, None));
            }
        }
        // With more profiles than rows: from the chosen one on, if it would not fit.
        let first = lines.iter().position(|l| l.active).unwrap_or(0);
        let skip = if first + 2 > CMP_ROWS { first } else { 0 };
        self.lines = lines.into_iter().skip(skip).take(CMP_ROWS).collect();
    }

    /// Level that counts as 0 dB, and what it is.
    fn reference(&self) -> (f32, &'static str) {
        match self.model.as_ref().and_then(Model::room) {
            Some(room) => (room, "above quiet room"),
            None => (self.sound.quietest, "above quietest"),
        }
    }

    /// What the microphone hears now, in dB over the reference.
    fn heard(&self) -> Option<f32> {
        let db = 10.0 * self.sound.slow?.log10() - self.reference().0;
        db.is_finite().then_some(db)
    }

    /// Buttons that are the same on every tab. `Edit fan` only exists on the fan curve tab.
    fn buttons_at(&mut self, x: i32, y: i32) -> Vec<Action> {
        if OPTIMIZE.contains(x, y) {
            self.focus = Focus::Optimize;
            return self.ask();
        }
        if self.panel == Panel::Curve && INFO.contains(x, y) {
            self.focus = Focus::Info;
            return self.open_fan_dialog(false);
        }
        if REVERT.contains(x, y) {
            self.focus = Focus::Revert;
            return self.revert();
        }
        if SAVE.contains(x, y) {
            self.focus = Focus::Save;
            return self.save();
        }
        vec![]
    }

    fn is_slider_mode(&self) -> bool {
        self.sel_row().is_some_and(|r| matches!(self.drive(r.key()), Drive::Manual(_) | Drive::Same { .. }))
    }

    fn set_tab(&mut self, t: Tab) {
        self.tab = t;
        self.point = 0;
        self.focus = if t == Tab::Cpu { Focus::CpuTab } else { Focus::GpuTab };
    }

    /// Slider position under pointer `x` becomes the value of the drive. Not an action: `drag_end` sends it.
    fn slider_to(&mut self, x: i32) {
        let frac = ((x - SLIDER.x - 6) as f32 / (SLIDER.w - 12) as f32).clamp(0.0, 1.0);
        let Some(Drag::Slider(ids)) = self.drag.clone() else { return };
        match self.drive(&ids[0]) {
            Drive::Manual(_) => self.set_drive(&ids, Drive::Manual((frac * 100.0).round())),
            Drive::Same { fan, .. } => {
                self.set_drive(&ids, Drive::Same { fan, offset: (frac * 100.0).round() - 50.0 });
            }
            _ => {}
        }
    }

    fn drag_move(&mut self, x: i32, y: i32) {
        match self.drag.clone() {
            Some(Drag::Point(i)) => {
                let (t, v) = (t_at(PLOT.inset(PLOT_PAD), x), v_at(PLOT.inset(PLOT_PAD), y));
                self.with_curve(|list, point| {
                    *point = i;
                    set_point(list, i, t, v)
                });
            }
            Some(Drag::Slider(_)) => self.slider_to(x),
            Some(Drag::Gamma) => self.gamma_to(x),
            Some(Drag::Turn { at, angles, moved }) => self.rig_drag(x, y, at, angles, moved),
            None => {}
        }
    }

    fn drag_end(&mut self) -> Vec<Action> {
        match self.drag.take() {
            Some(Drag::Point(_) | Drag::Slider(_)) => vec![self.apply()],
            // A press that did not move is a click on the PC.
            Some(Drag::Turn { at, moved, .. }) => {
                if moved {
                    vec![]
                } else if self.setup.is_some() {
                    self.setup_click(at)
                } else {
                    self.rig_click(at)
                }
            }
            Some(Drag::Gamma) | None => vec![],
        }
    }

    /// Double-click on empty plot space adds a point. Ignored where a point already is.
    fn add_at(&mut self, x: i32, y: i32) -> Vec<Action> {
        if self.curve().is_none() || !PLOT.contains(x, y) {
            return vec![];
        }
        let inner = PLOT.inset(PLOT_PAD);
        let (t, v) = (t_at(inner, x), v_at(inner, y));
        if self.with_curve(|list, point| match add_point(list, t, v) {
            Some(i) => {
                *point = i;
                true
            }
            None => false,
        }) {
            vec![self.apply()]
        } else {
            vec![]
        }
    }

    /// Right click on a point of the curve removes it. The last one stays.
    fn remove_at(&mut self, x: i32, y: i32) -> Vec<Action> {
        let list = self.curve().filter(|_| self.panel == Panel::Curve && self.drag.is_none()).unwrap_or_default();
        let Some(i) = point_at(PLOT.inset(PLOT_PAD), &list, x, y) else { return vec![] };
        self.focus = Focus::Curve;
        self.point = i;
        if self.with_curve(del_point) { vec![self.apply()] } else { vec![] }
    }

    fn main_key(&mut self, k: Key) -> Vec<Action> {
        self.swallow_double = false;
        if self.focus == Focus::Rig(Ctl::Stage) && self.rig_stage_key(k) {
            return vec![];
        }
        // On My Rig, Escape takes the selected slot away: the popup closes, the dropdowns come back.
        if k == Key::Escape && self.panel == Panel::Rig {
            self.choose_in_rig(None, None);
            return vec![];
        }
        match k {
            Key::Tab => self.cycle(1),
            Key::BackTab => self.cycle(-1),
            Key::Enter => self.press(true),
            Key::Space => self.press(false),
            Key::Up => match self.focus {
                Focus::Fans => {
                    self.move_sel(-1);
                    vec![]
                }
                Focus::Curve => self.nudge_point(0, 1),
                Focus::Slider => self.nudge_slider(1.0),
                _ => vec![],
            },
            Key::Down => match self.focus {
                Focus::Fans => {
                    self.move_sel(1);
                    vec![]
                }
                Focus::Curve => self.nudge_point(0, -1),
                Focus::Slider => self.nudge_slider(-1.0),
                _ => vec![],
            },
            // The list has two columns of three: Left and Right move one column, as in `list_row`.
            Key::Left => match self.focus {
                Focus::Curve => self.nudge_point(-1, 0),
                Focus::Slider => self.nudge_slider(-1.0),
                Focus::Fans => {
                    self.move_sel(-3);
                    vec![]
                }
                _ => vec![],
            },
            Key::Right => match self.focus {
                Focus::Curve => self.nudge_point(1, 0),
                Focus::Slider => self.nudge_slider(1.0),
                Focus::Fans => {
                    self.move_sel(3);
                    vec![]
                }
                _ => vec![],
            },
            Key::Home if self.focus == Focus::Fans && !self.rows.is_empty() => {
                let key = self.rows[0].key().to_string();
                self.select(key);
                vec![]
            }
            Key::End if self.focus == Focus::Fans && !self.rows.is_empty() => {
                let key = self.rows[self.rows.len() - 1].key().to_string();
                self.select(key);
                vec![]
            }
            _ => vec![],
        }
    }

    /// Enter and Space on the focused control. Enter falls back to the default button (Save).
    fn press(&mut self, enter: bool) -> Vec<Action> {
        match self.focus {
            Focus::Profile => {
                self.open_profile_menu();
                vec![]
            }
            Focus::Mode => {
                self.open_mode_menu();
                vec![]
            }
            Focus::Mic | Focus::TurnOn => self.switch_mic(),
            Focus::Settings => vec![Action::Settings],
            Focus::Panel(p) => {
                self.show_panel(p);
                vec![]
            }
            Focus::Scene(i) => {
                self.scene = i;
                vec![]
            }
            Focus::CpuTab => {
                self.set_tab(Tab::Cpu);
                vec![]
            }
            Focus::GpuTab => {
                self.set_tab(Tab::Gpu);
                vec![]
            }
            Focus::Optimize => self.ask(),
            Focus::Info => self.open_fan_dialog(false),
            Focus::Revert => self.revert(),
            Focus::Save => self.save(),
            Focus::Rig(c) => self.rig_press(c),
            _ if enter => self.save(),
            _ => vec![],
        }
    }

    fn nudge_slider(&mut self, d: f32) -> Vec<Action> {
        let Some(row) = self.sel_row().cloned() else { return vec![] };
        let next = match self.drive(row.key()) {
            Drive::Manual(v) => Drive::Manual((v + d).clamp(0.0, 100.0)),
            Drive::Same { fan, offset } => Drive::Same { fan, offset: (offset + d).clamp(-50.0, 50.0) },
            _ => return vec![],
        };
        self.set_drive(&row.ids, next);
        vec![self.apply()]
    }

    /// Moves the selected point by whole degrees and percents.
    fn nudge_point(&mut self, dt: i32, dv: i32) -> Vec<Action> {
        let changed = self.with_curve(|list, point| {
            if list.is_empty() {
                return false;
            }
            let i = (*point).min(list.len() - 1);
            let [t, v] = list[i];
            set_point(list, i, t + dt as f32, v + dv as f32)
        });
        if changed { vec![self.apply()] } else { vec![] }
    }

    fn cycle(&mut self, d: i32) -> Vec<Action> {
        let stops = self.stops();
        let i = stops.iter().position(|&f| f == self.focus).map_or(0, |i| i as i32);
        let n = stops.len() as i32;
        self.focus = stops[((i + d).rem_euclid(n)) as usize];
        vec![]
    }

    /// Focus stops of the main window, in Tab order, for the current state.
    fn stops(&self) -> Vec<Focus> {
        self.controls().into_iter().map(|c| c.0).collect()
    }

    fn drive_kind(&self) -> Option<Drive> {
        self.sel_row().map(|r| self.drive(r.key()))
    }

    fn revert(&mut self) -> Vec<Action> {
        self.cfg = self.stored.clone();
        self.point = 0;
        self.drag = None;
        let keep = self.sel.as_ref().is_some_and(|k| self.rows.iter().any(|r| r.key() == k));
        if !keep {
            self.sel = None;
            if let Some(k) = self.rows.first().map(|r| r.key().to_string()) {
                self.select(k);
            }
        }
        vec![self.apply()]
    }

    /// Save is disabled when nothing differs from the file, so Enter on another control does nothing then either.
    fn save(&mut self) -> Vec<Action> {
        if !self.dirty() {
            return vec![];
        }
        vec![Action::Save(Box::new(self.cfg.clone()))]
    }

    // ----- menus ---------------------------------------------------------------------------

    fn open_profile_menu(&mut self) {
        let mut items: Vec<(String, Pick, bool)> = self
            .cfg
            .profiles
            .iter()
            .enumerate()
            .map(|(i, p)| (p.name.clone(), Pick::Profile(i), p.name == self.cfg.active))
            .collect();
        let sep = || (String::new(), Pick::Sep, false);
        items.push(sep());
        items.push(("Edit Profile...".into(), Pick::Edit, false));
        items.push(("New Profile".into(), Pick::New, false));
        items.push(("Delete Profile".into(), Pick::Delete, false));
        items.push(sep());
        items.push((if self.idle { "Resume" } else { "Pause rpm" }.into(), Pick::Pause, false));
        self.menu = Some(Menu::new(PROFILE.x, PROFILE.y + PROFILE.h, items));
    }

    fn open_mode_menu(&mut self) {
        let Some(row) = self.sel_row().cloned() else { return };
        let cur = self.drive(row.key());
        let mut items = vec![
            ("Curve".to_string(), Pick::Mode(Choice::Curve), matches!(cur, Drive::Curve { .. })),
            ("Fixed speed".to_string(), Pick::Mode(Choice::Fixed), matches!(cur, Drive::Manual(_))),
        ];
        // A fan may follow any other fan that is itself independent.
        for other in &self.rows {
            if other.key() == row.key() || matches!(self.drive(other.key()), Drive::Same { .. }) {
                continue;
            }
            let fan = other.key().to_string();
            let on = matches!(&cur, Drive::Same { fan: f, .. } if *f == fan);
            items.push((format!("Same as {}", self.name_of(&fan)), Pick::Mode(Choice::Same(fan)), on));
        }
        let fw = if row.card() { "Card" } else { "BIOS" };
        items.push((fw.into(), Pick::Mode(Choice::Firmware), matches!(cur, Drive::Firmware)));
        self.menu = Some(Menu::new(MODE.x, MODE.y + MODE.h, items));
    }

    fn open_role_menu(&mut self) -> Vec<Action> {
        let Some(Dialog::Fan { role, .. }) = &self.dialog else { return vec![] };
        let cur = *role;
        let items = ROLES.iter().map(|&r| (role_name(r).to_string(), Pick::Role(r), r == cur)).collect();
        self.menu = Some(Menu::new(170, 128, items));
        vec![]
    }

    fn open_delay_menu(&mut self) -> Vec<Action> {
        if let Some(Dialog::Settings { start, .. }) = &self.dialog {
            let items = DELAYS.iter().map(|&(s, t)| (t.to_string(), Pick::Delay(s), s == start.delay)).collect();
            self.menu = Some(Menu::new(SET_DELAY.x, SET_DELAY.y + SET_DELAY.h, items));
        }
        vec![]
    }

    fn menu_input(&mut self, i: Input) -> Vec<Action> {
        let Some(mut m) = self.menu.take() else { return vec![] };
        let step = match i {
            Input::Key(Key::Up) => {
                m.step(-1);
                Step::Keep
            }
            Input::Key(Key::Down) => {
                m.step(1);
                Step::Keep
            }
            Input::Key(Key::Enter | Key::Space) => Step::Pick(m.items[m.hot].1.clone()),
            Input::Key(Key::Escape | Key::Tab | Key::BackTab) => Step::Close,
            Input::Down(x, y) | Input::Double(x, y) => match m.row_at(x, y) {
                Some(k) if m.items[k].1 == Pick::Sep => Step::Keep,
                Some(k) => Step::Pick(m.items[k].1.clone()),
                None => Step::Close,
            },
            Input::Move(x, y) => {
                if let Some(k) = m.row_at(x, y).filter(|&k| m.items[k].1 != Pick::Sep) {
                    m.hot = k;
                }
                Step::Keep
            }
            _ => Step::Keep,
        };
        match step {
            Step::Keep => {
                self.menu = Some(m);
                vec![]
            }
            Step::Close => {
                // A click that closed the menu must not also count as the start of a double click.
                self.swallow_double = matches!(i, Input::Down(..) | Input::Double(..));
                vec![]
            }
            Step::Pick(p) => {
                self.swallow_double = matches!(i, Input::Down(..) | Input::Double(..));
                self.activate(p)
            }
        }
    }

    fn activate(&mut self, p: Pick) -> Vec<Action> {
        match p {
            Pick::Sep => vec![],
            Pick::Profile(i) => self.choose_profile(i),
            Pick::Edit => {
                let i = self.active();
                self.open_profile_dialog(Some(i), self.cfg.profiles[i].clone())
            }
            Pick::New => {
                let mut base = self.cfg.profiles[self.active()].clone();
                base.name = self.unique_name("New profile");
                self.open_profile_dialog(None, base)
            }
            Pick::Delete => {
                if self.cfg.profiles.len() <= 1 {
                    self.message = Some("Keep at least one profile.".into());
                    return vec![];
                }
                let i = self.active();
                let gone = self.cfg.profiles.remove(i);
                if gone.name == self.cfg.active {
                    self.cfg.active = self.cfg.profiles[0].name.clone();
                }
                vec![self.apply()]
            }
            Pick::Pause => vec![if self.idle { Action::Resume } else { Action::Pause }],
            Pick::Mic(i) => {
                if let Cal::Ask { pick, .. } = &mut self.cal {
                    *pick = i;
                }
                vec![]
            }
            Pick::Mode(c) => self.set_mode(c),
            Pick::Rig(p) => self.rig_pick(p),
            Pick::Where(k) => self.link_at(k),
            Pick::Delay(s) => {
                if let Some(Dialog::Settings { start, .. }) = &mut self.dialog {
                    start.delay = s;
                }
                vec![]
            }
            Pick::Role(r) => {
                if let Some(Dialog::Fan { role, .. }) = &mut self.dialog {
                    *role = r;
                }
                vec![]
            }
        }
    }

    /// Choosing the active profile is stored at once. Other unsaved edits stay unsaved.
    pub fn choose_profile(&mut self, i: usize) -> Vec<Action> {
        if self.cal_active() {
            return vec![];
        }
        let Some(name) = self.cfg.profiles.get(i).map(|p| p.name.clone()) else { return vec![] };
        self.cfg.active = name.clone();
        if self.stored.profiles.iter().any(|p| p.name == name) {
            vec![self.apply(), Action::Save(Box::new(Config { active: name, ..self.stored.clone() }))]
        } else {
            vec![self.apply()]
        }
    }

    fn unique_name(&self, base: &str) -> String {
        let taken = |n: &str| self.cfg.profiles.iter().any(|p| p.name == n);
        if !taken(base) {
            return base.into();
        }
        (2..).map(|k| format!("{base} {k}")).find(|n| !taken(n)).unwrap_or_default()
    }

    fn set_mode(&mut self, c: Choice) -> Vec<Action> {
        let Some(row) = self.sel_row().cloned() else { return vec![] };
        let cur = self.drive(row.key());
        let d = match c {
            Choice::Curve => {
                if matches!(cur, Drive::Curve { .. }) {
                    return vec![];
                }
                let role = self.role_of(row.key());

                if row.card() {
                    Drive::Curve { cpu: vec![], gpu: GPU_CURVE.to_vec() }
                } else if role == Role::Cpu {
                    Drive::Curve { cpu: CPU_CURVE.to_vec(), gpu: vec![] }
                } else {
                    Drive::Curve { cpu: CPU_CURVE.to_vec(), gpu: CASE_GPU_CURVE.to_vec() }
                }
            }
            Choice::Fixed => {
                if matches!(cur, Drive::Manual(_)) {
                    return vec![];
                }
                Drive::Manual(50.0)
            }
            Choice::Same(target) => {
                // The target needs a drive entry, or the followed fan would be unknown to the config.
                let i = self.active();
                self.cfg.profiles[i].fans.entry(target.clone()).or_insert(Drive::Firmware);
                Drive::Same { fan: target, offset: 0.0 }
            }
            Choice::Firmware => {
                if matches!(cur, Drive::Firmware) {
                    return vec![];
                }
                Drive::Firmware
            }
        };
        self.set_drive(&row.ids, d);
        self.tab = self.leader(row.key());
        vec![self.apply()]
    }

    // ----- dialogs -------------------------------------------------------------------------

    fn open_fan_dialog(&mut self, limits: bool) -> Vec<Action> {
        let Some(row) = self.sel_row().cloned() else { return vec![] };
        let c = self.cfg.fans.iter().find(|f| f.id == row.key()).cloned();
        let Some(c) = c else { return vec![] };
        self.dialog = Some(Dialog::Fan {
            limits,
            ids: row.ids.clone(),
            name: c.name,
            role: c.role,
            min: c.min.to_string(),
            max: c.max.to_string(),
            start: c.start.to_string(),
            stop: c.stop.to_string(),
            msg: String::new(),
        });
        self.focus = if limits { Focus::Min } else { Focus::Name };
        vec![]
    }

    fn open_profile_dialog(&mut self, index: Option<usize>, base: Profile) -> Vec<Action> {
        // Gamma 0.2..3 on a log scale: 0 is Cooler (3.0), 1 is Quieter (0.2).
        let slider = (3.0f32 / base.gamma).ln() / 15f32.ln();
        self.dialog = Some(Dialog::Profile {
            index,
            name: base.name.clone(),
            cpu: base.cpu_ceiling.to_string(),
            gpu: base.gpu_ceiling.to_string(),
            slider: slider.clamp(0.0, 1.0),
            stop_case: base.stop_case,
            stop_gpu: base.stop_gpu,
            apps: base.apps.join(", "),
            msg: String::new(),
            base,
        });
        self.focus = Focus::Name;
        vec![]
    }

    fn dialog_input(&mut self, i: Input) -> Vec<Action> {
        match i {
            Input::Key(Key::Escape) => self.cancel(),
            Input::Key(Key::Tab) => self.dialog_cycle(1),
            Input::Key(Key::BackTab) => self.dialog_cycle(-1),
            Input::Key(Key::Enter) => match self.focus {
                Focus::Role => self.open_role_menu(),
                Focus::Delay => self.open_delay_menu(),
                Focus::Cancel => self.cancel(),
                Focus::Setup => self.open_setup(),
                _ => self.dialog_ok(),
            },
            Input::Key(Key::Space) => match self.focus {
                Focus::Role => self.open_role_menu(),
                Focus::Delay => self.open_delay_menu(),
                Focus::Ok => self.dialog_ok(),
                Focus::Cancel => self.cancel(),
                Focus::Setup => self.open_setup(),
                f if is_text(f) => {
                    self.push_char(' ');
                    vec![]
                }
                f => {
                    self.toggle(f);
                    vec![]
                }
            },
            Input::Key(Key::Backspace) => {
                if let Some(s) = self.text_mut(self.focus) {
                    s.pop();
                }
                vec![]
            }
            Input::Key(Key::Left) if self.focus == Focus::Gamma => self.nudge_gamma(-0.05),
            Input::Key(Key::Right) if self.focus == Focus::Gamma => self.nudge_gamma(0.05),
            Input::Char(c) if !c.is_control() => {
                self.push_char(c);
                vec![]
            }
            Input::Down(x, y) => self.dialog_down(x, y),
            Input::Move(x, _) => {
                if matches!(self.drag, Some(Drag::Gamma)) {
                    self.gamma_to(x);
                }
                vec![]
            }
            Input::Up(..) => {
                self.drag = None;
                vec![]
            }
            _ => vec![],
        }
    }

    fn push_char(&mut self, c: char) {
        let f = self.focus;
        if let Some(s) = self.text_mut(f)
            && s.chars().count() < MAX_TEXT
        {
            s.push(c);
        }
    }

    fn toggle(&mut self, f: Focus) {
        let on = match (&mut self.dialog, f) {
            (Some(Dialog::Profile { stop_case, .. }), Focus::StopCase) => stop_case,
            (Some(Dialog::Profile { stop_gpu, .. }), Focus::StopGpu) => stop_gpu,
            (Some(Dialog::Settings { start, .. }), Focus::Boot) => &mut start.on,
            (Some(Dialog::Settings { start, .. }), Focus::Hidden) => &mut start.hidden,
            (Some(Dialog::Settings { turn, .. }), Focus::Turn) => turn,
            _ => return,
        };
        *on = !*on;
    }

    fn nudge_gamma(&mut self, d: f32) -> Vec<Action> {
        if let Some(Dialog::Profile { slider, .. }) = &mut self.dialog {
            *slider = (*slider + d).clamp(0.0, 1.0);
        }
        vec![]
    }

    fn gamma_to(&mut self, x: i32) {
        let frac = ((x - 170 - 6) as f32 / (270 - 12) as f32).clamp(0.0, 1.0);
        if let Some(Dialog::Profile { slider, .. }) = &mut self.dialog {
            *slider = frac;
        }
    }

    fn dialog_cycle(&mut self, d: i32) -> Vec<Action> {
        let stops: Vec<Focus> = match &self.dialog {
            Some(Dialog::Profile { .. }) => vec![
                Focus::Name,
                Focus::CpuCeil,
                Focus::GpuCeil,
                Focus::Gamma,
                Focus::StopCase,
                Focus::StopGpu,
                Focus::Apps,
                Focus::Ok,
                Focus::Cancel,
            ],
            Some(d @ (Dialog::Fan { .. } | Dialog::Settings { .. })) => {
                dialog_controls(d).into_iter().map(|c| c.0).collect()
            }
            None => return vec![],
        };
        let i = stops.iter().position(|&f| f == self.focus).map_or(0, |i| i as i32);
        self.focus = stops[((i + d).rem_euclid(stops.len() as i32)) as usize];
        vec![]
    }

    fn dialog_down(&mut self, x: i32, y: i32) -> Vec<Action> {
        let Some(d) = &self.dialog else { return vec![] };
        let r = dialog_rect(d);
        if Canvas::close_box(Rect::new(r.x + 1, r.y + 1, r.w - 4, TITLE_H)).inset(-2).contains(x, y) {
            return self.cancel();
        }
        // The cog stays in reach beside its dialog, and closes it again.
        if matches!(d, Dialog::Settings { .. }) && COG.contains(x, y) {
            return self.cancel();
        }
        let hit = dialog_controls(d).into_iter().find(|(_, rc)| rc.contains(x, y));
        let Some((f, _)) = hit else { return vec![] };
        self.focus = f;
        match f {
            Focus::Role => self.open_role_menu(),
            Focus::Delay => self.open_delay_menu(),
            Focus::Gamma => {
                self.drag = Some(Drag::Gamma);
                self.gamma_to(x);
                vec![]
            }
            Focus::Ok => self.dialog_ok(),
            Focus::Cancel => self.cancel(),
            Focus::Setup => self.open_setup(),
            _ => {
                self.toggle(f);
                vec![]
            }
        }
    }

    /// Settings > Calibrate: the dialog closes without storing its changes, and the setup starts.
    fn open_setup(&mut self) -> Vec<Action> {
        self.dialog = None;
        self.focus = Focus::Settings;
        self.begin_setup(false);
        vec![]
    }

    fn text_mut(&mut self, f: Focus) -> Option<&mut String> {
        match self.dialog.as_mut()? {
            Dialog::Fan { name, min, max, start, stop, .. } => match f {
                Focus::Name => Some(name),
                Focus::Min => Some(min),
                Focus::Max => Some(max),
                Focus::Start => Some(start),
                Focus::Stop => Some(stop),
                _ => None,
            },
            Dialog::Profile { name, cpu, gpu, apps, .. } => match f {
                Focus::Name => Some(name),
                Focus::CpuCeil => Some(cpu),
                Focus::GpuCeil => Some(gpu),
                Focus::Apps => Some(apps),
                _ => None,
            },
            Dialog::Settings { .. } => None,
        }
    }

    fn dialog_ok(&mut self) -> Vec<Action> {
        let Some(d) = self.dialog.clone() else { return vec![] };
        match d {
            // Stored at once. Unsaved edits of the curves stay unsaved.
            Dialog::Settings { start, was_on, turn } => {
                let set = |c: &Config| Config { still_fans: !turn, ..c.clone() };
                let stored = set(&self.stored);
                self.cfg = set(&self.cfg);
                self.dialog = None;
                self.focus = Focus::Settings;
                let mut acts = vec![];
                if stored != self.stored {
                    acts.extend([self.apply(), Action::Save(Box::new(stored))]);
                }
                // Also when nothing changed: it brings the copy that Windows starts up to date.
                if start.on || was_on {
                    acts.push(Action::Startup(start));
                }
                acts
            }
            Dialog::Fan { ids, name, role, min, max, start, stop, .. } => {
                match fan_form(&name, &min, &max, &start, &stop) {
                    Err(e) => self.set_message_in_dialog(e),
                    Ok([min, max, start, stop]) => {
                        for id in &ids {
                            let f = match self.cfg.fans.iter().position(|f| f.id == *id) {
                                Some(i) => &mut self.cfg.fans[i],
                                None => {
                                    self.cfg.fans.push(FanCfg {
                                        id: id.clone(),
                                        name: String::new(),
                                        role,
                                        min,
                                        max,
                                        start,
                                        stop,
                                    });
                                    self.cfg.fans.last_mut().unwrap()
                                }
                            };
                            f.name = name.trim().to_string();
                            f.role = role;
                            (f.min, f.max, f.start, f.stop) = (min, max, start, stop);
                        }
                        self.dialog = None;
                        self.focus = Focus::Fans;
                        return vec![self.apply()];
                    }
                }
                vec![]
            }
            Dialog::Profile { index, base, name, cpu, gpu, slider, stop_case, stop_gpu, apps, .. } => {
                let others = self
                    .cfg
                    .profiles
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| Some(*i) != index)
                    .map(|(_, p)| p.name.as_str());
                match profile_form(others.collect(), &name, &cpu, &gpu, slider) {
                    Err(e) => self.set_message_in_dialog(e),
                    Ok((cpu_ceiling, gpu_ceiling, gamma)) => {
                        let p = Profile {
                            name: name.trim().to_string(),
                            cpu_ceiling,
                            gpu_ceiling,
                            gamma,
                            stop_case,
                            stop_gpu,
                            apps: apps.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect(),
                            ..base
                        };
                        match index {
                            Some(i) => {
                                if self.cfg.active == self.cfg.profiles[i].name {
                                    self.cfg.active = p.name.clone();
                                }
                                self.cfg.profiles[i] = p;
                            }
                            None => {
                                self.cfg.active = p.name.clone();
                                self.cfg.profiles.push(p);
                            }
                        }
                        self.dialog = None;
                        self.focus = Focus::Fans;
                        return vec![self.apply()];
                    }
                }
                vec![]
            }
        }
    }

    // ----- calibration ---------------------------------------------------------------------

    fn cal_active(&self) -> bool {
        !matches!(self.cal, Cal::Off) || self.setup.is_some()
    }

    /// Changes the panel by itself (`Shared` or the start timeout) or by a press. Focus goes to the default
    /// button, and key presses wait for the next update.
    fn enter(&mut self, cal: Cal) {
        self.cal = cal;
        self.focus = self.cal_default();
        self.guard = true;
        self.menu = None;
        self.dialog = None;
    }

    fn leave(&mut self) {
        self.dismissed = true;
        self.focus = Focus::Optimize;
    }

    fn cal_default(&self) -> Focus {
        match self.cal {
            Cal::Ask { .. } => Focus::CalStart,
            Cal::Running { .. } => Focus::CalStop,
            Cal::Done { .. } => Focus::CalUse,
            Cal::Failed(_) => Focus::CalOk,
            Cal::Off | Cal::Starting { .. } => Focus::Optimize,
        }
    }

    /// The buttons and popups of the panel that can be pressed now, with their rects.
    fn cal_controls(&self) -> Vec<(Focus, Rect)> {
        match &self.cal {
            Cal::Off | Cal::Starting { .. } => vec![],
            Cal::Ask { .. } => {
                vec![(Focus::CalMic, CAL_MIC), (Focus::CalCancel, CAL_CANCEL), (Focus::CalStart, CAL_START)]
            }
            Cal::Running { stopping: true, .. } => vec![],
            Cal::Running { .. } => vec![(Focus::CalStop, CAL_STOP)],
            Cal::Done { report, .. } => {
                let mut v = vec![(Focus::CalDiscard, CAL_DISCARD)];
                if note_lines(&report.notes).len() > NOTE_LINES {
                    v.push((Focus::CalMore, CAL_MORE));
                }
                v.push((Focus::CalCompare, CAL_COMPARE));
                v.push((Focus::CalUse, CAL_USE));
                v
            }
            Cal::Failed(_) => vec![(Focus::CalOk, CAL_OK)],
        }
    }

    /// Follows `Shared::calibration`. The question and the result stay with the user until they press.
    fn cal_update(&mut self, seen: Option<Calibration>) -> Vec<Action> {
        match (std::mem::replace(&mut self.cal, Cal::Off), seen) {
            (c @ (Cal::Ask { .. } | Cal::Done { .. } | Cal::Failed(_)), _) => {
                self.cal = c;
                vec![]
            }
            (Cal::Running { stopping, .. }, Some(Calibration::Running(p))) => {
                self.cal = Cal::Running { p, stopping };
                vec![]
            }
            (c @ Cal::Off, None) => {
                self.cal = c;
                vec![]
            }
            (Cal::Starting { ticks }, None) if ticks + 1 < WAIT_UPDATES => {
                self.cal = Cal::Starting { ticks: ticks + 1 };
                vec![]
            }
            (Cal::Starting { .. }, None) => {
                self.message("Optimize did not start.");
                vec![]
            }
            (Cal::Running { .. }, None) => {
                self.message("Optimize stopped.");
                vec![]
            }
            (_, Some(Calibration::Running(p))) => {
                self.enter(Cal::Running { p, stopping: false });
                vec![]
            }
            (_, Some(Calibration::Done(r))) => self.open_report(r),
            (_, Some(Calibration::Failed(text))) => {
                self.enter(Cal::Failed(text));
                vec![]
            }
        }
    }

    /// The report opens with its new config applied, and the old one kept for Compare and Discard.
    fn open_report(&mut self, report: Arc<Report>) -> Vec<Action> {
        let acts = vec![Action::Apply(Box::new(report.config.clone()))];
        let old = Box::new(self.stored.clone());
        let old_model = self.model.clone();
        self.cfg = report.config.clone();
        self.model = Some(report.model.clone());
        self.enter(Cal::Done { report, old, old_model, hear_old: false, page: 0 });
        acts
    }

    fn cal_input(&mut self, i: Input) -> Vec<Action> {
        match i {
            Input::Down(x, y) | Input::Double(x, y) => {
                if y < TITLE_H {
                    return vec![title_action(x, y)];
                }
                match self.cal_controls().into_iter().find(|(_, r)| r.contains(x, y)) {
                    Some((f, _)) => self.cal_press(f),
                    None => vec![],
                }
            }
            Input::Key(Key::Escape) => {
                let f = match self.cal {
                    Cal::Ask { .. } => Focus::CalCancel,
                    Cal::Running { .. } => Focus::CalStop,
                    Cal::Failed(_) => Focus::CalOk,
                    // One key must not throw away a whole calibration.
                    Cal::Done { .. } | Cal::Off | Cal::Starting { .. } => return vec![],
                };
                self.cal_press(f)
            }
            Input::Key(Key::Tab) => self.cal_cycle(1),
            Input::Key(Key::BackTab) => self.cal_cycle(-1),
            Input::Key(Key::Enter | Key::Space) => {
                let f = self.focus;
                let on_control = self.cal_controls().iter().any(|(g, _)| *g == f);
                let f = if on_control { f } else { self.cal_default() };
                self.cal_press(f)
            }
            _ => vec![],
        }
    }

    fn cal_cycle(&mut self, d: i32) -> Vec<Action> {
        let stops: Vec<Focus> = self.cal_controls().iter().map(|c| c.0).collect();
        if stops.is_empty() {
            return vec![];
        }
        let i = stops.iter().position(|&f| f == self.focus).map_or(0, |i| i as i32);
        self.focus = stops[((i + d).rem_euclid(stops.len() as i32)) as usize];
        vec![]
    }

    fn cal_press(&mut self, f: Focus) -> Vec<Action> {
        self.focus = f;
        match f {
            Focus::CalMic => {
                self.open_mic_menu();
                vec![]
            }
            Focus::CalCancel => {
                self.cal = Cal::Off;
                self.focus = Focus::Optimize;
                vec![]
            }
            Focus::CalStart => self.start(),
            Focus::CalStop => self.stop(),
            Focus::CalMore => {
                self.next_page();
                vec![]
            }
            Focus::CalDiscard => self.discard(),
            Focus::CalCompare => self.compare(),
            Focus::CalUse => self.use_report(),
            Focus::CalOk => self.ok(),
            _ => vec![],
        }
    }

    /// Optimize pressed: only with nothing unsaved, since the report would replace the settings.
    fn ask(&mut self) -> Vec<Action> {
        if self.dirty() {
            self.message("Save or revert your changes first.");
            return vec![];
        }
        vec![Action::ListMics]
    }

    fn open_mic_menu(&mut self) {
        let Cal::Ask { mics, pick, .. } = &self.cal else { return };
        let mut items: Vec<(String, Pick, bool)> =
            mics.iter().enumerate().map(|(i, m)| (short(&m.name), Pick::Mic(Some(i)), *pick == Some(i))).collect();
        items.push(("No microphone".into(), Pick::Mic(None), pick.is_none()));
        self.menu = Some(Menu::new(CAL_MIC.x, CAL_MIC.y + CAL_MIC.h, items));
    }

    fn start(&mut self) -> Vec<Action> {
        let Cal::Ask { mics, pick, .. } = &self.cal else { return vec![] };
        let id = pick.and_then(|i| mics.get(i)).map(|m| m.id.clone());
        self.enter(Cal::Starting { ticks: 0 });
        if self.sound.state == Listening::Off {
            return vec![Action::Calibrate(id)];
        }
        // The calibration wants the microphone for itself.
        self.deaf();
        vec![Action::Listen(false), Action::Calibrate(id)]
    }

    fn stop(&mut self) -> Vec<Action> {
        let Cal::Running { stopping, .. } = &mut self.cal else { return vec![] };
        if *stopping {
            return vec![];
        }
        *stopping = true;
        vec![Action::StopCalibration]
    }

    fn compare(&mut self) -> Vec<Action> {
        let Cal::Done { report, old, hear_old, .. } = &mut self.cal else { return vec![] };
        *hear_old = !*hear_old;
        let cfg = if *hear_old { (**old).clone() } else { report.config.clone() };
        self.cfg = cfg.clone();
        vec![Action::Apply(Box::new(cfg))]
    }

    fn next_page(&mut self) {
        if let Cal::Done { report, page, .. } = &mut self.cal {
            let pages = note_lines(&report.notes).len().div_ceil(NOTE_LINES).max(1);
            *page = (*page + 1) % pages;
        }
    }

    /// Discard: the old config again, and the calibration is dealt with.
    fn discard(&mut self) -> Vec<Action> {
        match std::mem::replace(&mut self.cal, Cal::Off) {
            Cal::Done { old, old_model, .. } => {
                self.cfg = (*old).clone();
                self.model = old_model;
                self.leave();
                vec![Action::Apply(old), Action::DismissCalibration]
            }
            cal => {
                self.cal = cal;
                vec![]
            }
        }
    }

    fn use_report(&mut self) -> Vec<Action> {
        match std::mem::replace(&mut self.cal, Cal::Off) {
            Cal::Done { report, .. } => {
                self.cfg = report.config.clone();
                self.model = Some(report.model.clone());
                self.leave();
                if let Some(k) = self.sel.take() {
                    self.select(k); // its curve is new
                }
                vec![Action::Use(report)]
            }
            cal => {
                self.cal = cal;
                vec![]
            }
        }
    }

    fn ok(&mut self) -> Vec<Action> {
        if !matches!(self.cal, Cal::Failed(_)) {
            return vec![];
        }
        self.cal = Cal::Off;
        self.leave();
        vec![Action::DismissCalibration]
    }

    // ----- drawing -------------------------------------------------------------------------

    fn draw_main(&self, c: &mut Canvas) {
        let f = self.focus;
        c.frame(Rect::new(0, 0, WIDTH, HEIGHT));
        c.title_bar(Rect::new(0, 0, WIDTH, TITLE_H), "rpm", true);
        let on = self.sound.state != Listening::Off;
        c.button(MIC, "", Button { pressed: on, focus: f == Focus::Mic, ..Button::default() });
        draw_mic(c, MIC.x + MIC.w / 2, MIC.y + 4, if on { Ink::White } else { Ink::Black });
        if let Some(db) = self.heard() {
            c.text_in(LEVEL, &format!("{:+.0} dB", whole(db)), Align::Left);
        }
        c.popup(PROFILE, &self.profile_label(), f == Focus::Profile);
        // Off while a calibration panel is up: a second run would be started.
        let optimize = Button { focus: f == Focus::Optimize, disabled: self.cal_active(), ..Button::default() };
        c.button(OPTIMIZE, "Optimize", optimize);
        let temps = format!("CPU {}° GPU {}°", temp_text(self.temps[0]), temp_text(self.temps[1]));
        c.text_in(TEMPS, &temps, Align::Right);
        let open = matches!(self.dialog, Some(Dialog::Settings { .. }));
        c.button(COG, "", Button { pressed: open, ..Button::default() });
        draw_cog(c, COG.x + 6, COG.y + 3, if open { Ink::White } else { Ink::Black });
        if f == Focus::Settings {
            // Around the cog, which fills the button.
            c.dotted(COG.inset(2), Ink::Black);
        }
        self.draw_list(c);
        if self.setup.is_some() {
            return self.draw_setup(c);
        }
        if self.cal_active() {
            c.fill(Rect::new(1, TABS_Y, WIDTH - 2, 1), Ink::Black);
            // The panel's buttons are where the footer would be, so the footer is left out.
            return self.draw_cal(c);
        }
        self.draw_panels(c);
        let dirty = self.dirty();
        c.button(REVERT, "Revert", Button { focus: f == Focus::Revert, disabled: !dirty, ..Button::default() });
        c.button(SAVE, "Save", Button { focus: f == Focus::Save, disabled: !dirty, ..Button::default() });
        match self.panel {
            Panel::Curve => {
                if let Some(row) = self.sel_row() {
                    self.draw_mode(c, row);
                }
                c.button(INFO, "Edit fan", Button { focus: f == Focus::Info, ..Button::default() });
            }
            Panel::Rig => self.draw_rig(c),
            Panel::Sound => self.draw_sound(c),
            Panel::Compare => self.draw_compare(c),
        }
        c.fill(Rect::new(1, FOOT_LINE, WIDTH - 2, 1), Ink::Black);
        let line = self.status_line();
        let version = version();
        let x = WIDTH - 10 - text_width(&version);
        // A long line gets the place of the version.
        let fits = STATUS.x + text_width(&line) < x;
        c.text_in(Rect { w: if fits { x } else { WIDTH - 10 } - STATUS.x, ..STATUS }, &line, Align::Left);
        if fits {
            c.text(x, STATUS.y, &version);
        }
    }

    fn draw_panels(&self, c: &mut Canvas) {
        let line = TAB_LINE;
        c.fill(Rect::new(1, line, WIDTH - 2, 1), Ink::Black);
        for (p, name, r) in self.panel_tabs() {
            let on = self.panel == p;
            // The chosen one is open towards its content, and a little higher.
            let r = if on { r } else { Rect::new(r.x, r.y + 3, r.w, r.h - 3) };
            c.fill(Rect::new(r.x + 2, r.y, r.w - 4, 1), Ink::Black);
            for x in [r.x, r.x + r.w - 1] {
                c.fill(Rect::new(x, r.y + 2, 1, r.h - 2), Ink::Black);
            }
            for x in [r.x + 1, r.x + r.w - 2] {
                c.fill(Rect::new(x, r.y + 1, 1, 1), Ink::Black);
            }
            if on {
                c.fill(Rect::new(r.x + 1, line, r.w - 2, 1), Ink::White);
            }
            c.text_in(Rect::new(r.x, r.y + 1, r.w, r.h - 2), name, Align::Centre);
            if self.focus == Focus::Panel(p) {
                c.dotted(Rect::new(r.x + 3, r.y + 2, r.w - 6, r.h - 4), Ink::Black);
            }
        }
    }

    fn draw_sound(&self, c: &mut Canvas) {
        let s = &self.sound;
        let off = s.state == Listening::Off;
        let st = Button { focus: self.focus == Focus::TurnOn, ..Button::default() };
        c.button(self.mic_button(), if off { "Turn on microphone" } else { "Turn off microphone" }, st);
        if off {
            let text = "Hear how loud the PC is right now, and what a change does to it.";
            return c.text_in(SOUND_TEXT, text, Align::Centre);
        }
        let Some(db) = self.heard() else {
            return c.text_in(SOUND_TEXT, "Listening...", Align::Centre);
        };
        let number = format!("{:+.0}", whole(db));
        let x = SIDE.x + (SIDE.w - 3 * text_width(&number) - text_width("dB")) / 2;
        let w = c.text_big(x, BIG_Y, &number, 3);
        c.text(x + w, BIG_Y + 24, "dB");
        let (zero, of) = self.reference();
        c.text_in(SIDE, of, Align::Centre);

        c.frame(WAVE);
        let r = WAVE.inset(1);
        // Fan noise would be a flat line in full scale, so the loudest moment on screen fills the height.
        let top = s.wave.iter().flatten().fold(1e-4f32, |m, v| m.max(v.abs()));
        let mid = r.y + r.h / 2;
        c.fill(Rect::new(r.x, mid, r.w, 1), Ink::Grey);
        let first = r.x + r.w - s.wave.len() as i32;
        for (i, [lo, hi]) in s.wave.iter().enumerate() {
            let y = |v: f32| mid - (v / top * (r.h / 2 - 1) as f32).round() as i32;
            c.fill(Rect::new(first + i as i32, y(*hi), 1, y(*lo) - y(*hi) + 1), Ink::Black);
        }

        let r = HISTORY.inset(1);
        let range = s.history.iter().fold([0.0f32, 9.0], |[a, b], h| [a.min(h.0 - zero), b.max(h.0 - zero)]);
        // The names of the profiles are above the line.
        let axis = Axis::new(Rect::new(r.x, r.y + 16, r.w, r.h - 16), range);
        let first = r.x + r.w - s.history.len() as i32;
        let mut last = None;
        for (i, (level, _)) in s.history.iter().enumerate() {
            let (x, y) = (first + i as i32, axis.y(level - zero));
            c.fill(Rect::new(x, y, 1, r.y + r.h - y), Ink::Light);
            let from: i32 = last.unwrap_or(y);
            c.fill(Rect::new(x, y.min(from), 1, (y - from).abs() + 2), Ink::Black);
            last = Some(y);
        }
        axis.draw(c, HISTORY);
        // Where the profile changed, so that the steps in the line have a name.
        let mut end = r.x + r.w;
        for i in (0..s.history.len()).rev() {
            let name = &s.history[i].1;
            if i > 0 && s.history[i - 1].1 == *name {
                continue;
            }
            let x = first + i as i32;
            if i > 0 {
                for y in (r.y..r.y + r.h).step_by(4) {
                    c.fill(Rect::new(x, y, 1, 3), Ink::Black);
                }
            }
            let w = text_width(name) + 4;
            if end - x >= w + 4 {
                c.fill(Rect::new(x + 2, r.y + 1, w, 15), Ink::White);
                c.text(x + 4, r.y, name);
            }
            end = x;
        }
        for secs in [60, 40, 20, 0] {
            let x = r.x + r.w - secs * PER_SEC as i32;
            let label = if secs == 0 { "now".into() } else { format!("{secs} s") };
            let w = text_width(&label);
            c.text((x - w / 2).min(r.x + r.w - w), HISTORY.y + HISTORY.h + 2, &label);
        }
    }

    fn compare_row(&self, n: usize) -> Rect {
        let h = ((CONTENT_END - CMP_ROW) / self.lines.len().max(1) as i32).min(CMP_H);
        Rect::new(9, CMP_ROW + h * n as i32, 494, h)
    }

    fn draw_compare(&self, c: &mut Canvas) {
        if self.lines.is_empty() {
            for (i, l) in wrap(CMP_EMPTY, CAL_WIDTH).iter().enumerate() {
                c.text(16, SCENES[0].2.y + 16 * i as i32, l);
            }
            return;
        }
        c.text_in(Rect::new(14, SCENES[0].2.y, 104, 22), "When the PC is", Align::Left);
        for (i, (name, _, r)) in SCENES.iter().enumerate() {
            let st = Button { pressed: self.scene == i, focus: self.focus == Focus::Scene(i), ..Button::default() };
            c.button(*r, name, st);
        }
        for l in self.lines.iter().enumerate() {
            let r = self.compare_row(l.0);
            c.text_in(Rect::new(14, r.y, 104, r.h), &l.1.name, Align::Left);
        }
        type Value = fn(&Forecast) -> f32;
        let columns: [(&str, Value); 3] = [("Noise", |f| f.db), ("CPU temp", |f| f.cpu), ("GPU temp", |f| f.gpu)];
        for (k, (title, value)) in columns.into_iter().enumerate() {
            c.text(CMP_COLS[k], CMP_HEAD, title);
            let all = || self.lines.iter().filter_map(|l| l.at.as_ref()).map(value);
            let (min, max) = (all().fold(f32::INFINITY, f32::min), all().fold(f32::NEG_INFINITY, f32::max));
            // Noise counts from the quiet room. Temperatures are far from 0, so their bars start a little below the
            // coolest: what matters is the difference.
            let (lo, hi) = if k == 0 { (0.0, max.max(10.0)) } else { (min - 5.0, max.max(min + 10.0)) };
            for (n, l) in self.lines.iter().enumerate() {
                let r = self.compare_row(n);
                let y = r.y + r.h / 2;
                let v = l.at.as_ref().map(value);
                let w = v.map_or(0, |v| ((v - lo) / (hi - lo) * CMP_BAR as f32).round().max(1.0) as i32);
                c.fill(Rect::new(CMP_COLS[k], y - 8, w, 16), Ink::Black);
                let text = match v {
                    None => "--".into(),
                    Some(v) if k == 0 => format!("{:+.0} dB", whole(v)),
                    Some(v) => format!("{v:.0}°"),
                };
                c.text(CMP_COLS[k] + w + 5, y - 8, &text);
            }
        }
        if let Some(n) = self.lines.iter().position(|l| l.active) {
            c.fill(self.compare_row(n), Ink::Invert);
        }
    }

    fn draw_cal(&self, c: &mut Canvas) {
        let f = self.focus;
        let btn = |focus: Focus| Button { focus: f == focus, ..Button::default() };
        match &self.cal {
            Cal::Off => {}
            Cal::Ask { mics, pick, reason } => {
                for (i, line) in wrap(ASK_TEXT, CAL_WIDTH).iter().enumerate() {
                    c.text(16, CAL_TEXT_Y + 16 * i as i32, line);
                }
                c.text_in(CAL_MIC_LABEL, "Microphone:", Align::Left);
                c.popup(CAL_MIC, &mic_label(mics, *pick), f == Focus::CalMic);
                if let Some(hint) = ask_hint(mics, *pick, reason.as_deref()) {
                    c.text_in(CAL_HINT, &hint, Align::Left);
                }
                c.button(CAL_CANCEL, "Cancel", btn(Focus::CalCancel));
                c.button(CAL_START, "Start", Button { default: true, ..btn(Focus::CalStart) });
            }
            Cal::Starting { .. } => c.text_in(CAL_STEP, "Starting...", Align::Left),
            Cal::Running { p, stopping } => {
                c.text_in(CAL_STEP, &format!("Step {} of 5: {}", p.step, p.text), Align::Left);
                c.bar(CAL_BAR, p.done);
                let left = if *stopping { "Stopping...".to_string() } else { time_left(p.seconds_left) };
                c.text_in(CAL_LEFT, &left, Align::Left);
                if let Some(db) = finite(p.level) {
                    c.text_in(CAL_LEVEL, &format!("Sound: {db:.0} dB above the room"), Align::Left);
                }
                let stop = Button { default: !stopping, disabled: *stopping, ..btn(Focus::CalStop) };
                c.button(CAL_STOP, "Stop", stop);
            }
            Cal::Done { report, hear_old, page, .. } => {
                c.text_in(CAL_CAPTION, "Noise: loudness alone. Cools by: degrees hotter without it.", Align::Left);
                let head = columns(CAL_HEAD_Y);
                c.text_in(head[0], "Fan", Align::Left);
                c.text_in(head[1], "Noise", Align::Right);
                c.text_in(head[2], "Cools by", Align::Left);
                for (n, row) in report.rows.iter().take(CAL_ROWS).enumerate() {
                    let [name, noise, cool] = columns(CAL_ROW_Y + 20 * n as i32);
                    c.text_in(name, &row.name, Align::Left);
                    c.text_in(noise, &noise_text(row.noise), Align::Right);
                    let cooling =
                        format!("CPU {}°  GPU {}°", temp_text(Some(row.cooling[0])), temp_text(Some(row.cooling[1])));
                    c.text_in(cool, &cooling, Align::Left);
                }
                let [cpu, gpu] = report.check[0];
                let [cpu_m, gpu_m] = report.check[1];
                let check = format!(
                    "Check: CPU {}° expected, {}° measured. GPU {}° / {}°.",
                    temp_text(Some(cpu)),
                    temp_text(Some(cpu_m)),
                    temp_text(Some(gpu)),
                    temp_text(Some(gpu_m))
                );
                c.text_in(CAL_CHECK, &check, Align::Left);
                let lines = note_lines(&report.notes);
                if lines.is_empty() {
                    c.text_in(Rect::new(16, CAL_NOTE_Y, CAL_WIDTH, 16), "No problems found.", Align::Left);
                }
                for (k, line) in lines.iter().skip(page * NOTE_LINES).take(NOTE_LINES).enumerate() {
                    c.text_in(Rect::new(16, CAL_NOTE_Y + 16 * k as i32, CAL_WIDTH, 16), line, Align::Left);
                }
                c.button(CAL_DISCARD, "Discard", btn(Focus::CalDiscard));
                if lines.len() > NOTE_LINES {
                    c.button(CAL_MORE, "More", btn(Focus::CalMore));
                }
                let compare = if *hear_old { "Hear new" } else { "Hear old" };
                c.button(CAL_COMPARE, compare, btn(Focus::CalCompare));
                c.button(CAL_USE, "Use", Button { default: true, ..btn(Focus::CalUse) });
            }
            Cal::Failed(text) => {
                let lines = wrap(text, CAL_WIDTH);
                for (i, line) in lines.iter().take(CAL_FAIL_LINES).enumerate() {
                    c.text_in(Rect::new(16, CAL_TEXT_Y + 16 * i as i32, CAL_WIDTH, 16), line, Align::Left);
                }
                let after = CAL_TEXT_Y + 16 * (lines.len().min(CAL_FAIL_LINES) as i32 + 1);
                c.text_in(Rect::new(16, after, CAL_WIDTH, 16), "The fans are back to normal.", Align::Left);
                c.button(CAL_OK, "OK", Button { default: true, ..btn(Focus::CalOk) });
            }
        }
    }

    fn draw_list(&self, c: &mut Canvas) {
        c.frame(LIST);
        if self.rows.is_empty() {
            c.text_in(LIST.inset(2), "No fans found yet.", Align::Centre);
            return;
        }
        c.fill(Rect::new(256, LIST.y + 1, 1, LIST.h - 2), Ink::Black);
        for (j, row) in self.rows.iter().skip(self.top).take(VISIBLE).enumerate() {
            let r = self.list_row(j);
            let selected = self.sel.as_deref() == Some(row.key());
            let turn = self.spins.get(row.key()).map_or(0.0, |s| s.1);
            let k = ((turn * BLADES).fract() * FRAMES as f32) as usize;
            c.stamp(r.x + 3, r.y + 1, &self.frames[k.min(FRAMES - 1)]);
            c.text_in(Rect::new(r.x + 26, r.y, 96, r.h), &self.name_of(row.key()), Align::Left);
            c.text_in(Rect::new(r.x + 122, r.y, 76, r.h), &rpm_text(row.rpm), Align::Right);
            c.text_in(Rect::new(r.x + 202, r.y, 38, r.h), &duty_text(row), Align::Right);
            if selected {
                c.fill(r, Ink::Invert);
            }
        }
    }

    fn draw_mode(&self, c: &mut Canvas, row: &Row) {
        let f = self.focus;
        let d = self.drive(row.key());
        c.popup(MODE, &self.mode_label(row), f == Focus::Mode);
        match &d {
            Drive::Curve { cpu, gpu } => {
                let on =
                    |t: Tab, focus: Focus| Button { pressed: self.tab == t, focus: f == focus, ..Button::default() };
                c.button(TAB_CPU, "CPU temp", on(Tab::Cpu, Focus::CpuTab));
                c.button(TAB_GPU, "GPU temp", on(Tab::Gpu, Focus::GpuTab));
                let name = if self.leader(row.key()) == Tab::Gpu { "GPU" } else { "CPU" };
                let both = !cpu.is_empty() && !gpu.is_empty();
                let text = if both { format!("Now: {name}") } else { format!("{name} only") };
                c.text_in(LEADER, &text, Align::Right);
            }
            Drive::Manual(v) => {
                c.slider(SLIDER, v / 100.0, f == Focus::Slider);
                c.text_in(SLIDER_VALUE, &format!("{v:.0} %"), Align::Right);
            }
            Drive::Same { offset, .. } => {
                c.slider(SLIDER, (offset + 50.0) / 100.0, f == Focus::Slider);
                c.text_in(SLIDER_VALUE, &format!("{offset:+.0} %"), Align::Right);
            }
            Drive::Firmware => {}
        }
        c.frame(PLOT);
        let inner = PLOT.inset(PLOT_PAD);
        let text = match &d {
            Drive::Curve { .. } => return self.draw_curve(c, row, inner),
            Drive::Manual(v) => format!("Runs at a fixed {v:.0} % all the time."),
            Drive::Same { fan, offset } => format!("Follows {} at {offset:+.0} %.", self.name_of(fan)),
            Drive::Firmware if row.card() => "The graphics card sets this fan's speed.".into(),
            Drive::Firmware => "The motherboard BIOS sets this fan's speed.".into(),
        };
        c.text_in(inner, &text, Align::Centre);
    }

    fn draw_curve(&self, c: &mut Canvas, row: &Row, inner: Rect) {
        if let Some(fm) = self.model_fan(row.key()) {
            // Avoid bands are rpm ranges; the editor shows them as percent ranges.
            for band in &fm.avoid {
                let (a, b) = (fm.percent(band[0]), fm.percent(band[1]));
                if a.is_finite() && b.is_finite() {
                    let top = y_of(inner, a.max(b));
                    let bottom = y_of(inner, a.min(b));
                    c.fill(Rect::new(inner.x, top, inner.w, bottom - top + 1), Ink::Hatch);
                }
            }
        }
        let list = self.curve().unwrap_or_default();
        let temp = self.temps[if self.tab == Tab::Cpu { 0 } else { 1 }];
        if let Some(t) = temp {
            // The current temperature as a dotted vertical line.
            let x = x_of(inner, t);
            for y in (inner.y..inner.y + inner.h).step_by(2) {
                c.fill(Rect::new(x, y, 1, 1), Ink::Black);
            }
        }
        let pts: Vec<(i32, i32)> = list.iter().map(|p| (x_of(inner, p[0]), y_of(inner, p[1]))).collect();
        for w in pts.windows(2) {
            c.line(w[0], w[1]);
        }
        let sel = (!list.is_empty()).then(|| self.point.min(list.len() - 1));
        for (i, &(x, y)) in pts.iter().enumerate() {
            let r = Rect::new(x - 3, y - 3, 7, 7);
            c.fill(r, if sel == Some(i) { Ink::Black } else { Ink::White });
            c.frame(r);
        }
        for (pct, y) in [(100.0, inner.y), (0.0, inner.y + inner.h)] {
            let label = format!("{pct:.0}%");
            c.text_in(Rect::new(0, y - 8, PLOT.x - 6, 16), &label, Align::Right);
        }
        let axis_y = PLOT.y + PLOT.h + 4;
        for t in [20, 40, 60, 80, 100] {
            let s = t.to_string();
            let x = x_of(inner, t as f32);
            c.text(x - text_width(&s) / 2, axis_y, &s);
        }
        c.text(4, axis_y, "°C");
        if self.focus == Focus::Curve {
            c.dotted(PLOT, Ink::Black);
        }
    }

    fn draw_dialog(&self, c: &mut Canvas, d: &Dialog) {
        let r = dialog_rect(d);
        let title = match d {
            Dialog::Fan { limits: true, .. } => "Limits",
            Dialog::Fan { .. } => "Edit fan",
            Dialog::Profile { .. } => "Profile",
            Dialog::Settings { .. } => "Settings",
        };
        c.panel(r);
        c.title_bar(Rect::new(r.x + 1, r.y + 1, r.w - 4, TITLE_H), title, true);
        let f = self.focus;
        let label = |c: &mut Canvas, y: i32, s: &str| c.text_in(Rect::new(60, y, 104, 22), s, Align::Left);
        let caret = |on: bool, s: &str| on.then(|| s.chars().count());
        match d {
            Dialog::Fan { limits, name, role, min, max, start, stop, msg, .. } => {
                let controls = dialog_controls(d);
                for (&(focus, text, hint), (_, rc)) in fan_fields(*limits).iter().zip(&controls) {
                    c.text_in(Rect::new(r.x + 16, rc.y, 54, 22), text, Align::Left);
                    let value = match focus {
                        Focus::Role => {
                            c.popup(*rc, role_name(*role), f == focus);
                            continue;
                        }
                        Focus::Name => name,
                        Focus::Min => min,
                        Focus::Max => max,
                        Focus::Start => start,
                        _ => stop,
                    };
                    c.field(*rc, value, caret(f == focus, value));
                    if focus != Focus::Name {
                        c.text(rc.x + rc.w + 5, rc.y + 3, "%");
                        c.text(rc.x + rc.w + 26, rc.y + 3, hint);
                    }
                }
                c.text_in(Rect::new(r.x + 16, r.y + r.h - 62, r.w - 32, 16), msg, Align::Left);
                for (focus, rc) in controls {
                    match focus {
                        Focus::Ok => {
                            c.button(rc, "OK", Button { default: true, focus: f == focus, ..Button::default() })
                        }
                        Focus::Cancel => c.button(rc, "Cancel", Button { focus: f == focus, ..Button::default() }),
                        _ => {}
                    }
                }
            }
            Dialog::Profile { name, cpu, gpu, slider, stop_case, stop_gpu, apps, msg, .. } => {
                label(c, 60, "Name");
                c.field(Rect::new(170, 60, 270, 22), name, caret(f == Focus::Name, name));
                label(c, 90, "CPU ceiling");
                c.field(Rect::new(170, 90, 90, 22), cpu, caret(f == Focus::CpuCeil, cpu));
                c.text_in(Rect::new(270, 90, 170, 22), "50-90 °C", Align::Left);
                label(c, 120, "GPU ceiling");
                c.field(Rect::new(170, 120, 90, 22), gpu, caret(f == Focus::GpuCeil, gpu));
                c.text_in(Rect::new(270, 120, 170, 22), "50-83 °C", Align::Left);
                c.text_in(Rect::new(170, 146, 80, 16), "Cooler", Align::Left);
                c.text_in(Rect::new(360, 146, 80, 16), "Quieter", Align::Right);
                c.slider(Rect::new(170, 168, 270, 18), *slider, f == Focus::Gamma);
                c.check(Rect::new(170, 200, 270, 18), "Stop case fans when quiet", *stop_case, f == Focus::StopCase);
                c.check(Rect::new(170, 226, 270, 18), "Stop GPU fan when quiet", *stop_gpu, f == Focus::StopGpu);
                label(c, 254, "Linked apps");
                c.field(Rect::new(170, 254, 270, 22), apps, caret(f == Focus::Apps, apps));
                c.text_in(Rect::new(170, 280, 270, 16), "Program names, separated by commas", Align::Left);
                c.text_in(Rect::new(60, 304, 370, 16), msg, Align::Left);
                c.button(
                    Rect::new(250, 334, 80, 24),
                    "Cancel",
                    Button { focus: f == Focus::Cancel, ..Button::default() },
                );
                c.button(
                    Rect::new(342, 334, 80, 24),
                    "OK",
                    Button { default: true, focus: f == Focus::Ok, ..Button::default() },
                );
            }
            Dialog::Settings { start, turn, .. } => {
                c.check(SET_BOOT, "Start with Windows", start.on, f == Focus::Boot);
                let delay = DELAYS.iter().find(|d| d.0 == start.delay);
                let delay = delay.map_or(format!("{} seconds later", start.delay), |d| d.1.into());
                let hidden = "In the tray, without this window";
                if start.on {
                    c.text(SET_HIDDEN.x, SET_DELAY.y + 3, "When");
                    c.popup(SET_DELAY, &delay, f == Focus::Delay);
                    c.check(SET_HIDDEN, hidden, start.hidden, f == Focus::Hidden);
                } else {
                    c.popup(SET_DELAY, "", false);
                    c.check(SET_HIDDEN, "", start.hidden, false);
                    // Every other pixel white, so that they look switched off.
                    for y in SET_DELAY.y..SET_HIDDEN.y + SET_HIDDEN.h {
                        for x in (SET_HIDDEN.x + y % 2..SET_DELAY.x + SET_DELAY.w).step_by(2) {
                            c.fill(Rect::new(x, y, 1, 1), Ink::White);
                        }
                    }
                    c.faded(SET_HIDDEN.x, SET_DELAY.y + 3, "When");
                    c.faded(SET_DELAY.x + 5, SET_DELAY.y + 2, &delay);
                    c.faded(SET_HIDDEN.x + 19, SET_HIDDEN.y + 1, hidden);
                }
                c.fill(Rect::new(SET_BOOT.x, 150, SET_BOOT.w, 1), Ink::Black);
                c.check(SET_TURN, "Turn the fans in the list", *turn, f == Focus::Turn);
                // First start again: its own steps, reached from here without storing these settings.
                c.fill(Rect::new(SET_BOOT.x, 194, SET_BOOT.w, 1), Ink::Black);
                c.text(SET_BOOT.x, 204, "Find the fans again, name and place them.");
                c.button(SET_CALIBRATE, "Calibrate...", Button { focus: f == Focus::Setup, ..Button::default() });
                c.text_in(SET_ABOUT, "About 2 minutes", Align::Left);
                c.button(SET_CANCEL, "Cancel", Button { focus: f == Focus::Cancel, ..Button::default() });
                c.button(SET_OK, "OK", Button { default: true, focus: f == Focus::Ok, ..Button::default() });
            }
        }
    }
}

impl Menu {
    fn new(x: i32, y: i32, items: Vec<(String, Pick, bool)>) -> Self {
        let widest = items.iter().map(|i| text_width(&i.0)).max().unwrap_or(0);
        let w = (widest + 40).max(120);
        let h = 18 * items.len() as i32 + 4;
        let hot = items.iter().position(|i| i.2).or_else(|| items.iter().position(|i| i.1 != Pick::Sep)).unwrap_or(0);
        // Kept inside the window: a menu under a control near the edge slides up or left instead.
        let (x, y) = (x.min(WIDTH - w - 2), y.min(HEIGHT - h - 2));
        Self { rect: Rect::new(x, y, w, h), items, hot }
    }

    /// Moves the hot item by `d`, skipping separators.
    fn step(&mut self, d: i32) {
        let n = self.items.len() as i32;
        let mut i = self.hot as i32;
        for _ in 0..n {
            i = (i + d).rem_euclid(n);
            if self.items[i as usize].1 != Pick::Sep {
                self.hot = i as usize;
                return;
            }
        }
    }

    /// Index of the item under the pointer.
    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        if !self.rect.contains(x, y) || y < self.rect.y + 1 {
            return None;
        }
        let k = ((y - self.rect.y - 1) / 18) as usize;
        (k < self.items.len()).then_some(k)
    }
}

fn draw_menu(c: &mut Canvas, m: &Menu) {
    let labels: Vec<&str> = m.items.iter().map(|i| i.0.as_str()).collect();
    c.menu(m.rect, &labels, Some(m.hot), None);
    for (i, (_, pick, on)) in m.items.iter().enumerate() {
        let y = m.rect.y + 1 + 18 * i as i32;
        let hot = i == m.hot;
        if *pick == Pick::Sep {
            c.fill(Rect::new(m.rect.x + 3, y + 8, m.rect.w - 8, 1), Ink::Black);
        }
        if *on {
            tick(c, m.rect.x + 4, y + 6, hot);
        }
    }
}

/// Check mark, 7x4 px, drawn by hand because the kit's tick is private. XOR on a hot row.
fn tick(c: &mut Canvas, x: i32, y: i32, invert: bool) {
    const MARK: [(i32, i32); 14] = [
        (0, 2),
        (1, 3),
        (2, 4),
        (3, 3),
        (4, 2),
        (5, 1),
        (6, 0),
        (0, 3),
        (1, 4),
        (2, 5),
        (3, 4),
        (4, 3),
        (5, 2),
        (6, 1),
    ];
    for (dx, dy) in MARK {
        c.fill(Rect::new(x + dx, y + dy, 1, 1), if invert { Ink::Invert } else { Ink::Black });
    }
}

// ----- pure helpers --------------------------------------------------------------------------

/// A value axis with round ends and at most one line between them.
struct Axis {
    r: Rect,
    lo: f32,
    hi: f32,
    step: f32,
}

impl Axis {
    /// Covers at least `lo` to `hi`.
    fn new(r: Rect, [lo, hi]: [f32; 2]) -> Self {
        let parts = |s: f32| (hi / s).ceil() - (lo / s).floor();
        let step = [5.0, 10.0, 20.0, 30.0, 40.0, 50.0, 100.0].into_iter().find(|&s| parts(s) <= 2.0).unwrap_or(200.0);
        Self { r, lo: (lo / step).floor() * step, hi: (hi / step).ceil() * step, step }
    }

    fn y(&self, v: f32) -> i32 {
        let part = ((v - self.lo) / (self.hi - self.lo)).clamp(0.0, 1.0);
        self.r.y + self.r.h - 1 - (part * (self.r.h - 1) as f32).round() as i32
    }

    /// The frame, the line in the middle, and the numbers on the left.
    fn draw(&self, c: &mut Canvas, frame: Rect) {
        c.frame(frame);
        let n = ((self.hi - self.lo) / self.step).round() as i32;
        for k in 0..=n {
            let v = self.lo + k as f32 * self.step;
            let y = self.y(v);
            if k > 0 && k < n {
                for x in (self.r.x..self.r.x + self.r.w).step_by(4) {
                    c.fill(Rect::new(x, y, 1, 1), Ink::Black);
                }
            }
            // The numbers at the ends stay beside the frame.
            let ty = (y - 8).clamp(frame.y - 3, frame.y + frame.h - 13);
            c.text_in(Rect::new(frame.x - 40, ty, 36, 16), &format!("{v:.0}"), Align::Right);
        }
    }
}

/// The fan picture at `FRAMES` angles, `n` px square.
fn fan_frames(n: i32) -> Vec<Canvas> {
    (0..FRAMES)
        .map(|i| {
            let mut c = Canvas::new(n, n);
            c.fan(0, 0, n, i as f32 / FRAMES as f32 / BLADES);
            c
        })
        .collect()
}

/// Where the bars of noise, CPU and GPU start, each with its number behind it.
const CMP_COLS: [i32; 3] = [122, 264, 390];

/// Rounded, without a minus zero.
fn whole(v: f32) -> f32 {
    v.round() + 0.0
}

/// A microphone, 11x14 px, its top centre at `(x, y)`.
fn draw_mic(c: &mut Canvas, x: i32, y: i32, ink: Ink) {
    for (dx, dy, w, h) in [
        (-1, 0, 3, 1),
        (-2, 1, 5, 6),
        (-1, 7, 3, 1),
        (-5, 5, 1, 3),
        (5, 5, 1, 3),
        (-4, 8, 1, 1),
        (4, 8, 1, 1),
        (-3, 9, 7, 1),
        (0, 10, 1, 3),
        (-3, 13, 7, 1),
    ] {
        c.fill(Rect::new(x + dx, y + dy, w, h), ink);
    }
}

/// 16x16 px, so that it is in the middle of its button.
fn draw_cog(c: &mut Canvas, x: i32, y: i32, ink: Ink) {
    const COG: [&str; 16] = [
        "......####......",
        "...#..####..#...",
        "..###.####.###..",
        ".##############.",
        "..############..",
        "...####..####...",
        "######....######",
        "#####......#####",
        "#####......#####",
        "######....######",
        "...####..####...",
        "..############..",
        ".##############.",
        "..###.####.###..",
        "...#..####..#...",
        "......####......",
    ];
    for (dy, row) in COG.iter().enumerate() {
        for (dx, _) in row.match_indices('#') {
            c.fill(Rect::new(x + dx as i32, y + dy as i32, 1, 1), ink);
        }
    }
}

/// The program's version for the footer. With the letter O: the dot in the font's zero makes so short a text busy.
pub(super) fn version() -> String {
    concat!("v", env!("CARGO_PKG_VERSION")).replace('0', "O")
}

fn title_action(x: i32, y: i32) -> Action {
    let close = Canvas::close_box(Rect::new(0, 0, WIDTH, TITLE_H)).inset(-2);
    if close.contains(x, y) { Action::Close } else { Action::MoveWindow }
}

/// Name, noise and cooling rects of one line of the report table.
fn columns(y: i32) -> [Rect; 3] {
    [Rect::new(16, y, 176, 16), Rect::new(192, y, 88, 16), Rect::new(300, y, 196, 16)]
}

/// Greedy word wrap to `width` px. A word wider than a line is cut between characters.
fn wrap(s: &str, width: i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in s.split_whitespace() {
        let joined = if line.is_empty() { word.to_string() } else { format!("{line} {word}") };
        if text_width(&joined) <= width {
            line = joined;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line));
        }
        for ch in word.chars() {
            line.push(ch);
            if text_width(&line) > width {
                line.pop();
                lines.push(std::mem::take(&mut line));
                line.push(ch);
            }
        }
    }
    if !line.is_empty() || lines.is_empty() {
        lines.push(line);
    }
    lines
}

/// The notes of a report as lines, word-wrapped.
fn note_lines(notes: &[String]) -> Vec<String> {
    notes.iter().flat_map(|n| wrap(n, CAL_WIDTH)).collect()
}

fn short(name: &str) -> String {
    name.chars().take(MAX_MIC).collect()
}

fn mic_label(mics: &[Mic], pick: Option<usize>) -> String {
    pick.and_then(|i| mics.get(i)).map_or("No microphone".into(), |m| short(&m.name))
}

/// What the question says about the chosen microphone, or why none is usable.
fn ask_hint(mics: &[Mic], pick: Option<usize>, reason: Option<&str>) -> Option<String> {
    match pick.and_then(|i| mics.get(i)) {
        Some(m) if !m.raw => Some("Windows may filter this microphone.".into()),
        Some(_) => None,
        None => reason.map(String::from),
    }
}

fn time_left(seconds: f32) -> String {
    match finite(Some(seconds)) {
        Some(s) if s >= 60.0 => format!("About {:.0} min left", s / 60.0),
        Some(_) => "Less than a minute left".into(),
        None => "Time left unknown".into(),
    }
}

fn noise_text(noise: Option<f32>) -> String {
    match finite(noise) {
        Some(db) => format!("{db:+.0} dB"),
        None => "inaudible".into(),
    }
}

fn finite(v: Option<f32>) -> Option<f32> {
    v.filter(|x| x.is_finite())
}

fn temp_text(t: Option<f32>) -> String {
    finite(t).map_or("--".into(), |t| format!("{t:.0}"))
}

fn rpm_text(rpm: Option<f32>) -> String {
    match finite(rpm) {
        None => "--".into(),
        Some(r) if r <= 0.0 => "off".into(),
        Some(r) => format!("{r:.0} rpm"),
    }
}

fn duty_text(row: &Row) -> String {
    match row.mode {
        Mode::Software => finite(row.duty).map_or("--".into(), |d| format!("{d:.0}%")),
        Mode::Firmware if row.card() && row.rpm == Some(0.0) => "0%".into(),
        Mode::Firmware if row.card() => "card".into(),
        Mode::Firmware => "BIOS".into(),
        Mode::Unknown => "--".into(),
    }
}

fn is_card(id: &str) -> bool {
    id.starts_with("nvml")
}

/// Fans of one card share a key: `nvml0/0` and `nvml0/1` are both `nvml0`.
fn group_key(id: &str) -> &str {
    if is_card(id) { id.split('/').next().unwrap_or(id) } else { id }
}

fn role_name(r: Role) -> &'static str {
    match r {
        Role::Cpu => "CPU",
        Role::Pump => "Pump",
        Role::Case => "Case",
        Role::Gpu => "GPU",
        Role::Unknown => "Unknown",
    }
}

fn is_text(f: Focus) -> bool {
    matches!(
        f,
        Focus::Name
            | Focus::Min
            | Focus::Max
            | Focus::Start
            | Focus::Stop
            | Focus::CpuCeil
            | Focus::GpuCeil
            | Focus::Apps
    )
}

/// Rows for the fans that are visible: a reading, or a fixed duty. Hidden: no reading and under firmware control.
fn build_rows(fans: &[Fan]) -> Vec<Row> {
    let mut groups: Vec<(&str, Vec<&Fan>)> = Vec::new();
    for f in fans {
        let k = group_key(&f.id);
        match groups.iter_mut().find(|g| g.0 == k) {
            Some(g) => g.1.push(f),
            None => groups.push((k, vec![f])),
        }
    }
    groups
        .into_iter()
        .filter(|(_, m)| m.iter().any(|f| finite(f.rpm).is_some() || f.mode == Mode::Software))
        .map(|(_, m)| {
            let rpm = m.iter().filter_map(|f| finite(f.rpm)).reduce(f32::max);
            let soft = m.iter().find(|f| f.mode == Mode::Software);
            let mode = if soft.is_some() {
                Mode::Software
            } else if m.iter().any(|f| f.mode == Mode::Firmware) {
                Mode::Firmware
            } else {
                Mode::Unknown
            };
            Row { ids: m.iter().map(|f| f.id.clone()).collect(), rpm, mode, duty: soft.and_then(|f| finite(f.duty)) }
        })
        .collect()
}

/// Settings for a fan the config does not list yet. Guessed; calibration will refine them.
fn guess(f: &Fan) -> FanCfg {
    let card = is_card(&f.id);
    let role = if card {
        Role::Gpu
    } else if f.name == "CPU Fan" {
        Role::Cpu
    } else if f.name == "CPU Optional" {
        Role::Pump // often one, and never stopping a fan is safe
    } else {
        Role::Case
    };
    FanCfg {
        id: f.id.clone(),
        name: if card { "GPU".into() } else { f.name.clone() },
        role,
        // Above 0 a fan can never stop.
        min: if matches!(role, Role::Gpu | Role::Case) { 0.0 } else { 20.0 },
        max: 100.0,
        start: 30.0,
        stop: if card { 30.0 } else { 20.0 },
    }
}

fn dialog_rect(d: &Dialog) -> Rect {
    match d {
        Dialog::Fan { limits, .. } => {
            let h = 102 + 28 * fan_fields(*limits).len() as i32;
            Rect::new(76, (HEIGHT - h) / 2, 360, h)
        }
        Dialog::Profile { .. } => PROFILE_DLG,
        Dialog::Settings { .. } => SETTINGS_DLG,
    }
}

fn fan_fields(limits: bool) -> &'static [(Focus, &'static str, &'static str)] {
    &FAN_FIELDS[if limits { 2 } else { 0 }..]
}

/// Focusable controls of the open dialog, with their rects.
fn dialog_controls(d: &Dialog) -> Vec<(Focus, Rect)> {
    match d {
        Dialog::Fan { limits, .. } => {
            let r = dialog_rect(d);
            let fields = fan_fields(*limits).iter().enumerate().map(|(i, f)| {
                let w = match f.0 {
                    Focus::Name => 240,
                    Focus::Role => 150,
                    _ => 56,
                };
                (f.0, Rect::new(r.x + 72, r.y + 34 + 28 * i as i32, w, 22))
            });
            let y = r.y + r.h - 38;
            fields
                .chain([(Focus::Ok, Rect::new(r.x + 264, y, 80, 24)), (Focus::Cancel, Rect::new(r.x + 172, y, 80, 24))])
                .collect()
        }
        Dialog::Profile { .. } => vec![
            (Focus::Name, Rect::new(170, 60, 270, 22)),
            (Focus::CpuCeil, Rect::new(170, 90, 90, 22)),
            (Focus::GpuCeil, Rect::new(170, 120, 90, 22)),
            (Focus::Gamma, Rect::new(170, 168, 270, 18)),
            (Focus::StopCase, Rect::new(170, 200, 270, 18)),
            (Focus::StopGpu, Rect::new(170, 226, 270, 18)),
            (Focus::Apps, Rect::new(170, 254, 270, 22)),
            (Focus::Ok, Rect::new(342, 334, 80, 24)),
            (Focus::Cancel, Rect::new(250, 334, 80, 24)),
        ],
        Dialog::Settings { start, .. } => {
            let mut v = vec![(Focus::Boot, SET_BOOT)];
            if start.on {
                v.extend([(Focus::Delay, SET_DELAY), (Focus::Hidden, SET_HIDDEN)]);
            }
            v.extend([
                (Focus::Turn, SET_TURN),
                (Focus::Setup, SET_CALIBRATE),
                (Focus::Ok, SET_OK),
                (Focus::Cancel, SET_CANCEL),
            ]);
            v
        }
    }
}

fn num(s: &str, lo: f32, hi: f32, what: &str, unit: &str) -> Result<f32, String> {
    let v: f32 = s.trim().parse().map_err(|_| format!("{what} must be a number"))?;
    if v.is_finite() && (lo..=hi).contains(&v) { Ok(v) } else { Err(format!("{what} must be {lo:.0}-{hi:.0} {unit}")) }
}

/// Checks the four numbers of a fan with the rules of `Config::load`. Returns min, max, start, stop.
fn fan_form(name: &str, min: &str, max: &str, start: &str, stop: &str) -> Result<[f32; 4], String> {
    if name.trim().is_empty() {
        return Err("Name must not be empty.".into());
    }
    let min_v = num(min, 0.0, 100.0, "Min", "%")?;
    let max_v = num(max, 0.0, 100.0, "Max", "%")?;
    if min_v > max_v {
        return Err("Min must not be above Max.".into());
    }
    Ok([min_v, max_v, num(start, 0.0, 100.0, "Start", "%")?, num(stop, 0.0, 100.0, "Stop", "%")?])
}

/// Checks a profile with the rules of `Config::load`. `others` are the names of the other profiles.
fn profile_form(others: Vec<&str>, name: &str, cpu: &str, gpu: &str, slider: f32) -> Result<(f32, f32, f32), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("Name must not be empty.".into());
    }
    if others.contains(&name) {
        return Err(format!("A profile called {name} exists already."));
    }
    let cpu_v = num(cpu, 50.0, 90.0, "CPU ceiling", "°C")?;
    let gpu_v = num(gpu, 50.0, 83.0, "GPU ceiling", "°C")?;
    // Inverse of the slider mapping in `open_profile_dialog`. Clamped so rounding stays in range.
    let gamma = (3.0 * (0.2f32 / 3.0).powf(slider)).clamp(0.2, 3.0);
    Ok((cpu_v, gpu_v, gamma))
}

/// Index of the point under the pointer, within 4 px.
fn point_at(inner: Rect, list: &[[f32; 2]], x: i32, y: i32) -> Option<usize> {
    list.iter()
        .enumerate()
        .map(|(i, p)| (i, (x_of(inner, p[0]) - x).abs().max((y_of(inner, p[1]) - y).abs())))
        .filter(|&(_, d)| d <= 4)
        .min_by_key(|&(_, d)| d)
        .map(|(i, _)| i)
}

fn x_of(r: Rect, t: f32) -> i32 {
    r.x + ((t.clamp(T_MIN, T_MAX) - T_MIN) * r.w as f32 / (T_MAX - T_MIN)).round() as i32
}

fn y_of(r: Rect, pct: f32) -> i32 {
    r.y + r.h - (pct.clamp(0.0, 100.0) * r.h as f32 / 100.0).round() as i32
}

fn t_at(r: Rect, x: i32) -> f32 {
    (T_MIN + (x - r.x) as f32 * (T_MAX - T_MIN) / r.w as f32).round().clamp(T_MIN, T_MAX)
}

fn v_at(r: Rect, y: i32) -> f32 {
    ((r.y + r.h - y) as f32 * 100.0 / r.h as f32).round().clamp(0.0, 100.0)
}

/// Moves point `i` to `(t, v)` between its neighbours, then pushes the neighbours so that the curve
/// keeps rising: temperatures strictly, percents never falling. Returns whether anything changed.
fn set_point(list: &mut [[f32; 2]], i: usize, t: f32, v: f32) -> bool {
    let before = list.to_vec();
    let lo = if i > 0 { list[i - 1][0] + 1.0 } else { T_MIN };
    let hi = if i + 1 < list.len() { list[i + 1][0] - 1.0 } else { T_MAX };
    list[i] = [t.max(lo).min(hi), v.clamp(0.0, 100.0)];
    for j in i + 1..list.len() {
        if list[j][1] < list[j - 1][1] {
            list[j][1] = list[j - 1][1];
        } else {
            break;
        }
    }
    for j in (0..i).rev() {
        if list[j][1] > list[j + 1][1] {
            list[j][1] = list[j + 1][1];
        } else {
            break;
        }
    }
    list.iter().zip(&before).any(|(a, b)| a != b)
}

/// Inserts a point at temperature `t`, its percent kept between the neighbours. `None` if a point
/// already has that temperature.
fn add_point(list: &mut Vec<[f32; 2]>, t: f32, v: f32) -> Option<usize> {
    let k = list.iter().position(|p| p[0] >= t).unwrap_or(list.len());
    if list.get(k).is_some_and(|p| p[0] == t) {
        return None;
    }
    let lo = if k > 0 { list[k - 1][1] } else { 0.0 };
    let hi = if k < list.len() { list[k][1] } else { 100.0 };
    list.insert(k, [t, v.max(lo).min(hi)]);
    Some(k)
}

/// Removes point `i`. The last point of a curve stays. Moves `point` back into range.
fn del_point(list: &mut Vec<[f32; 2]>, point: &mut usize) -> bool {
    if list.len() <= 1 {
        return false;
    }
    let i = (*point).min(list.len() - 1);
    list.remove(i);
    *point = i.min(list.len() - 1);
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{control::Status, hw::Snapshot};

    /// Writes an uncompressed 24-bit BMP, pixels doubled by `scale`. Same as the kit's sheet test.
    pub(super) fn write_bmp(path: &str, c: &Canvas, scale: usize) {
        let (w, h) = (c.w as usize * scale, c.h as usize * scale);
        let row = (w * 3 + 3) & !3;
        let size = 54 + row * h;
        let mut out = Vec::with_capacity(size);
        out.extend(b"BM");
        out.extend((size as u32).to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(54u32.to_le_bytes());
        out.extend(40u32.to_le_bytes());
        out.extend((w as i32).to_le_bytes());
        out.extend((h as i32).to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(24u16.to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(((row * h) as u32).to_le_bytes());
        out.extend([0u8; 16]);
        for r in 0..h {
            let sy = (h - 1 - r) / scale;
            for x in 0..w {
                let v = if c.px[sy * c.w as usize + x / scale] == 1 { 0 } else { 255 };
                out.extend([v, v, v]);
            }
            out.extend(std::iter::repeat_n(0u8, row - w * 3));
        }
        std::fs::create_dir_all("target").unwrap();
        std::fs::write(path, out).unwrap();
    }

    fn fan(id: &str, name: &str, rpm: Option<f32>, mode: Mode, duty: Option<f32>) -> Fan {
        Fan { id: id.into(), name: name.into(), rpm, mode, duty }
    }

    /// A PC with the fans of the dev machine: CPU fan, two case fans, a hidden channel, and two GPU fans.
    pub(super) fn pc() -> Shared {
        let fans = vec![
            fan("ite/0", "CPU Fan", Some(850.0), Mode::Software, Some(50.0)),
            fan("ite/1", "Front", Some(616.0), Mode::Software, Some(30.0)),
            fan("ite/2", "Rear", Some(1136.0), Mode::Firmware, None),
            fan("ite/3", "Bottom 1", None, Mode::Firmware, None),
            fan("nvml0/0", "GPU Fan 1", Some(0.0), Mode::Firmware, None),
            fan("nvml0/1", "GPU Fan 2", Some(0.0), Mode::Firmware, None),
        ];
        let temps = vec![
            crate::hw::Temp { id: "cpu".into(), name: "CPU".into(), celsius: Some(54.0) },
            crate::hw::Temp { id: "nvml0".into(), name: "GPU".into(), celsius: Some(36.0) },
        ];
        Shared {
            status: Status { snapshot: Snapshot { temps, fans, ..Default::default() }, ..Default::default() },
            profile: "Balanced".into(),
            idle: false,
            calibration: None,
            setup: None,
        }
    }

    /// A view with `pc` read once and the defaults stored.
    pub(super) fn view() -> View {
        let mut cfg = Config::default();
        cfg.profiles[1].fans.insert("ite/0".into(), Drive::Curve { cpu: CPU_CURVE.to_vec(), gpu: vec![] });
        let mut v = View::new(cfg, None);
        v.update(&pc());
        v
    }

    fn row_of(v: &View, key: &str) -> usize {
        v.rows.iter().position(|r| r.key() == key).unwrap()
    }

    fn select_row(v: &mut View, key: &str) {
        let k = key.to_string();
        v.select(k);
    }

    pub(super) fn click(v: &mut View, x: i32, y: i32) -> Vec<Action> {
        let mut out = v.input(Input::Down(x, y));
        out.extend(v.input(Input::Up(x, y)));
        out
    }

    pub(super) fn key(v: &mut View, k: Key) -> Vec<Action> {
        v.input(Input::Key(k))
    }

    /// The rules of `Config::load`.
    fn validate(cfg: &Config) -> Result<(), String> {
        cfg.check()
    }

    fn config_of(actions: &[Action]) -> Option<Config> {
        actions.iter().rev().find_map(|a| match a {
            Action::Apply(c) | Action::Save(c) => Some((**c).clone()),
            _ => None,
        })
    }

    fn curve_of(v: &View, key: &str, cpu: bool) -> Vec<[f32; 2]> {
        match v.drive(key) {
            Drive::Curve { cpu: c, gpu } => {
                if cpu {
                    c
                } else {
                    gpu
                }
            }
            d => panic!("not a curve: {d:?}"),
        }
    }

    /// Screen position of curve point `i` of the selected row, in the current tab.
    fn point_px(v: &View, i: usize) -> (i32, i32) {
        let list = v.curve().unwrap();
        (x_of(PLOT.inset(PLOT_PAD), list[i][0]), y_of(PLOT.inset(PLOT_PAD), list[i][1]))
    }

    #[test]
    fn tab_follows_the_fan() {
        let mut v = view();
        let both = Drive::Curve { cpu: CPU_CURVE.to_vec(), gpu: CASE_GPU_CURVE.to_vec() };
        let gpu = Drive::Curve { cpu: vec![], gpu: GPU_CURVE.to_vec() };
        v.cfg.profiles[1].fans.insert("ite/1".into(), both);
        v.cfg.profiles[1].fans.insert("nvml0/0".into(), gpu);
        for (temps, case) in [([54.0, 36.0], Tab::Cpu), ([45.0, 70.0], Tab::Gpu)] {
            v.temps = temps.map(Some);
            for (key, tab) in [("nvml0/0", Tab::Gpu), ("ite/0", Tab::Cpu), ("ite/1", case)] {
                select_row(&mut v, key);
                assert!(v.tab == tab, "{key} at {temps:?}");
            }
        }
        // The user's own choice of tab stays until another fan is selected.
        v.set_tab(Tab::Gpu);
        v.update(&pc());
        assert!(v.tab == Tab::Gpu && v.leader("ite/1") == Tab::Cpu);
    }

    #[test]
    fn profile_chosen_by_mouse() {
        let mut v = view();
        assert!(click(&mut v, 20, 30).is_empty(), "opening the menu does not act");
        let menu = v.menu.clone().unwrap();
        let silent = menu.items.iter().position(|i| i.0 == "Silent").unwrap();
        let y = menu.rect.y + 1 + 18 * silent as i32 + 9;
        let acts = click(&mut v, menu.rect.x + 30, y);
        assert!(v.menu.is_none());
        assert_eq!(v.cfg.active, "Silent");
        let saved = acts.iter().any(|a| matches!(a, Action::Save(c) if c.active == "Silent"));
        assert!(saved, "choosing the active profile saves it: {acts:?}");
    }

    #[test]
    fn choosing_profile_keeps_other_edits_unsaved() {
        let mut v = view();
        // An unsaved curve edit, then pick another profile: only the choice is stored.
        select_row(&mut v, "ite/0");
        v.focus = Focus::Curve;
        key(&mut v, Key::Up);
        assert!(v.dirty());
        let acts = v.choose_profile(2);
        assert!(v.dirty(), "the curve edit is still unsaved");
        let saved = acts
            .iter()
            .find_map(|a| match a {
                Action::Save(c) => Some((**c).clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(saved.active, "Gaming");
        assert_eq!(saved.profiles[1].fans, v.stored.profiles[1].fans, "the nudge is not stored");
        assert_ne!(v.cfg.profiles[1].fans, saved.profiles[1].fans);
        validate(&saved).unwrap();
    }

    #[test]
    fn keyboard_walk_changes_mode_and_saves() {
        let mut v = view();
        select_row(&mut v, "ite/1");
        // Tab from Fans over the four tabs, Revert and Save to Mode, open the menu, walk to "Fixed speed" and pick it.
        for _ in 0..7 {
            key(&mut v, Key::Tab);
        }
        assert_eq!(v.focus, Focus::Mode);
        key(&mut v, Key::Enter);
        while v.menu.as_ref().unwrap().items[v.menu.as_ref().unwrap().hot].0 != "Fixed speed" {
            key(&mut v, Key::Down);
        }
        let acts = key(&mut v, Key::Enter);
        assert!(matches!(v.drive("ite/1"), Drive::Manual(_)), "{acts:?}");
        // Focus the slider, nudge it, and save with the default button.
        while v.focus != Focus::Slider {
            key(&mut v, Key::Tab);
        }
        key(&mut v, Key::Right);
        key(&mut v, Key::Right);
        assert_eq!(v.drive("ite/1"), Drive::Manual(52.0));
        while v.focus != Focus::Save {
            key(&mut v, Key::Tab);
        }
        let acts = key(&mut v, Key::Space);
        assert!(matches!(acts.as_slice(), [Action::Save(c)] if c.fans.len() >= 2), "{acts:?}");
        assert!(v.dirty(), "not saved before the file is written");
        v.saved(config_of(&acts).unwrap());
        assert!(!v.dirty());
        validate(&v.stored).unwrap();
    }

    #[test]
    fn slider_follows_the_mouse_over_its_whole_length() {
        let same = Drive::Same { fan: "ite/0".into(), offset: 0.0 };
        for (drive, low, high) in [(Drive::Manual(50.0), 0.0, 100.0), (same, -50.0, 50.0)] {
            // Press in several places: the hidden temperature tabs lie under most of the slider.
            for start in [SLIDER.x + 8, SLIDER.x + 60, SLIDER.x + 118, SLIDER.x + SLIDER.w - 8] {
                let mut v = view();
                select_row(&mut v, "ite/1");
                v.set_drive(&["ite/1".to_string()], drive.clone());
                let y = SLIDER.y + 8;
                let value = |v: &View| match v.drive("ite/1") {
                    Drive::Manual(p) => p,
                    Drive::Same { offset, .. } => offset,
                    d => panic!("{d:?}"),
                };
                v.input(Input::Down(start, y));
                v.input(Input::Move(SLIDER.x, y));
                assert_eq!(value(&v), low, "pressed at {start}");
                v.input(Input::Move(SLIDER.x + SLIDER.w, y + 40));
                assert_eq!(value(&v), high, "pressed at {start}");
                assert!(matches!(v.input(Input::Up(0, 0)).as_slice(), [Action::Apply(_)]));
            }
        }
    }

    #[test]
    fn drag_point_gives_valid_curve() {
        let mut v = view();
        select_row(&mut v, "ite/0");
        let (x, y) = point_px(&v, 1);
        v.input(Input::Down(x, y));
        // Raise point 1 above the one to its right: the right neighbour must be pushed up.
        v.input(Input::Move(x, y - 40));
        let c = curve_of(&v, "ite/0", true);
        assert!(c.windows(2).all(|w| w[0][0] < w[1][0] && w[0][1] <= w[1][1]), "{c:?}");
        let acts = v.input(Input::Up(x, y - 40));
        assert!(matches!(acts.as_slice(), [Action::Apply(_)]), "{acts:?}");
        validate(&v.cfg).unwrap();
    }

    #[test]
    fn random_drags_keep_the_config_valid() {
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut v = view();
        select_row(&mut v, "ite/0");
        let mut last = v.cfg.clone();
        for _ in 0..300 {
            let i = next(4) as usize;
            let list = v.curve().unwrap();
            let i = i.min(list.len() - 1);
            let (x, y) = point_px(&v, i);
            v.input(Input::Down(x, y));
            for _ in 0..5 {
                let (dx, dy) = (next(41) as i32 - 20, next(141) as i32 - 70);
                v.input(Input::Move(x + dx, y + dy));
            }
            let acts = v.input(Input::Up(x, y));
            if let Some(c) = config_of(&acts)
                && c != last
            {
                validate(&c).unwrap_or_else(|e| panic!("invalid after drag: {e}"));
                last = c;
            }
        }
    }

    #[test]
    fn add_and_delete_points() {
        let mut v = view();
        select_row(&mut v, "ite/0");
        let n = curve_of(&v, "ite/0", true).len();
        let acts = v.input(Input::Double(x_of(PLOT.inset(PLOT_PAD), 50.0), y_of(PLOT.inset(PLOT_PAD), 40.0)));
        assert_eq!(curve_of(&v, "ite/0", true).len(), n + 1);
        assert!(matches!(acts.as_slice(), [Action::Apply(_)]));
        // A right click beside it does nothing, and neither does the key. On it, it removes it.
        let right = |v: &mut View, t: f32, p: f32| {
            let r = PLOT.inset(PLOT_PAD);
            v.input(Input::Right(x_of(r, t), y_of(r, p)))
        };
        assert_eq!(right(&mut v, 50.0, 90.0), []);
        v.focus = Focus::Curve;
        key(&mut v, Key::Delete);
        assert_eq!(curve_of(&v, "ite/0", true).len(), n + 1);
        assert!(matches!(right(&mut v, 50.0, 40.0).as_slice(), [Action::Apply(_)]));
        assert_eq!(curve_of(&v, "ite/0", true).len(), n);
        // The last point stays.
        for _ in 0..10 {
            let p = curve_of(&v, "ite/0", true)[0];
            right(&mut v, p[0], p[1]);
        }
        assert_eq!(curve_of(&v, "ite/0", true).len(), 1);
        validate(&v.cfg).unwrap();
    }

    #[test]
    fn arrows_nudge_the_point() {
        let mut v = view();
        select_row(&mut v, "ite/0");
        v.focus = Focus::Curve;
        v.point = 0;
        let before = curve_of(&v, "ite/0", true)[0];
        key(&mut v, Key::Up);
        key(&mut v, Key::Right);
        let after = curve_of(&v, "ite/0", true)[0];
        assert_eq!(after, [before[0] + 1.0, before[1] + 1.0]);
    }

    #[test]
    fn update_during_drag_changes_nothing() {
        let mut v = view();
        select_row(&mut v, "ite/0");
        let (x, y) = point_px(&v, 2);
        v.input(Input::Down(x, y));
        v.input(Input::Move(x + 3, y - 10));
        let mid = v.cfg.clone();
        let sel = v.sel.clone();
        v.update(&pc());
        assert_eq!(v.cfg, mid);
        assert_eq!(v.sel, sel);
        v.input(Input::Move(x + 3, y - 20));
        assert_ne!(v.cfg, mid, "the drag goes on after an update");
    }

    #[test]
    fn two_gpu_fans_are_one_row_and_edit_together() {
        let mut v = view();
        assert_eq!(v.rows.iter().filter(|r| r.card()).count(), 1, "one GPU row");
        let card = row_of(&v, "nvml0/0");
        assert_eq!(v.rows[card].ids.len(), 2);
        // A mode change on the card row goes to both fans.
        select_row(&mut v, "nvml0/0");
        let acts = v.set_mode(Choice::Fixed);
        assert_eq!(v.drive("nvml0/0"), Drive::Manual(50.0));
        assert_eq!(v.drive("nvml0/1"), Drive::Manual(50.0));
        assert!(matches!(acts.as_slice(), [Action::Apply(_)]));
        // Dragging the slider moves both.
        let acts = key(&mut v, Key::Tab);
        assert!(acts.is_empty());
        v.focus = Focus::Slider;
        key(&mut v, Key::Right);
        assert_eq!(v.drive("nvml0/1"), Drive::Manual(51.0));
        // Curve on the card: both fans get the GPU curve.
        let mut w = view();
        select_row(&mut w, "nvml0/0");
        w.set_mode(Choice::Curve);
        let c = config_of(&[w.apply()]).unwrap();
        assert_eq!(c.profiles[1].fans["nvml0/0"], c.profiles[1].fans["nvml0/1"]);
        assert_eq!(curve_of(&w, "nvml0/1", false), GPU_CURVE.to_vec());
    }

    #[test]
    fn same_as_follows_and_follower_resets() {
        let mut v = view();
        select_row(&mut v, "ite/2");
        v.set_mode(Choice::Same("ite/1".into()));
        assert!(matches!(v.drive("ite/2"), Drive::Same { ref fan, .. } if fan == "ite/1"));
        // Now make ite/1 "Same as" another fan: its follower must not point at a Same fan.
        select_row(&mut v, "ite/1");
        v.set_mode(Choice::Same("ite/0".into()));
        assert_eq!(v.drive("ite/2"), Drive::Firmware);
        validate(&v.cfg).unwrap();
    }

    #[test]
    fn fan_info_dialog_valid_invalid_cancel() {
        let mut v = view();
        select_row(&mut v, "ite/1");
        // Info opens with Enter on its button.
        v.focus = Focus::Info;
        key(&mut v, Key::Enter);
        assert!(v.dialog.is_some());
        // Invalid: min above max. The dialog stays open with a reason.
        *v.text_mut(Focus::Min).unwrap() = "90".into();
        *v.text_mut(Focus::Max).unwrap() = "50".into();
        v.focus = Focus::Ok;
        assert!(key(&mut v, Key::Enter).is_empty());
        assert!(v.dialog.is_some());
        // Valid: rename and OK.
        v.focus = Focus::Name;
        *v.text_mut(Focus::Name).unwrap() = "Top".into();
        *v.text_mut(Focus::Min).unwrap() = "10".into();
        *v.text_mut(Focus::Max).unwrap() = "100".into();
        v.focus = Focus::Ok;
        let acts = key(&mut v, Key::Enter);
        assert!(v.dialog.is_none());
        assert_eq!(config_of(&acts).unwrap().fans.iter().find(|f| f.id == "ite/1").unwrap().name, "Top");
        // Cancel changes nothing.
        let before = v.cfg.clone();
        v.focus = Focus::Info;
        key(&mut v, Key::Enter);
        v.text_mut(Focus::Name).unwrap().push('X');
        key(&mut v, Key::Escape);
        assert!(v.dialog.is_none());
        assert_eq!(v.cfg, before);
    }

    #[test]
    fn profile_dialog_valid_invalid_cancel() {
        let mut v = view();
        // Invalid: ceiling out of range.
        v.open_profile_dialog(Some(1), v.cfg.profiles[1].clone());
        v.focus = Focus::CpuCeil;
        v.text_mut(Focus::CpuCeil).unwrap().clear();
        v.text_mut(Focus::CpuCeil).unwrap().push_str("95");
        v.focus = Focus::Ok;
        assert!(key(&mut v, Key::Enter).is_empty());
        assert!(v.dialog.is_some());
        // Name clash with another profile.
        v.focus = Focus::Name;
        v.text_mut(Focus::Name).unwrap().clear();
        v.text_mut(Focus::Name).unwrap().push_str("Gaming");
        v.focus = Focus::Ok;
        assert!(key(&mut v, Key::Enter).is_empty());
        // Valid: edit Balanced (renamed to Desk, and it stays the active one) with a link.
        v.focus = Focus::Name;
        *v.text_mut(Focus::Name).unwrap() = "Desk".into();
        *v.text_mut(Focus::CpuCeil).unwrap() = "76".into();
        *v.text_mut(Focus::Apps).unwrap() = "a.exe, b.exe ,".into();
        v.focus = Focus::Ok;
        let acts = key(&mut v, Key::Enter);
        assert!(v.dialog.is_none());
        let c = config_of(&acts).unwrap();
        assert_eq!(c.active, "Desk");
        assert_eq!(c.profiles[1].cpu_ceiling, 76.0);
        assert_eq!(c.profiles[1].apps, vec!["a.exe".to_string(), "b.exe".to_string()]);
        assert!(!c.profiles[1].fans.is_empty(), "the fans of the profile are kept");
        validate(&c).unwrap();
        // New profile, then cancel: nothing is added.
        let before = v.cfg.clone();
        v.activate(Pick::New);
        v.text_mut(Focus::Name).unwrap().push('!');
        v.focus = Focus::Cancel;
        key(&mut v, Key::Enter);
        assert_eq!(v.cfg, before);
        // New profile, OK: it is added under a unique name.
        v.activate(Pick::New);
        v.focus = Focus::Ok;
        key(&mut v, Key::Enter);
        assert_eq!(v.cfg.profiles.len(), before.profiles.len() + 1);
        assert_eq!(v.cfg.profiles.last().unwrap().name, "New profile");
    }

    #[test]
    fn profile_dialog_slider_maps_to_valid_gamma() {
        for s in [0.0f32, 0.3, 0.5, 1.0] {
            let (_, _, g) = profile_form(vec![], "x", "80", "72", s).unwrap();
            assert!((0.2..=3.0).contains(&g), "{g}");
        }
        assert!(profile_form(vec![], "x", "nan", "72", 0.0).is_err());
        assert!(profile_form(vec!["x"], "x", "80", "72", 0.0).is_err());
    }

    #[test]
    fn nan_and_missing_readings_draw() {
        let mut v = view();
        let mut s = pc();
        s.status.snapshot.temps[0].celsius = Some(f32::NAN);
        s.status.snapshot.temps.pop();
        s.status.snapshot.fans[0].rpm = Some(f32::NAN);
        s.status.snapshot.fans[1].duty = Some(f32::NAN);
        v.update(&s);
        let _ = v.draw();
        assert!(v.temps[0].is_none() && v.temps[1].is_none());
        select_row(&mut v, "ite/2");
        v.set_mode(Choice::Same("ite/0".into()));
        let _ = v.draw();
        v.update(&Shared::default());
        let _ = v.draw();
    }

    #[test]
    fn fuzz_never_panics_and_configs_stay_valid() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next = move |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let mut v = view();
        let mut validated: Vec<Config> = Vec::new();
        let keys = [
            Key::Tab,
            Key::BackTab,
            Key::Enter,
            Key::Escape,
            Key::Space,
            Key::Delete,
            Key::Backspace,
            Key::Left,
            Key::Right,
            Key::Up,
            Key::Down,
            Key::Home,
            Key::End,
        ];
        for step in 0..20_000 {
            let ev = match next(7) {
                0 => Input::Down(next(560) as i32 - 24, next(512) as i32 - 20),
                1 => Input::Double(next(560) as i32 - 24, next(512) as i32 - 20),
                2 => Input::Move(next(560) as i32 - 24, next(512) as i32 - 20),
                3 => Input::Up(next(560) as i32 - 24, next(512) as i32 - 20),
                4 => Input::Key(keys[next(keys.len() as u64) as usize]),
                5 => Input::Right(next(560) as i32 - 24, next(512) as i32 - 20),
                _ => Input::Char(char::from(32 + next(95) as u8)),
            };
            let acts = if step % 2_000 == 0 {
                v.update(&random_shared(&mut next))
            } else if step % 700 == 0 {
                v.mics(random_mics(&mut next));
                vec![]
            } else if step % 900 == 0 {
                v.set_rig(random_rig(&mut next));
                v.show_panel(Panel::Rig);
                vec![]
            } else {
                v.input(ev)
            };
            for a in &acts {
                if let Action::Apply(c) | Action::Save(c) = a
                    && !validated.contains(&**c)
                {
                    validate(c).unwrap_or_else(|e| panic!("step {step}: {ev:?} gave invalid config: {e}"));
                    validated.push((**c).clone());
                }
            }
            if step % 500 == 0 {
                let _ = v.draw();
            }
        }
        validate(&v.cfg).unwrap();
    }

    /// The fans of `pc` as a calibration would find them, with a solved curve in every profile.
    fn calibrated() -> View {
        let f = |id: &str, role, rpm: [f32; 2], stop, db: f32| FanModel {
            id: id.into(),
            role,
            map: vec![[stop, rpm[0]], [100.0, rpm[1]]],
            start: stop + 5.0,
            stop,
            noise: crate::model::NoiseLaw { a: db - 55.0 * rpm[1].log10(), k: 55.0 },
            tones: vec![],
            avoid: vec![],
            blades: None,
        };
        let fans = vec![
            f("nvml0/0", Role::Gpu, [1000.0, 3300.0], 30.0, -51.0),
            f("ite/0", Role::Cpu, [380.0, 1500.0], 20.0, -59.0),
            f("ite/1", Role::Case, [450.0, 1500.0], 20.0, -60.0),
            f("ite/2", Role::Case, [400.0, 3170.0], 10.0, -54.0),
        ];
        let thermal = crate::model::Thermal {
            room: 25.0,
            c0: 8.0,
            c: vec![0.0, 0.0, 10.0, 12.0],
            a_cpu: 0.3,
            b_cpu: 0.06,
            w_gpu: 0.8,
            a_gpu: 0.13,
            b_gpu: 0.08,
            cpu_fan: 1,
            gpu_fan: 0,
        };
        let heat = [[40.0, 100.0], [12.0, 115.0]];
        let model = Model { room_db: -72.0, heat: Some(heat), fans, thermal };
        let mut cfg = Config::default();
        for p in &mut cfg.profiles {
            let heat = optimize::Heat { cpu: heat[0], gpu: heat[1], limit: [90.0, 83.0] };
            p.fans = optimize::solve(&model, p, heat).unwrap().drives;
        }
        let mut v = View::new(cfg, Some(model));
        let mut s = pc();
        (s.status.snapshot.cpu_watts, s.status.snapshot.gpu_watts) = (Some(60.0), Some(35.0));
        v.update(&s);
        v
    }

    /// `secs` of sound at this level, as `monitor` sends it.
    fn sound(v: &mut View, secs: f32, db: f32, seed: &mut u32) {
        let mut rnd = || {
            *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (*seed >> 16) as f32 / 65_536.0
        };
        let amp = 3.0 * 10f32.powf(db / 20.0);
        for _ in 0..(secs * monitor::RATE_HZ as f32) as usize {
            let wave = (0..5).map(|_| [-amp * (0.5 + 0.5 * rnd()), amp * (0.5 + 0.5 * rnd())]).collect();
            v.hear(Heard::Sound { wave, db: db + rnd() - 0.5 });
        }
    }

    #[test]
    fn microphone_button_listens() {
        let mut v = calibrated();
        assert_eq!(click(&mut v, MIC.x + 5, MIC.y + 5), [Action::Listen(true)]);
        assert!(v.panel == Panel::Sound && v.heard().is_none());
        v.hear(Heard::Open("USB".into()));
        sound(&mut v, 5.0, -62.0, &mut 1);
        assert!((v.heard().unwrap() - 10.0).abs() < 0.5, "over the calibrated room");
        sound(&mut v, 200.0, -56.0, &mut 1);
        assert!(v.sound.wave.len() < WAVE.w as usize && v.sound.history.len() < HISTORY.w as usize);
        // It stays on while the user edits a curve, and goes off with the button.
        let curve_tab = v.panel_tabs()[0].2;
        click(&mut v, curve_tab.x + 5, curve_tab.y + 8);
        assert!(v.panel == Panel::Curve && v.heard().is_some());
        assert_eq!(click(&mut v, MIC.x + 5, MIC.y + 5), [Action::Listen(false)]);
        assert!(v.heard().is_none());
        // The Noise tab has a button for both.
        v.show_panel(Panel::Sound);
        assert_eq!(click(&mut v, TURN_ON.x + 5, TURN_ON.y + 5), [Action::Listen(true)]);
        assert_eq!(click(&mut v, TURN_OFF.x + 5, TURN_OFF.y + 5), [Action::Listen(false)]);
        v.hear(Heard::Failed("Unplugged.".into()));
        assert_eq!(v.status_line(), "Unplugged.");
    }

    #[test]
    fn compares_profiles_and_unsaved_changes() {
        let mut v = calibrated();
        let compare_tab = v.panel_tabs()[3].2;
        click(&mut v, compare_tab.x + 5, compare_tab.y + 8);
        let names = |v: &View| v.lines.iter().map(|l| l.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&v), ["Silent", "Balanced", "Gaming", "Max Cooling"]);
        let full = |v: &View, n: usize| v.lines[n].at.unwrap();
        assert!(full(&v, 0).db < full(&v, 3).db && full(&v, 0).cpu > full(&v, 3).cpu);
        // A louder fan in the chosen profile shows next to what is stored.
        select_row(&mut v, "ite/2");
        v.set_drive(&["ite/2".to_string()], Drive::Manual(100.0));
        v.input(Input::Move(0, 0));
        assert_eq!(names(&v), ["Silent", "Balanced", "as saved", "Gaming", "Max Cooling"]);
        assert!(full(&v, 1).db > full(&v, 2).db + 3.0 && full(&v, 1).cpu < full(&v, 2).cpu);
        // Less load is cooler, and a click on a line uses that profile.
        let gaming = full(&v, 0);
        click(&mut v, SCENES[0].2.x + 5, SCENES[0].2.y + 5);
        assert!(full(&v, 0).gpu < gaming.gpu - 5.0);
        let r = v.compare_row(0);
        assert!(matches!(click(&mut v, r.x + 50, r.y + 5).as_slice(), [Action::Apply(_), Action::Save(_)]));
        assert!(v.cfg.active == "Silent" && v.lines[0].active);
        // A fan that the BIOS drives cannot be predicted.
        v.set_drive(&["ite/0".to_string()], Drive::Firmware);
        v.input(Input::Move(0, 0));
        assert!(v.lines[0].at.is_none());
        let _ = v.draw();
    }

    #[test]
    fn every_tab_stop_can_be_reached_and_drawn() {
        let mut v = calibrated();
        for p in [Panel::Curve, Panel::Rig, Panel::Sound, Panel::Compare] {
            v.show_panel(p);
            v.compare_profiles();
            for f in v.stops() {
                v.focus = f;
                let _ = v.draw();
                key(&mut v, Key::Right);
                key(&mut v, Key::Left);
                assert!(v.focus == f && v.panel == p);
            }
        }
    }

    #[test]
    fn fans_turn_at_their_speed() {
        let mut v = view();
        for _ in 0..300 {
            v.spin(1.0 / 30.0);
        }
        let rpm = |k: &str| v.spins[k].0;
        assert!((rpm("ite/0") - 850.0).abs() < 1.0 && (rpm("ite/2") - 1136.0).abs() < 1.0);
        assert_eq!(v.spins["nvml0/0"], (0.0, 0.0), "a stopped fan stands still");
        let before = v.spins["ite/0"].1;
        v.spin(0.1);
        let turned = (v.spins["ite/0"].1 - before).rem_euclid(1.0);
        assert!((turned - 850.0 / 60.0 / SLOWER * 0.1).abs() < 1e-3);
        // Fast enough to see, too slow to seem to turn backwards: less than half a blade per frame.
        const { assert!(3300.0 / 60.0 / SLOWER * BLADES / 30.0 < 0.5) };
    }

    #[test]
    fn settings_are_stored_without_unsaved_edits() {
        let mut v = view();
        v.saved(v.cfg.clone());
        v.set_drive(&["ite/2".to_string()], Drive::Manual(60.0));
        let stored = v.stored.clone();
        assert_eq!(click(&mut v, COG.x + 5, COG.y + 5), [Action::Settings]);
        v.open_settings(Startup::default());
        assert_eq!(click(&mut v, COG.x + 5, COG.y + 5), []);
        assert!(v.dialog.is_none());
        v.open_settings(Startup::default());
        // Without the first option, its details do nothing.
        click(&mut v, SET_HIDDEN.x + 5, SET_HIDDEN.y + 5);
        click(&mut v, SET_TURN.x + 5, SET_TURN.y + 5);
        let acts = click(&mut v, SET_OK.x + 5, SET_OK.y + 5);
        assert_eq!(acts[1..], [Action::Save(Box::new(Config { still_fans: true, ..stored }))]);
        assert!(!v.turning() && v.cfg != v.stored);
        v.saved(Config { still_fans: true, ..v.stored.clone() });

        v.open_settings(Startup::default());
        click(&mut v, SET_BOOT.x + 5, SET_BOOT.y + 5);
        click(&mut v, SET_DELAY.x + 5, SET_DELAY.y + 5);
        key(&mut v, Key::Down);
        key(&mut v, Key::Enter);
        let on = Startup { on: true, hidden: true, delay: 30 };
        assert_eq!(click(&mut v, SET_OK.x + 5, SET_OK.y + 5), [Action::Startup(on)]);
        // Never on and left off: Windows is not touched.
        v.open_settings(Startup::default());
        assert_eq!(click(&mut v, SET_OK.x + 5, SET_OK.y + 5), []);
    }

    /// One picture of the animation, by tab. `cargo test --release frame_time -- --ignored --nocapture`.
    #[test]
    #[ignore = "measures"]
    fn frame_time() {
        let mut v = rig_view(linked());
        for panel in [Panel::Curve, Panel::Rig] {
            v.panel = panel;
            let mut best = [std::time::Duration::MAX; 2];
            for i in 0..1500 {
                let t = std::time::Instant::now();
                v.spin(0.033);
                let a = t.elapsed();
                std::hint::black_box(v.draw());
                let b = t.elapsed() - a;
                if i > 300 {
                    best = [best[0].min(a), best[1].min(b)];
                }
            }
            println!("{panel:?}: move {:?}, draw {:?}, {} pieces of air", best[0], best[1], v.air.lines().len());
        }
    }

    #[test]
    fn pictures_for_review() {
        let mut v = calibrated();
        v.show_panel(Panel::Sound);
        write_bmp("target/rpm-sound-off.bmp", &v.draw(), 2);
        v.switch_mic();
        v.hear(Heard::Open("Microphone (TONOR TC30 Audio Device)".into()));
        let seed = &mut 7;
        sound(&mut v, 20.0, -70.0, seed);
        v.running = "Max Cooling".into();
        for i in 0..20 {
            sound(&mut v, 0.5, -70.0 + 0.8 * i as f32, seed);
        }
        sound(&mut v, 30.0, -54.0, seed);
        v.running = "Balanced".into();
        for i in 0..20 {
            sound(&mut v, 0.4, -54.0 - 0.6 * i as f32, seed);
        }
        sound(&mut v, 10.0, -66.0, seed);
        write_bmp("target/rpm-sound.bmp", &v.draw(), 2);
        v.show_panel(Panel::Compare);
        v.compare_profiles();
        write_bmp("target/rpm-compare.bmp", &v.draw(), 2);
        select_row(&mut v, "ite/2");
        v.set_drive(&["ite/2".to_string()], Drive::Manual(60.0));
        v.input(Input::Move(0, 0));
        write_bmp("target/rpm-compare-edit.bmp", &v.draw(), 2);
        let mut v = View::new(Config::default(), None);
        v.update(&pc());
        v.show_panel(Panel::Compare);
        write_bmp("target/rpm-compare-empty.bmp", &v.draw(), 2);

        // My Rig: the dropdowns, then the popups, a menu, an unplaced fan, and the airflow.
        let mut v = rig_view(linked());
        v.choose_in_rig(None, None);
        write_bmp("target/rpm-rig-dropdowns.bmp", &v.draw(), 2);
        v.rig.clean = true;
        write_bmp("target/rpm-rig-clean.bmp", &v.draw(), 2);
        v.rig.clean = false;
        select_row(&mut v, "ite/1");
        write_bmp("target/rpm-rig-front-fan.bmp", &v.draw(), 2);
        let (x, y) = at_ctl(&v, Ctl::Plug(0));
        click(&mut v, x, y);
        write_bmp("target/rpm-rig-menu.bmp", &v.draw(), 2);
        v.menu = None;
        let mut r = linked();
        r.set_count(Side::Cooler, 2);
        let mut v = rig_view(r);
        select_row(&mut v, "ite/0");
        write_bmp("target/rpm-rig-cooler.bmp", &v.draw(), 2);
        let mut r = linked();
        r.link(Slot::new(Side::Card, 0), "nvml0/0");
        let mut v = rig_view(r);
        select_row(&mut v, "nvml0/0");
        write_bmp("target/rpm-rig-card.bmp", &v.draw(), 2);
        // The rear fan is in the list but in no slot.
        let mut r = Rig::default();
        r.link(Slot::new(Side::Front, 0), "ite/1");
        r.link(Slot::new(Side::Cooler, 0), "ite/0");
        let mut v = rig_view(r);
        select_row(&mut v, "ite/2");
        write_bmp("target/rpm-rig-unplaced.bmp", &v.draw(), 2);
        let mut r = linked();
        r.airflow = true;
        let mut v = rig_view(r);
        // Four seconds: the speeds glide up, and the air moves.
        for _ in 0..120 {
            v.spin(0.033);
        }
        write_bmp("target/rpm-rig-airflow.bmp", &v.draw(), 2);

        let mut v = view();
        select_row(&mut v, "ite/0");
        let _ = v.draw();
        write_bmp("target/rpm-main-curve.bmp", &v.draw(), 2);

        // Profile menu open.
        v.input(Input::Down(20, 30));
        v.input(Input::Up(20, 30));
        write_bmp("target/rpm-profile-menu.bmp", &v.draw(), 2);
        v.menu = None;

        // Fixed speed on the case fan, with the mode menu open.
        select_row(&mut v, "ite/1");
        v.set_mode(Choice::Fixed);
        v.focus = Focus::Mode;
        key(&mut v, Key::Enter);
        write_bmp("target/rpm-mode-menu.bmp", &v.draw(), 2);
        v.menu = None;
        v.focus = Focus::Slider;
        write_bmp("target/rpm-fixed-speed.bmp", &v.draw(), 2);

        // The GPU card in curve mode, and the BIOS explanation.
        select_row(&mut v, "nvml0/0");
        v.set_mode(Choice::Curve);
        v.focus = Focus::Curve;
        write_bmp("target/rpm-gpu-curve.bmp", &v.draw(), 2);

        // Dialogs.
        v.open_fan_dialog(false);
        write_bmp("target/rpm-fan-info.bmp", &v.draw(), 2);
        v.open_fan_dialog(true);
        write_bmp("target/rpm-fan-limits.bmp", &v.draw(), 2);
        v.cancel();
        v.open_profile_dialog(Some(1), v.cfg.profiles[1].clone());
        v.set_message_in_dialog("CPU ceiling must be 50-90 °C".into());
        write_bmp("target/rpm-profile-dialog.bmp", &v.draw(), 2);
        v.cancel();

        v.open_settings(Startup::default());
        write_bmp("target/rpm-settings-off.bmp", &v.draw(), 2);
        key(&mut v, Key::Space);
        write_bmp("target/rpm-settings.bmp", &v.draw(), 2);
        v.cancel();

        // Alert and idle states.
        let mut s = pc();
        s.status.alerts =
            vec!["Motherboard: no access to the fans".into(), "Bottom 1 stopped".into(), "Front is hot".into()];
        v.update(&s);
        v.focus = Focus::Fans;
        write_bmp("target/rpm-alert.bmp", &v.draw(), 2);
        let mut s = pc();
        s.idle = true;
        s.status.alerts.clear();
        v.update(&s);
        write_bmp("target/rpm-idle.bmp", &v.draw(), 2);

        // Calibration: the question, a run, the report and a failure.
        let mut v = view();
        click(&mut v, OPTIMIZE.x + 8, OPTIMIZE.y + 5);
        let built_in = Mic { raw: false, ..mic("Built-in microphone", true, None) };
        v.mics(vec![built_in, mic("USB audio device", false, None)]);
        write_bmp("target/rpm-cal-ask.bmp", &v.draw(), 2);
        click(&mut v, CAL_START.x + 5, CAL_START.y + 5);
        let run = Progress { step: 2, text: "Noise sweep".into(), done: 0.35, seconds_left: 690.0, level: Some(14.0) };
        v.update(&shared_with(Some(Calibration::Running(run))));
        write_bmp("target/rpm-cal-running.bmp", &v.draw(), 2);

        let mut v = view();
        let old = v.cfg.clone();
        let rows = vec![
            row("CPU Fan", Some(12.0), [3.0, 1.0]),
            row("Front", Some(6.0), [2.0, 0.0]),
            row("Rear", Some(3.5), [1.0, 0.0]),
            row("Bottom 1", None, [0.0, 0.0]),
            row("Bottom 2", None, [0.0, 0.0]),
            row("GPU", Some(9.0), [0.0, 4.0]),
        ];
        let notes = [
            "Hum at about 610 rpm on Front. Give it a lower minimum or leave it at a fixed speed.",
            "Rear and Bottom 1 beat slightly between 800 and 900 rpm.",
        ];
        v.update(&shared_with(Some(Calibration::Done(report_with(new_config(&old), rows, &notes)))));
        write_bmp("target/rpm-cal-done.bmp", &v.draw(), 2);

        let mut v = view();
        let reason = "The microphone clipped at 92 dB, so the noise readings cannot be trusted. Nothing was changed.";
        v.update(&shared_with(Some(Calibration::Failed(reason.into()))));
        write_bmp("target/rpm-cal-failed.bmp", &v.draw(), 2);
    }

    fn mic(name: &str, default: bool, refuse: Option<&str>) -> Mic {
        Mic { id: format!("id-{name}"), name: name.into(), default, raw: true, refuse: refuse.map(String::from) }
    }

    fn model() -> Model {
        let thermal = crate::model::Thermal {
            room: 25.0,
            c0: 1.0,
            c: vec![],
            a_cpu: 1.0,
            b_cpu: 1.0,
            w_gpu: 1.0,
            a_gpu: 1.0,
            b_gpu: 1.0,
            cpu_fan: 0,
            gpu_fan: 0,
        };
        Model { room_db: 30.0, heat: None, fans: vec![], thermal }
    }

    fn row(name: &str, noise: Option<f32>, cooling: [f32; 2]) -> crate::calibrate::Row {
        crate::calibrate::Row { id: name.into(), name: name.into(), noise, cooling }
    }

    fn report_with(config: Config, rows: Vec<crate::calibrate::Row>, notes: &[&str]) -> Arc<Report> {
        let notes = notes.iter().map(|s| s.to_string()).collect();
        Arc::new(Report { model: model(), config, rows, check: [[74.0, 66.0], [75.0, 67.0]], notes })
    }

    /// What a calibration would store: one ceiling changed, so it differs from `old`.
    fn new_config(old: &Config) -> Config {
        let mut c = old.clone();
        c.profiles[1].cpu_ceiling = 62.0;
        c
    }

    fn progress(step: u8, done: f32, seconds_left: f32) -> Progress {
        Progress { step, text: "Noise sweep".into(), done, seconds_left, level: Some(14.0) }
    }

    fn shared_with(c: Option<Calibration>) -> Shared {
        Shared { calibration: c, ..pc() }
    }

    /// A random calibration state: none, progress with odd numbers, a report or a failure.
    /// A rig with random cases, counts, and links, some to fans that do not exist.
    fn random_rig(next: &mut impl FnMut(u64) -> u64) -> Rig {
        const IDS: [&str; 6] = ["ite/0", "ite/1", "ite/2", "nvml0/0", "ghost", ""];
        let mut r = Rig::default();
        r.set_case(Case::ALL[next(3) as usize]);
        for side in Side::WALLS {
            r.set_count(side, next(4) as u8);
        }
        r.set_count(Side::Cooler, 1 + next(2) as u8);
        r.set_count(Side::Card, next(4) as u8);
        for _ in 0..next(12) {
            let side = [Side::Front, Side::Top, Side::Rear, Side::Bottom, Side::Cooler, Side::Card][next(6) as usize];
            let k = Slot::new(side, next(3) as u8);
            r.link(k, IDS[next(IDS.len() as u64) as usize]);
        }
        r
    }

    fn random_shared(next: &mut impl FnMut(u64) -> u64) -> Shared {
        let odd = [f32::NAN, f32::INFINITY, -1.0, 1e30, 0.5, 14.0];
        let c = match next(4) {
            0 => None,
            1 => {
                let text = "long name ".repeat(next(30) as usize);
                let (done, seconds_left) = (odd[next(6) as usize], odd[next(6) as usize]);
                let level = (next(2) == 0).then(|| odd[next(6) as usize]);
                Some(Calibration::Running(Progress { step: next(7) as u8, text, done, seconds_left, level }))
            }
            2 => {
                let notes: Vec<String> = (0..next(4)).map(|_| "word ".repeat(next(80) as usize)).collect();
                let rows = (0..next(8))
                    .map(|_| row("fan", Some(odd[next(6) as usize]), [odd[next(6) as usize], 2.0]))
                    .collect();
                let notes: Vec<&str> = notes.iter().map(String::as_str).collect();
                Some(Calibration::Done(report_with(Config::default(), rows, &notes)))
            }
            _ => Some(Calibration::Failed("clipped ".repeat(next(40) as usize))),
        };
        Shared { calibration: c, ..pc() }
    }

    fn random_mics(next: &mut impl FnMut(u64) -> u64) -> Vec<Mic> {
        (0..next(4))
            .map(|i| {
                let refuse = (next(3) == 0).then(|| "Virtual device".to_string());
                Mic {
                    id: format!("m{i}"),
                    name: "Microphone ".repeat(next(9) as usize),
                    default: next(2) == 0,
                    raw: next(2) == 0,
                    refuse,
                }
            })
            .collect()
    }

    /// Clicks Calibrate, answers with one microphone and clicks Start. Returns the actions of Start.
    fn ask_and_start(v: &mut View) -> Vec<Action> {
        click(v, OPTIMIZE.x + 8, OPTIMIZE.y + 5);
        v.mics(vec![mic("Desk", true, None)]);
        click(v, CAL_START.x + 5, CAL_START.y + 5)
    }

    #[test]
    fn optimize_asks_and_starts_by_mouse() {
        let mut v = view();
        assert_eq!(click(&mut v, OPTIMIZE.x + 8, OPTIMIZE.y + 5), vec![Action::ListMics]);
        v.mics(vec![
            mic("Desk", false, None),
            mic("Headset", true, None),
            mic("Virtual", false, Some("Virtual device")),
        ]);
        let Cal::Ask { mics, pick, reason } = v.cal.clone() else { panic!("{:?}", v.cal) };
        assert_eq!(mics.len(), 2, "the refused microphone is left out");
        assert_eq!(mics[pick.unwrap()].name, "Headset", "the default is preselected");
        assert!(reason.is_none());
        assert_eq!(click(&mut v, CAL_START.x + 5, CAL_START.y + 5), vec![Action::Calibrate(Some("id-Headset".into()))]);
        assert!(matches!(v.cal, Cal::Starting { ticks: 0 }));
        let _ = v.draw();
    }

    #[test]
    fn optimize_by_keyboard() {
        let mut v = view();
        v.focus = Focus::Optimize;
        assert_eq!(key(&mut v, Key::Enter), vec![Action::ListMics]);
        v.mics(vec![mic("Desk", true, None)]);
        assert_eq!(v.focus, Focus::CalStart, "Start is the default button");
        assert!(key(&mut v, Key::Enter).is_empty(), "the key that opened the question starts nothing");
        v.update(&pc());
        assert_eq!(key(&mut v, Key::Tab), vec![]);
        assert_eq!(v.focus, Focus::CalMic);
        key(&mut v, Key::Tab);
        assert_eq!(v.focus, Focus::CalCancel);
        assert_eq!(key(&mut v, Key::Enter), vec![], "Cancel only goes back");
        assert!(!v.cal_active());
        assert_eq!(v.focus, Focus::Optimize);
        // Again, and start with Enter on the default button.
        v.focus = Focus::Optimize;
        key(&mut v, Key::Enter);
        v.mics(vec![mic("Desk", true, None)]);
        v.update(&pc());
        assert_eq!(key(&mut v, Key::Enter), vec![Action::Calibrate(Some("id-Desk".into()))]);
    }

    #[test]
    fn start_waits_then_runs_then_stops() {
        let mut v = view();
        ask_and_start(&mut v);
        for _ in 0..9 {
            v.update(&pc());
            assert!(matches!(v.cal, Cal::Starting { .. }), "still waiting");
        }
        v.update(&pc());
        assert!(!v.cal_active(), "gives up after ten updates");
        assert_eq!(v.message.as_deref(), Some("Optimize did not start."));

        ask_and_start(&mut v);
        v.update(&pc());
        v.update(&pc());
        v.update(&shared_with(Some(Calibration::Running(progress(2, 0.4, 700.0)))));
        assert!(matches!(v.cal, Cal::Running { stopping: false, .. }));
        assert_eq!(v.focus, Focus::CalStop);
        let _ = v.draw();
        // Progress goes on; Escape stops once, then the button is disabled.
        v.update(&shared_with(Some(Calibration::Running(progress(2, 0.5, 30.0)))));
        assert_eq!(key(&mut v, Key::Escape), vec![Action::StopCalibration]);
        assert!(click(&mut v, CAL_STOP.x + 5, CAL_STOP.y + 5).is_empty());
        assert!(key(&mut v, Key::Escape).is_empty());
        assert!(matches!(v.cal, Cal::Running { stopping: true, .. }));
        let _ = v.draw();
        // The end of the run comes as no result: back to the main window.
        v.update(&pc());
        assert!(!v.cal_active());
    }

    #[test]
    fn stop_by_mouse() {
        let mut v = view();
        ask_and_start(&mut v);
        v.update(&shared_with(Some(Calibration::Running(progress(1, 0.1, 800.0)))));
        assert_eq!(click(&mut v, CAL_STOP.x + 5, CAL_STOP.y + 5), vec![Action::StopCalibration]);
    }

    #[test]
    fn reopened_window_shows_the_running_calibration() {
        let mut v = view();
        v.update(&shared_with(Some(Calibration::Running(progress(3, 0.2, 500.0)))));
        assert!(matches!(v.cal, Cal::Running { .. }));
        assert_eq!(v.focus, Focus::CalStop);
    }

    #[test]
    fn microphone_popup_and_filtered_hint() {
        let mut v = view();
        click(&mut v, OPTIMIZE.x + 8, OPTIMIZE.y + 5);
        let raw_off = Mic { raw: false, ..mic("Desk", true, None) };
        v.mics(vec![raw_off, mic("Headset", false, None)]);
        let Cal::Ask { mics, pick, reason } = v.cal.clone() else { panic!() };
        assert_eq!(ask_hint(&mics, pick, reason.as_deref()).as_deref(), Some("Windows may filter this microphone."));
        // Open the popup with the mouse, pick the headset.
        click(&mut v, CAL_MIC.x + 5, CAL_MIC.y + 5);
        let menu = v.menu.clone().unwrap();
        let k = menu.items.iter().position(|i| i.0 == "Headset").unwrap();
        click(&mut v, menu.rect.x + 10, menu.rect.y + 1 + 18 * k as i32 + 9);
        assert!(v.menu.is_none());
        assert!(matches!(v.cal, Cal::Ask { pick: Some(1), .. }));
        assert_eq!(click(&mut v, CAL_START.x + 5, CAL_START.y + 5), vec![Action::Calibrate(Some("id-Headset".into()))]);
    }

    #[test]
    fn refused_and_missing_microphones() {
        let mut v = view();
        click(&mut v, OPTIMIZE.x + 8, OPTIMIZE.y + 5);
        let bt = mic("Bluetooth", true, Some("Bluetooth headsets are not used."));
        v.mics(vec![bt, mic("Virtual Cable", false, Some("Virtual device"))]);
        let Cal::Ask { mics, pick, reason } = v.cal.clone() else { panic!() };
        assert!(mics.is_empty());
        assert_eq!(pick, None);
        assert_eq!(ask_hint(&mics, pick, reason.as_deref()).as_deref(), Some("Bluetooth headsets are not used."));
        // Without a microphone the calibration still runs, without sound.
        assert_eq!(click(&mut v, CAL_START.x + 5, CAL_START.y + 5), vec![Action::Calibrate(None)]);
    }

    #[test]
    fn unsaved_changes_block_calibrate() {
        let mut v = view();
        select_row(&mut v, "ite/0");
        v.focus = Focus::Curve;
        key(&mut v, Key::Up);
        assert!(v.dirty());
        assert!(click(&mut v, OPTIMIZE.x + 8, OPTIMIZE.y + 5).is_empty());
        assert_eq!(v.message.as_deref(), Some("Save or revert your changes first."));
        assert!(!v.cal_active());
    }

    #[test]
    fn report_compare_twice_then_use() {
        let mut v = view();
        let old = v.cfg.clone();
        let new = new_config(&old);
        let rows = vec![row("CPU Fan", Some(12.0), [3.0, 1.0]), row("Rear", None, [0.0, 0.0])];
        let r = report_with(new.clone(), rows, &["Hum at 610 rpm."]);
        let shown = Some(Calibration::Done(r.clone()));
        let acts = v.update(&shared_with(shown.clone()));
        assert_eq!(acts, vec![Action::Apply(Box::new(new.clone()))], "the new settings apply once, when it opens");
        assert_eq!(v.cfg, new);
        assert!(v.update(&shared_with(shown.clone())).is_empty());
        // Compare starts with "Hear old", then back to the new settings.
        assert_eq!(click(&mut v, CAL_COMPARE.x + 5, CAL_COMPARE.y + 5), vec![Action::Apply(Box::new(old.clone()))]);
        assert!(matches!(v.cal, Cal::Done { hear_old: true, .. }));
        assert_eq!(click(&mut v, CAL_COMPARE.x + 5, CAL_COMPARE.y + 5), vec![Action::Apply(Box::new(new.clone()))]);
        assert!(matches!(v.cal, Cal::Done { hear_old: false, .. }));
        assert_eq!(click(&mut v, CAL_USE.x + 5, CAL_USE.y + 5), vec![Action::Use(r)]);
        assert_eq!(v.cfg, new);
        assert!(!v.cal_active());
    }

    #[test]
    fn report_by_keyboard() {
        let mut v = view();
        let old = v.cfg.clone();
        let r = report_with(new_config(&old), vec![], &["One note."]);
        v.update(&shared_with(Some(Calibration::Done(r.clone()))));
        v.update(&shared_with(Some(Calibration::Done(r.clone()))));
        assert_eq!(v.focus, Focus::CalUse, "Use is the default");
        key(&mut v, Key::Tab);
        assert_eq!(v.focus, Focus::CalDiscard, "Tab wraps around");
        key(&mut v, Key::Tab);
        assert_eq!(key(&mut v, Key::Space), vec![Action::Apply(Box::new(old))]);
        assert_eq!(key(&mut v, Key::Enter), vec![Action::Apply(Box::new(r.config.clone()))]);
        key(&mut v, Key::Tab);
        assert_eq!(key(&mut v, Key::Enter), vec![Action::Use(r)]);
    }

    #[test]
    fn discard_gives_the_old_config_back() {
        let mut v = view();
        let old = v.cfg.clone();
        let old_model = v.model.clone();
        let r = report_with(new_config(&old), vec![], &[]);
        v.update(&shared_with(Some(Calibration::Done(r.clone()))));
        v.update(&shared_with(Some(Calibration::Done(r.clone()))));
        assert!(key(&mut v, Key::Escape).is_empty(), "one key must not throw the report away");
        let acts = click(&mut v, CAL_DISCARD.x + 5, CAL_DISCARD.y + 5);
        assert_eq!(acts, vec![Action::Apply(Box::new(old.clone())), Action::DismissCalibration]);
        assert_eq!(v.cfg, old);
        assert_eq!(v.model, old_model);
        assert!(!v.cal_active());
        // Shared still has the result: it must not come back. Once Shared has none, a new one shows.
        assert!(v.update(&shared_with(Some(Calibration::Done(r.clone())))).is_empty());
        assert!(!v.cal_active());
        v.update(&pc());
        v.update(&shared_with(Some(Calibration::Done(r))));
        assert!(v.cal_active());
    }

    #[test]
    fn failed_ok_by_keyboard_and_mouse() {
        let mut v = view();
        let failed = shared_with(Some(Calibration::Failed("The microphone clipped.".into())));
        v.update(&failed);
        assert!(matches!(v.cal, Cal::Failed(_)));
        assert!(key(&mut v, Key::Enter).is_empty(), "ignored right after the change");
        v.update(&pc());
        assert_eq!(key(&mut v, Key::Enter), vec![Action::DismissCalibration]);
        assert!(!v.cal_active());
        v.update(&pc());
        v.update(&failed);
        assert_eq!(click(&mut v, CAL_OK.x + 5, CAL_OK.y + 5), vec![Action::DismissCalibration]);
        assert!(!v.cal_active());
    }

    #[test]
    fn long_text_and_nan_stay_inside() {
        let long = "x".repeat(400);
        let words = "word ".repeat(300);
        let notes = [long.as_str(), words.as_str(), "é°… ×"];
        let rows: Vec<_> = (0..9).map(|i| row(&long, Some(f32::NAN), [f32::NAN, i as f32 * 1e30])).collect();
        let r = report_with(Config::default(), rows, &notes);
        let mut v = view();
        v.update(&shared_with(Some(Calibration::Done(r.clone()))));
        let _ = v.draw();
        for _ in 0..5 {
            v.update(&shared_with(Some(Calibration::Done(r.clone()))));
            v.focus = Focus::CalMore;
            key(&mut v, Key::Space);
            let _ = v.draw();
        }
        let nan =
            Progress { step: 9, text: long.clone(), done: f32::NAN, seconds_left: f32::NAN, level: Some(f32::NAN) };
        let mut v = view();
        v.update(&shared_with(Some(Calibration::Running(nan))));
        let _ = v.draw();
        let mut v = view();
        v.update(&shared_with(Some(Calibration::Failed(words.clone()))));
        let _ = v.draw();
        let mut v = view();
        click(&mut v, OPTIMIZE.x + 8, OPTIMIZE.y + 5);
        v.mics(vec![mic(&long, true, None)]);
        click(&mut v, CAL_MIC.x + 5, CAL_MIC.y + 5);
        let _ = v.draw();
    }

    #[test]
    fn wrap_keeps_lines_inside_their_width() {
        for line in wrap(&"Long words and short ones, ".repeat(40), CAL_WIDTH) {
            assert!(text_width(&line) <= CAL_WIDTH, "{line:?}");
        }
        for line in wrap(&"x".repeat(300), 100) {
            assert!(text_width(&line) <= 100, "{line:?}");
        }
        assert_eq!(wrap("", 100), vec![String::new()]);
    }

    fn ink_in(c: &Canvas, r: Rect) -> usize {
        (r.y..r.y + r.h)
            .flat_map(|y| (r.x..r.x + r.w).map(move |x| (x, y)))
            .filter(|&(x, y)| c.px[(y * c.w + x) as usize] == 1)
            .count()
    }

    #[test]
    fn list_selects_by_mouse_and_keys() {
        let mut v = view();
        v.show_panel(Panel::Rig);
        // Two columns of three, filled column by column: the fourth fan is the top of the right column.
        let fourth = v.list_row(3);
        click(&mut v, fourth.x + 20, fourth.y + 5);
        assert_eq!(v.sel.as_deref(), Some("nvml0/0"));
        // Left and Right move one column, Up and Down one row of the list.
        key(&mut v, Key::Left);
        assert_eq!(v.sel.as_deref(), Some("ite/0"));
        key(&mut v, Key::Right);
        assert_eq!(v.sel.as_deref(), Some("nvml0/0"));
        key(&mut v, Key::Up);
        assert_eq!(v.sel.as_deref(), Some("ite/2"));
        let _ = v.draw();
    }

    #[test]
    fn long_lists_scroll() {
        // Eight fans: more than the six rows on screen.
        let mut s = pc();
        s.status.snapshot.fans = (0..8)
            .map(|i| fan(&format!("ite/{i}"), &format!("Fan {i}"), Some(500.0 + i as f32), Mode::Software, Some(10.0)))
            .collect();
        for panel in [Panel::Curve, Panel::Rig] {
            let mut v = view();
            v.show_panel(panel);
            v.update(&s);
            assert_eq!(v.rows.len(), 8);
            select_row(&mut v, "ite/0");
            v.focus = Focus::Fans;
            for _ in 0..7 {
                key(&mut v, Key::Down);
            }
            assert_eq!(v.sel.as_deref(), Some("ite/7"), "{panel:?}");
            assert_eq!(v.top, 2, "{panel:?}: the last fan is the bottom row");
            let _ = v.draw();
        }
    }

    #[test]
    fn footer_shows_the_version() {
        let v = view();
        let c = v.draw();
        let version = version();
        let w = text_width(&version);
        assert!(ink_in(&c, Rect::new(WIDTH - 10 - w, STATUS.y, w, 16)) > 0, "{version} at the right of the footer");
        assert!(ink_in(&c, Rect::new(0, FOOT_LINE + 1, WIDTH, HEIGHT - FOOT_LINE - 1)) > 0, "the footer is drawn");
    }

    #[test]
    fn widest_texts_fit() {
        // The widest case: a level of +10 dB and three-digit temperatures.
        let level_end = LEVEL.x + text_width("+10 dB");
        let temps_start = TEMPS.x + TEMPS.w - text_width("CPU 100° GPU 100°");
        assert!(level_end < temps_start, "level ends at {level_end}, temperatures start at {temps_start}");
        const { assert!(TEMPS.x + TEMPS.w <= COG.x - 2) };
        // The columns of the fan list, as in `draw_list`.
        for (text, w) in [("System Fan 4", 96), ("8888 rpm", 76), ("BIOS", 38), ("100%", 38)] {
            assert!(text_width(text) <= w, "{text} needs {}", text_width(text));
        }
    }

    #[test]
    fn save_and_revert_work_on_every_tab() {
        for (panel, mic) in [(Panel::Curve, false), (Panel::Rig, false), (Panel::Sound, true), (Panel::Compare, false)]
        {
            let mut v = view();
            v.show_panel(panel);
            if mic {
                v.switch_mic();
            }
            let save = SAVE;
            assert!(click(&mut v, save.x + 5, save.y + 5).is_empty(), "{panel:?}: nothing to save, Save is off");
            v.set_drive(&["ite/2".to_string()], Drive::Manual(60.0));
            let acts = click(&mut v, save.x + 5, save.y + 5);
            assert!(matches!(acts.as_slice(), [Action::Save(_)]), "{panel:?}: {acts:?}");
            v.saved(config_of(&acts).unwrap());
            assert!(!v.dirty());
            v.set_drive(&["ite/2".to_string()], Drive::Manual(70.0));
            let stored = v.stored.clone();
            let revert = REVERT;
            let acts = click(&mut v, revert.x + 5, revert.y + 5);
            assert!(matches!(acts.as_slice(), [Action::Apply(_)]), "{panel:?}: {acts:?}");
            assert_eq!(v.cfg, stored, "{panel:?}: back to the stored settings");
        }
    }

    #[test]
    fn optimize_is_off_while_its_panel_is_up() {
        let mut v = view();
        assert_eq!(click(&mut v, OPTIMIZE.x + 5, OPTIMIZE.y + 5), vec![Action::ListMics]);
        v.mics(vec![mic("Desk", true, None)]);
        assert_eq!(click(&mut v, OPTIMIZE.x + 5, OPTIMIZE.y + 5), vec![], "the panel shows, so Optimize does nothing");
        assert!(matches!(v.cal, Cal::Ask { .. }));
    }

    #[test]
    fn settings_calibrate_closes_without_storing() {
        let mut v = view();
        v.saved(v.cfg.clone());
        v.open_settings(Startup::default());
        click(&mut v, SET_BOOT.x + 5, SET_BOOT.y + 5);
        let acts = click(&mut v, SET_CALIBRATE.x + 5, SET_CALIBRATE.y + 5);
        assert_eq!(acts, []);
        assert!(v.dialog.is_none());
        assert!(v.setup.is_some() && v.cal_active());
        assert!(!v.dirty());
        // Also from the keyboard.
        v.end_setup();
        v.open_settings(Startup::default());
        v.focus = Focus::Setup;
        // The guard drops keys until the app has answered once.
        v.update(&pc());
        assert_eq!(key(&mut v, Key::Enter), []);
        assert!(v.setup.is_some());
    }

    #[test]
    fn no_two_controls_overlap_on_any_tab() {
        let kinds = [
            Drive::Firmware,
            Drive::Manual(50.0),
            Drive::Same { fan: "ite/1".into(), offset: 0.0 },
            Drive::Curve { cpu: CPU_CURVE.to_vec(), gpu: vec![] },
        ];
        // Each tab, with a mic on too. Every kind of drive for the selected fan.
        for (panel, mic) in [
            (Panel::Curve, false),
            (Panel::Rig, false),
            (Panel::Sound, false),
            (Panel::Sound, true),
            (Panel::Compare, false),
        ] {
            for drive in &kinds {
                let mut v = calibrated();
                v.show_panel(panel);
                if mic {
                    v.switch_mic();
                }
                select_row(&mut v, "ite/0");
                v.set_drive(&["ite/0".to_string()], drive.clone());
                v.compare_profiles();
                let controls = v.controls();
                for (i, (a, ra)) in controls.iter().enumerate() {
                    assert!(
                        ra.x >= 0 && ra.x + ra.w <= WIDTH && ra.y >= 0 && ra.y + ra.h <= CONTENT_END,
                        "{a:?} {ra:?}"
                    );
                    for (b, rb) in &controls[i + 1..] {
                        let overlap =
                            ra.x < rb.x + rb.w && rb.x < ra.x + ra.w && ra.y < rb.y + rb.h && rb.y < ra.y + ra.h;
                        assert!(!overlap, "{panel:?} {drive:?}: {a:?} {ra:?} overlaps {b:?} {rb:?}");
                    }
                }
                let _ = v.draw();
            }
        }
    }

    // ----- My Rig ------------------------------------------------------------------------------

    use crate::rig::{COOLER_SIZES, Case, SIZES, Side};

    /// Front 1 and 2 are on the case fans of `pc`, the rear on Rear, the cooler on the CPU fan. The card is `nvml0/0`.
    fn linked() -> Rig {
        let mut r = Rig::default();
        r.link(Slot::new(Side::Front, 0), "ite/1");
        r.link(Slot::new(Side::Front, 1), "ite/1");
        r.link(Slot::new(Side::Rear, 0), "ite/2");
        r.link(Slot::new(Side::Cooler, 0), "ite/0");
        r
    }

    /// The window on My Rig, with the fans of `pc` and the rig `r`.
    fn rig_view(r: Rig) -> View {
        let mut v = view();
        v.set_rig(r);
        v.show_panel(Panel::Rig);
        v
    }

    /// Where a slot's fan is on screen, after a draw.
    fn at_slot(v: &View, k: Slot) -> (i32, i32) {
        let _ = v.draw();
        let p = v.places().into_iter().find(|p| p.slot == k).unwrap();
        v.pc.borrow().on_screen(p.pos)
    }

    /// The middle of a control of My Rig.
    fn at_ctl(v: &View, ctl: Ctl) -> (i32, i32) {
        let r = v.rig_controls().into_iter().find(|c| c.0 == ctl).unwrap_or_else(|| panic!("no {ctl:?}")).1;
        (r.x + r.w / 2, r.y + r.h / 2)
    }

    /// Opens the menu of a control with a click, picks item `i` with Enter.
    fn menu_pick(v: &mut View, ctl: Ctl, i: usize) -> Vec<Action> {
        let (x, y) = at_ctl(v, ctl);
        click(v, x, y);
        v.menu.as_mut().expect("a menu").hot = i;
        key(v, Key::Enter)
    }

    fn saved_rig(actions: &[Action]) -> Option<Rig> {
        actions.iter().rev().find_map(|a| match a {
            Action::SaveRig(r) => Some((**r).clone()),
            _ => None,
        })
    }

    #[test]
    fn click_on_a_fan_selects_its_slot_and_row() {
        let mut v = rig_view(linked());
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        click(&mut v, x, y);
        assert_eq!(v.slot, Some(Slot::new(Side::Front, 0)));
        assert_eq!(v.sel.as_deref(), Some("ite/1"));
        assert!(v.rig_controls().iter().any(|c| c.0 == Ctl::Remove));
    }

    #[test]
    fn click_on_a_row_selects_its_slot() {
        let mut v = rig_view(linked());
        let j = row_of(&v, "ite/2") - v.top;
        let r = v.list_row(j);
        click(&mut v, r.x + 20, r.y + 5);
        assert_eq!(v.slot, Some(Slot::new(Side::Rear, 0)));
        // Unplaced: no slot, and the status says so.
        select_row(&mut v, "nvml0/0");
        assert_eq!(v.slot, Some(Slot::new(Side::Card, 0)));
        let mut w = rig_view(Rig::default());
        select_row(&mut w, "ite/1");
        assert_eq!(w.slot, None);
        assert!(w.status_line().starts_with("Not placed yet."));
    }

    #[test]
    fn a_splitter_lights_all_its_slots() {
        let mut v = rig_view(linked());
        select_row(&mut v, "ite/1");
        let places = v.places();
        let lit = v.lit(&places);
        let at = |k: Slot| lit[places.iter().position(|p| p.slot == k).unwrap()];
        assert!(at(Slot::new(Side::Front, 0)) && at(Slot::new(Side::Front, 1)));
        assert!(!at(Slot::new(Side::Rear, 0)) && !at(Slot::new(Side::Cooler, 0)));
    }

    #[test]
    fn plus_adds_to_exactly_that_slot_and_links_the_unplaced_row() {
        let mut v = rig_view(Rig::default());
        select_row(&mut v, "ite/1");
        let before = v.rig.clone();
        let (x, y) = at_slot(&v, Slot::new(Side::Bottom, 0));
        let acts = click(&mut v, x, y);
        assert_eq!(v.rig.slots.get(&Slot::new(Side::Bottom, 0)).map(|f| f.fan.as_str()), Some("ite/1"));
        assert_eq!(v.slot, Some(Slot::new(Side::Bottom, 0)));
        assert_eq!(v.rig.count(Side::Front), before.count(Side::Front));
        assert!(saved_rig(&acts).is_some());
        // A row that is placed already does not go in again: the + takes no fan.
        let mut w = rig_view(linked());
        select_row(&mut w, "ite/1");
        let (x, y) = at_slot(&w, Slot::new(Side::Bottom, 0));
        click(&mut w, x, y);
        assert_eq!(w.rig.slots.get(&Slot::new(Side::Bottom, 0)).map(|f| f.fan.as_str()), Some(""));
    }

    #[test]
    fn remove_leaves_the_others_where_they_are() {
        let mut v = rig_view(linked());
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        click(&mut v, x, y);
        let (x, y) = at_ctl(&v, Ctl::Remove);
        let acts = click(&mut v, x, y);
        assert!(!v.rig.slots.contains_key(&Slot::new(Side::Front, 0)));
        assert_eq!(v.rig.slots.get(&Slot::new(Side::Front, 1)).map(|f| f.fan.as_str()), Some("ite/1"));
        assert!(v.rig.slots.contains_key(&Slot::new(Side::Rear, 0)));
        assert!(saved_rig(&acts).is_some());
    }

    #[test]
    fn cooler_and_card_select_their_group_and_have_no_remove() {
        let mut v = rig_view(linked());
        let (x, y) = at_slot(&v, Slot::new(Side::Cooler, 0));
        click(&mut v, x, y);
        assert_eq!(v.slot, Some(Slot::new(Side::Cooler, 0)));
        assert_eq!(v.sel.as_deref(), Some("ite/0"));
        assert!(!v.rig_controls().iter().any(|c| c.0 == Ctl::Remove));
        let (x, y) = at_slot(&v, Slot::new(Side::Card, 0));
        click(&mut v, x, y);
        assert_eq!(v.slot, Some(Slot::new(Side::Card, 0)));
        assert_eq!(v.sel.as_deref(), Some("nvml0/0"));
        assert!(!v.rig_controls().iter().any(|c| c.0 == Ctl::Remove));
        // Every fan of the card is lit.
        let places = v.places();
        let lit = v.lit(&places);
        for (p, on) in places.iter().zip(&lit) {
            if p.slot.side == Side::Card {
                assert!(on, "{:?}", p.slot);
            }
        }
    }

    #[test]
    fn every_popup_menu_changes_the_rig_and_stores_it_at_once() {
        let mut v = rig_view(linked());
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        click(&mut v, x, y);
        // Size: 140 mm.
        let acts = menu_pick(&mut v, Ctl::Size, 3);
        assert_eq!(v.rig.slots[&Slot::new(Side::Front, 0)].size, 140);
        assert_eq!(saved_rig(&acts).map(|r| r.slots[&Slot::new(Side::Front, 0)].size), Some(140));
        // Blows: out.
        let acts = menu_pick(&mut v, Ctl::Blows, 1);
        assert!(v.rig.slots[&Slot::new(Side::Front, 0)].out && saved_rig(&acts).is_some());
        // Plug: None, the last item.
        let acts = menu_pick(&mut v, Ctl::Plug(0), 3);
        assert_eq!(v.rig.slots[&Slot::new(Side::Front, 0)].fan, "");
        assert!(saved_rig(&acts).is_some());
        // Cooler: two fans, and the second plug.
        let (x, y) = at_slot(&v, Slot::new(Side::Cooler, 0));
        click(&mut v, x, y);
        let acts = menu_pick(&mut v, Ctl::Count, 1);
        assert_eq!(v.rig.cooler.fans, 2);
        assert!(saved_rig(&acts).is_some());
        let acts = menu_pick(&mut v, Ctl::Plug(1), 2);
        assert_eq!(v.rig.cooler.plugs[1], "ite/2");
        assert!(saved_rig(&acts).is_some());
        let acts = menu_pick(&mut v, Ctl::Size, 2);
        assert_eq!(v.rig.cooler.size, COOLER_SIZES[2]);
        assert!(saved_rig(&acts).is_some());
        // Card: one fan.
        let (x, y) = at_slot(&v, Slot::new(Side::Card, 0));
        click(&mut v, x, y);
        let acts = menu_pick(&mut v, Ctl::Count, 0);
        assert_eq!(v.rig.card_fans, 1);
        assert!(saved_rig(&acts).is_some());
        // Dropdowns, with no slot selected: the case, and a wall.
        v.slot = None;
        let acts = menu_pick(&mut v, Ctl::Case, 0);
        assert_eq!(v.rig.case, Case::Itx);
        assert!(saved_rig(&acts).is_some());
        let acts = menu_pick(&mut v, Ctl::Wall(Side::Front), 1);
        assert_eq!(v.rig.count(Side::Front), 1);
        assert!(saved_rig(&acts).is_some());
        // Nothing of this is a change to the settings.
        assert!(!v.dirty());
    }

    #[test]
    fn a_menu_picks_with_the_mouse_too() {
        let mut v = rig_view(linked());
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        click(&mut v, x, y);
        let (x, y) = at_ctl(&v, Ctl::Size);
        click(&mut v, x, y);
        let m = v.menu.as_ref().unwrap().rect;
        // The fourth row: 140 mm.
        let acts = click(&mut v, m.x + 20, m.y + 1 + 18 * 3 + 5);
        assert_eq!(v.rig.slots[&Slot::new(Side::Front, 0)].size, SIZES[3]);
        assert!(saved_rig(&acts).is_some());
    }

    #[test]
    fn a_rename_keeps_an_unsaved_curve_edit_unsaved_and_stores_the_name() {
        let mut v = rig_view(linked());
        v.set_drive(&["ite/0".to_string()], Drive::Manual(60.0));
        assert!(v.dirty());
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        click(&mut v, x, y);
        let (x, y) = at_ctl(&v, Ctl::Name);
        click(&mut v, x, y);
        for _ in 0..12 {
            key(&mut v, Key::Backspace);
        }
        for c in "Hall".chars() {
            v.input(Input::Char(c));
        }
        let acts = key(&mut v, Key::Enter);
        let c = config_of(&acts).expect("a save");
        let name = |c: &Config| c.fans.iter().find(|f| f.id == "ite/1").unwrap().name.clone();
        assert_eq!(name(&v.cfg), "Hall");
        assert_eq!(name(&c), "Hall");
        assert_eq!(c.profiles, v.stored.profiles, "the curve edit is not saved");
        assert!(v.dirty(), "the curve edit is still unsaved");
        // Escape gives the name back, and an empty name is not stored.
        let (x, y) = at_ctl(&v, Ctl::Name);
        click(&mut v, x, y);
        key(&mut v, Key::Backspace);
        key(&mut v, Key::Escape);
        assert_eq!(name(&v.cfg), "Hall");
        assert!(v.name_edit.is_none());
    }

    #[test]
    fn a_rig_change_is_never_dirty() {
        let mut v = rig_view(linked());
        assert!(!v.dirty());
        let (x, y) = at_slot(&v, Slot::new(Side::Rear, 0));
        click(&mut v, x, y);
        let acts = menu_pick(&mut v, Ctl::Blows, 1);
        assert!(saved_rig(&acts).is_some());
        assert!(acts.iter().all(|a| matches!(a, Action::SaveRig(_))), "{acts:?}");
        assert!(!v.dirty());
    }

    #[test]
    fn a_drag_turns_and_never_clicks() {
        let mut v = rig_view(linked());
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        click(&mut v, x, y);
        assert_eq!(v.slot, Some(Slot::new(Side::Front, 0)));
        let before = v.pc.borrow().angles();
        // Press on the fan, move 20 px, release: the PC turns and the selection stays.
        v.input(Input::Down(x, y));
        v.input(Input::Move(x + 20, y + 5));
        let acts = v.input(Input::Up(x + 20, y + 5));
        let after = v.pc.borrow().angles();
        assert!((after.0 - before.0 - 0.18).abs() < 0.01, "{before:?} {after:?}");
        assert!(after.1 > before.1);
        assert_eq!(v.slot, Some(Slot::new(Side::Front, 0)));
        assert!(acts.is_empty());
        // A press that stays still is a click on empty stage: the slot goes.
        let _ = v.draw();
        click(&mut v, 150, 440);
        assert_eq!(v.slot, None);
    }

    #[test]
    fn a_press_in_the_popup_stays_in_the_popup() {
        let mut v = rig_view(linked());
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        click(&mut v, x, y);
        let w = v.popup_rect(&v.slot_place().unwrap());
        let angles = v.pc.borrow().angles();
        let acts = click(&mut v, w.x + w.w - 3, w.y + w.h - 3);
        assert_eq!(v.slot, Some(Slot::new(Side::Front, 0)));
        assert_eq!(v.pc.borrow().angles(), angles);
        assert!(acts.is_empty() && v.drag.is_none());
    }

    #[test]
    fn every_control_of_my_rig_can_be_reached_by_the_keyboard() {
        for slot in
            [None, Some(Slot::new(Side::Front, 0)), Some(Slot::new(Side::Cooler, 0)), Some(Slot::new(Side::Card, 0))]
        {
            let mut v = rig_view(linked());
            v.slot = slot;
            let want: Vec<Focus> = v.rig_controls().into_iter().map(|c| Focus::Rig(c.0)).collect();
            let mut seen = Vec::new();
            v.focus = Focus::Panel(Panel::Rig);
            for _ in 0..80 {
                key(&mut v, Key::Tab);
                seen.push(v.focus);
            }
            for f in &want {
                assert!(seen.contains(f), "{f:?} not reached from {slot:?}");
            }
            // Enter on each control opens its menu, or does what it says, and Escape closes it.
            for f in want {
                v.focus = f;
                key(&mut v, Key::Enter);
                key(&mut v, Key::Escape);
            }
        }
        // The stage turns with the arrow keys.
        let mut v = rig_view(linked());
        v.focus = Focus::Rig(Ctl::Stage);
        let before = v.pc.borrow().angles();
        key(&mut v, Key::Left);
        key(&mut v, Key::Down);
        let after = v.pc.borrow().angles();
        assert!(after.0 < before.0 && after.1 > before.1);
        // Find it and Limits by keyboard, and Name typed and stored.
        let mut v = rig_view(linked());
        v.slot = Some(Slot::new(Side::Front, 0));
        v.focus = Focus::Rig(Ctl::Find);
        assert_eq!(key(&mut v, Key::Enter), vec![Action::Spin("ite/1".into(), 60.0)]);
        v.focus = Focus::Rig(Ctl::Flow);
        let acts = key(&mut v, Key::Space);
        assert!(!v.rig.airflow && saved_rig(&acts).is_some());
    }

    #[test]
    fn controls_do_not_overlap_with_or_without_a_popup() {
        let mut two = linked();
        two.set_count(Side::Cooler, 2);
        for rig in [linked(), Rig::default(), two] {
            for slot in [
                None,
                Some(Slot::new(Side::Front, 0)),
                Some(Slot::new(Side::Rear, 0)),
                Some(Slot::new(Side::Cooler, 0)),
                Some(Slot::new(Side::Card, 0)),
            ] {
                let mut v = rig_view(rig.clone());
                v.slot = slot;
                let controls = v.controls();
                for (i, (a, ra)) in controls.iter().enumerate() {
                    assert!(
                        ra.x >= 0 && ra.x + ra.w <= WIDTH && ra.y >= 0 && ra.y + ra.h <= CONTENT_END,
                        "{a:?} {ra:?} {slot:?}"
                    );
                    for (b, rb) in &controls[i + 1..] {
                        let overlap =
                            ra.x < rb.x + rb.w && rb.x < ra.x + ra.w && ra.y < rb.y + rb.h && rb.y < ra.y + ra.h;
                        assert!(!overlap, "{slot:?}: {a:?} {ra:?} overlaps {b:?} {rb:?}");
                    }
                }
                let _ = v.draw();
            }
        }
    }

    #[test]
    fn find_is_a_switch() {
        let mut v = rig_view(linked());
        v.slot = Some(Slot::new(Side::Front, 0));
        let find = |v: &mut View| {
            let (x, y) = at_ctl(v, Ctl::Find);
            click(v, x, y)
        };
        let on = vec![Action::Spin("ite/1".into(), 60.0)];
        let off = vec![Action::StopCalibration];
        let spinning = |left| {
            let mut s = pc();
            s.setup = Some(Setup::Spinning { fan: "ite/1".into(), left });
            s
        };
        v.idle = true;
        assert!(find(&mut v).is_empty());
        v.idle = false;
        assert_eq!(find(&mut v), on);
        assert!(v.update(&spinning(59.0)).is_empty());
        assert!(v.status_line().contains("runs at 100%"));
        // It is asked for again long before its time is up, so it goes on for as long as the switch is on.
        assert_eq!(v.update(&spinning(20.0)), on);
        assert_eq!(find(&mut v), off);
        assert!(v.update(&spinning(20.0)).is_empty(), "and no longer once it is off");
        // Another fan, no fan, another tab, and a closed window end it.
        for leave in [
            (|v| {
                let (x, y) = at_slot(v, Slot::new(Side::Rear, 0));
                click(v, x, y)
            }) as fn(&mut View) -> Vec<Action>,
            |v| {
                let (x, y) = at_ctl(v, Ctl::Close);
                click(v, x, y)
            },
            |v| click(v, TAB_NAMES[0].2 + 5, TABS_Y + 8),
            |v| v.stop_find(),
        ] {
            v.show_panel(Panel::Rig);
            v.slot = Some(Slot::new(Side::Front, 0));
            assert_eq!(find(&mut v), on);
            assert_eq!(leave(&mut v), off);
            assert!(v.finding.is_none());
        }
        v.show_panel(Panel::Rig);
        v.slot = Some(Slot::new(Side::Front, 0));
        find(&mut v);
        v.update(&spinning(59.0));
        // The app gave the fans back by itself: the switch goes off.
        v.update(&pc());
        assert!(v.finding.is_none());
    }

    #[test]
    fn find_shows_its_failure_once() {
        let mut v = rig_view(linked());
        v.slot = Some(Slot::new(Side::Front, 0));
        let (x, y) = at_ctl(&v, Ctl::Find);
        click(&mut v, x, y);
        let mut s = pc();
        s.setup = Some(Setup::Failed("No fan answered.".into()));
        assert_eq!(v.update(&s), vec![Action::DismissCalibration]);
        assert_eq!(v.status_line(), "No fan answered.");
        assert!(v.update(&pc()).is_empty());
    }

    #[test]
    fn clean_view_shows_only_the_pc() {
        let mut v = rig_view(linked());
        let free = v.places().into_iter().find(|p| !p.on).unwrap().slot;
        let (x, y) = at_ctl(&v, Ctl::Clean);
        let acts = click(&mut v, x, y);
        assert!(saved_rig(&acts).is_some_and(|r| r.clean));
        let controls: Vec<Ctl> = v.rig_controls().into_iter().map(|c| c.0).collect();
        assert_eq!(controls, [Ctl::Stage, Ctl::Clean, Ctl::Flow]);
        // No + to click.
        let (x, y) = at_slot(&v, free);
        click(&mut v, x, y);
        assert!(!v.rig.slots.contains_key(&free));
        // A fan still opens its popup.
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        click(&mut v, x, y);
        assert_eq!(v.slot, Some(Slot::new(Side::Front, 0)));
        let (x, y) = at_ctl(&v, Ctl::Clean);
        click(&mut v, x, y);
        assert!(!v.rig.clean);
    }

    #[test]
    fn fans_in_the_pc_turn_as_in_the_list() {
        let mut r = linked();
        r.set_count(Side::Cooler, 2);
        let mut v = rig_view(r);
        for _ in 0..200 {
            v.spin(0.033);
        }
        let mut seen = 0;
        for p in v.places().into_iter().filter(|p| p.on) {
            match v.row_of_fan(&p.fan) {
                Some(row) => assert_eq!(v.spin_of(&p.fan), v.spins[row.key()], "{:?}", p.slot),
                None => assert_eq!(v.spin_of(&p.fan), (0.0, 0.0), "{:?}", p.slot),
            }
            seen += usize::from(v.spin_of(&p.fan).0 > 100.0);
        }
        assert!(seen >= 4, "{seen} turn");
    }

    #[test]
    fn the_stage_draws_at_every_angle_with_odd_rigs() {
        let mut r = linked();
        r.link(Slot::new(Side::Front, 0), "ghost");
        r.set_count(Side::Top, 3);
        r.set_count(Side::Card, 3);
        r.set_case(Case::Matx);
        for case in Case::ALL {
            r.set_case(case);
            let mut v = rig_view(r.clone());
            for yaw in [-1.5, -1.2, -0.5, 0.0, 0.7, 1.2, 1.5] {
                for pitch in [-1.0, -0.95, 0.0, 0.95, 1.0] {
                    let (y0, p0) = v.pc.borrow().angles();
                    v.pc.borrow_mut().turn(yaw - y0, pitch - p0);
                    let _ = v.draw();
                }
            }
            let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
            click(&mut v, x, y);
            let _ = v.draw();
            assert!(v.slot_row().is_none(), "a link to nothing has no row");
        }
    }

    #[test]
    fn air_moves_only_on_my_rig_with_airflow_on() {
        let mut v = rig_view(linked());
        for _ in 0..120 {
            v.spin(0.033);
        }
        assert!(!v.air.lines().is_empty(), "the sketch moves on My Rig");
        v.show_panel(Panel::Curve);
        assert!(!v.air_moves());
        v.show_panel(Panel::Rig);
        v.rig.airflow = false;
        assert!(!v.air_moves());
    }
}
