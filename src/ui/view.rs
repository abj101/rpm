//! The main window without Windows: layout, state, editing and drawing. `ui.rs` feeds it input and shows the canvas.

use super::draw::{Align, Button, Canvas, Ink, Rect, text_width};
use crate::{
    app::Shared,
    audio::Mic,
    calibrate::Report,
    config::{Config, Drive, FanCfg, Profile, Role},
    hw::{Fan, Mode},
    model::{FanModel, Model},
};
use std::sync::Arc;

/// Window content in unscaled pixels.
pub const WIDTH: i32 = 512;
pub const HEIGHT: i32 = 400;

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
    /// Close the window; rpm goes on in the tray.
    Close,
    /// Drag the window by its title bar from here on.
    MoveWindow,
}

// Layout, unscaled. Every control has one rect here, used for both drawing and hit tests.
const TITLE_H: i32 = 20;
const PROFILE: Rect = Rect::new(10, 26, 170, 22);
const TEMPS: Rect = Rect::new(190, 26, 312, 22);
const LIST: Rect = Rect::new(8, 52, 496, 124);
const LIST_Y: i32 = 54;
const ROW_H: i32 = 20;
const VISIBLE: usize = 6;
const MODE: Rect = Rect::new(12, 184, 170, 22);
const TAB_CPU: Rect = Rect::new(192, 184, 92, 22);
const TAB_GPU: Rect = Rect::new(290, 184, 92, 22);
const SLIDER: Rect = Rect::new(192, 186, 236, 18);
const SLIDER_VALUE: Rect = Rect::new(432, 184, 68, 22);
const PLOT: Rect = Rect::new(52, 212, 452, 92);
const PLOT_PAD: i32 = 8;
const ALERT: Rect = Rect::new(12, 336, 488, 16);
const CALIBRATE: Rect = Rect::new(12, 358, 116, 24);
const INFO: Rect = Rect::new(136, 358, 76, 24);
const REVERT: Rect = Rect::new(328, 358, 80, 24);
const SAVE: Rect = Rect::new(420, 358, 80, 24);
const FAN_DLG: Rect = Rect::new(40, 40, 432, 300);
const PROFILE_DLG: Rect = Rect::new(40, 24, 432, 352);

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

#[derive(Clone, Copy, Debug, PartialEq)]
enum Focus {
    Profile,
    Fans,
    Mode,
    CpuTab,
    GpuTab,
    Curve,
    Slider,
    Calibrate,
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
    Ok,
    Cancel,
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
    Double,
    Pause,
    Mode(Choice),
    Role(Role),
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
}

enum Step {
    Keep,
    Close,
    Pick(Pick),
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
            drag: None,
            menu: None,
            dialog: None,
            message: None,
            temps: [None, None],
            alerts: Vec::new(),
            idle: false,
            running: String::new(),
            swallow_double: false,
        }
    }

    /// New readings, once per second. Must not disturb what the user is doing.
    pub fn update(&mut self, s: &Shared) {
        let snap = &s.status.snapshot;
        for f in &snap.fans {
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
        if !keep {
            self.sel = self.rows.first().map(|r| r.key().to_string());
        }
        self.scroll();
    }

    pub fn input(&mut self, i: Input) -> Vec<Action> {
        // Any press or key dismisses a message, so it stays until the user has seen it.
        if matches!(i, Input::Down(..) | Input::Key(_)) {
            self.message = None;
        }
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
        self.main_input(i)
    }

    /// The whole window, always `WIDTH` x `HEIGHT`.
    pub fn draw(&self) -> Canvas {
        let mut c = Canvas::new(WIDTH, HEIGHT);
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

    /// Answer to `Action::ListMics`.
    pub fn mics(&mut self, mics: Vec<Mic>) {
        let _ = mics;
        self.message("Calibration is not built yet.");
    }

    /// These settings are on disk now.
    pub fn saved(&mut self, cfg: Config) {
        self.stored = cfg;
    }

    /// For the tray icon: what its tip says.
    pub fn summary(&self) -> String {
        let name = if self.running.is_empty() { &self.cfg.active } else { &self.running };
        let state = if self.idle { "not controlling" } else { name };
        format!(
            "rpm: {state}
CPU {}°  GPU {}°",
            temp_text(self.temps[0]),
            temp_text(self.temps[1])
        )
    }

    /// For the tray menu: name and whether it is the chosen one.
    pub fn profiles(&self) -> Vec<(String, bool)> {
        self.cfg.profiles.iter().map(|p| (p.name.clone(), p.name == self.cfg.active)).collect()
    }

    pub fn idle(&self) -> bool {
        self.idle
    }

    /// Window scale chosen by the user, 1 or 2.
    pub fn scale(&self) -> i32 {
        i32::from(self.cfg.scale)
    }

    // ----- state helpers -------------------------------------------------------------------

    fn active(&self) -> usize {
        self.cfg.profiles.iter().position(|p| p.name == self.cfg.active).unwrap_or(0)
    }

    fn drive(&self, id: &str) -> Drive {
        self.cfg.profiles[self.active()].fans.get(id).cloned().unwrap_or(Drive::Firmware)
    }

    fn name_of(&self, id: &str) -> String {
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

    fn select(&mut self, key: String) {
        // Card fans have no CPU curve, so their editor opens on the GPU tab.
        if key.starts_with("nvml") {
            self.tab = Tab::Gpu;
        }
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

    /// The curve shown for the selected row and tab, if the row is in curve mode.
    fn curve(&self) -> Option<Vec<[f32; 2]>> {
        let row = self.sel_row()?;
        let Drive::Curve { cpu, gpu } = self.drive(row.key()) else { return None };
        Some(if self.tab == Tab::Cpu { cpu } else { gpu })
    }

    fn fraction(&self, row: &Row) -> f32 {
        let max = self.model_fan(row.key()).map_or(2000.0, FanModel::max_rpm).max(1.0);
        row.rpm.map_or(0.0, |r| r / max)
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
        if self.idle {
            return "rpm is not controlling the fans.".into();
        }
        if self.dirty() {
            return "Changes are not saved yet. Save keeps them.".into();
        }
        "Drag points. Double-click adds. Delete removes.".into()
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
            None => {}
        }
    }

    fn cancel(&mut self) -> Vec<Action> {
        self.dialog = None;
        self.focus = Focus::Fans;
        vec![]
    }

    // ----- main window input ---------------------------------------------------------------

    fn main_input(&mut self, i: Input) -> Vec<Action> {
        match i {
            Input::Down(x, y) => self.main_down(x, y),
            Input::Double(x, y) => {
                if std::mem::take(&mut self.swallow_double) {
                    return vec![];
                }
                if PLOT.contains(x, y) { self.add_at(x, y) } else { self.main_down(x, y) }
            }
            Input::Move(x, y) => {
                self.drag_move(x, y);
                vec![]
            }
            Input::Up(..) => self.drag_end(),
            Input::Key(k) => self.main_key(k),
            Input::Char(_) => vec![],
        }
    }

    fn main_down(&mut self, x: i32, y: i32) -> Vec<Action> {
        if y < TITLE_H {
            let close = Canvas::close_box(Rect::new(0, 0, WIDTH, TITLE_H)).inset(-2);
            return vec![if close.contains(x, y) { Action::Close } else { Action::MoveWindow }];
        }
        if PROFILE.contains(x, y) {
            self.focus = Focus::Profile;
            self.open_profile_menu();
            return vec![];
        }
        if LIST.contains(x, y) && y >= LIST_Y {
            let n = self.top + ((y - LIST_Y) / ROW_H) as usize;
            if let Some(row) = self.rows.get(n) {
                let key = row.key().to_string();
                self.select(key);
            }
            self.focus = Focus::Fans;
            return vec![];
        }
        if MODE.contains(x, y) {
            self.focus = Focus::Mode;
            self.open_mode_menu();
            return vec![];
        }
        if TAB_CPU.contains(x, y) || TAB_GPU.contains(x, y) {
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

    fn buttons_at(&mut self, x: i32, y: i32) -> Vec<Action> {
        if CALIBRATE.contains(x, y) {
            self.focus = Focus::Calibrate;
            return vec![Action::ListMics];
        }
        if INFO.contains(x, y) {
            self.focus = Focus::Info;
            return self.open_fan_dialog();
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
            None => {}
        }
    }

    fn drag_end(&mut self) -> Vec<Action> {
        match self.drag.take() {
            Some(Drag::Point(_) | Drag::Slider(_)) => vec![self.apply()],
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

    fn main_key(&mut self, k: Key) -> Vec<Action> {
        self.swallow_double = false;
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
            Key::Left => match self.focus {
                Focus::Curve => self.nudge_point(-1, 0),
                Focus::Slider => self.nudge_slider(-1.0),
                _ => vec![],
            },
            Key::Right => match self.focus {
                Focus::Curve => self.nudge_point(1, 0),
                Focus::Slider => self.nudge_slider(1.0),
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
            Key::Delete | Key::Backspace if self.focus == Focus::Curve => {
                if self.with_curve(del_point) {
                    vec![self.apply()]
                } else {
                    vec![]
                }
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
            Focus::CpuTab => {
                self.set_tab(Tab::Cpu);
                vec![]
            }
            Focus::GpuTab => {
                self.set_tab(Tab::Gpu);
                vec![]
            }
            Focus::Calibrate => vec![Action::ListMics],
            Focus::Info => self.open_fan_dialog(),
            Focus::Revert => self.revert(),
            Focus::Save => self.save(),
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
        let mut v = vec![Focus::Profile, Focus::Fans, Focus::Mode];
        match self.drive_kind() {
            Some(Drive::Curve { .. }) => v.extend([Focus::CpuTab, Focus::GpuTab, Focus::Curve]),
            Some(Drive::Manual(_) | Drive::Same { .. }) => v.push(Focus::Slider),
            _ => {}
        }
        v.extend([Focus::Calibrate, Focus::Info, Focus::Revert, Focus::Save]);
        v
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
            self.sel = self.rows.first().map(|r| r.key().to_string());
        }
        vec![self.apply()]
    }

    fn save(&mut self) -> Vec<Action> {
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
        items.push(("Double Size".into(), Pick::Double, self.cfg.scale == 2));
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
            Pick::Double => {
                self.cfg.scale = 3 - self.cfg.scale;
                vec![self.apply(), Action::Save(Box::new(Config { scale: self.cfg.scale, ..self.stored.clone() }))]
            }
            Pick::Pause => vec![if self.idle { Action::Resume } else { Action::Pause }],
            Pick::Mode(c) => self.set_mode(c),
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
                let curve = if row.card() {
                    Drive::Curve { cpu: vec![], gpu: GPU_CURVE.to_vec() }
                } else if role == Role::Cpu {
                    Drive::Curve { cpu: CPU_CURVE.to_vec(), gpu: vec![] }
                } else {
                    Drive::Curve { cpu: CPU_CURVE.to_vec(), gpu: CASE_GPU_CURVE.to_vec() }
                };
                self.tab = if row.card() { Tab::Gpu } else { Tab::Cpu };
                curve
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
        vec![self.apply()]
    }

    // ----- dialogs -------------------------------------------------------------------------

    fn open_fan_dialog(&mut self) -> Vec<Action> {
        let Some(row) = self.sel_row().cloned() else { return vec![] };
        let c = self.cfg.fans.iter().find(|f| f.id == row.key()).cloned();
        let Some(c) = c else { return vec![] };
        self.dialog = Some(Dialog::Fan {
            ids: row.ids.clone(),
            name: c.name,
            role: c.role,
            min: c.min.to_string(),
            max: c.max.to_string(),
            start: c.start.to_string(),
            stop: c.stop.to_string(),
            msg: String::new(),
        });
        self.focus = Focus::Name;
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
                Focus::Cancel => self.cancel(),
                _ => self.dialog_ok(),
            },
            Input::Key(Key::Space) => match self.focus {
                Focus::Role => self.open_role_menu(),
                Focus::StopCase | Focus::StopGpu => {
                    self.toggle(self.focus);
                    vec![]
                }
                Focus::Ok => self.dialog_ok(),
                Focus::Cancel => self.cancel(),
                f if is_text(f) => {
                    self.push_char(' ');
                    vec![]
                }
                _ => vec![],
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
        if let Some(Dialog::Profile { stop_case, stop_gpu, .. }) = &mut self.dialog {
            match f {
                Focus::StopCase => *stop_case = !*stop_case,
                Focus::StopGpu => *stop_gpu = !*stop_gpu,
                _ => {}
            }
        }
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
            Some(Dialog::Fan { .. }) => vec![
                Focus::Name,
                Focus::Role,
                Focus::Min,
                Focus::Max,
                Focus::Start,
                Focus::Stop,
                Focus::Ok,
                Focus::Cancel,
            ],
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
        let hit = dialog_controls(d).into_iter().find(|(_, rc)| rc.contains(x, y));
        let Some((f, _)) = hit else { return vec![] };
        self.focus = f;
        match f {
            Focus::Role => self.open_role_menu(),
            Focus::StopCase | Focus::StopGpu => {
                self.toggle(f);
                vec![]
            }
            Focus::Gamma => {
                self.drag = Some(Drag::Gamma);
                self.gamma_to(x);
                vec![]
            }
            Focus::Ok => self.dialog_ok(),
            Focus::Cancel => self.cancel(),
            _ => vec![],
        }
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
        }
    }

    fn dialog_ok(&mut self) -> Vec<Action> {
        let Some(d) = self.dialog.clone() else { return vec![] };
        match d {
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

    // ----- drawing -------------------------------------------------------------------------

    fn draw_main(&self, c: &mut Canvas) {
        let f = self.focus;
        c.frame(Rect::new(0, 0, WIDTH, HEIGHT));
        c.title_bar(Rect::new(0, 0, WIDTH, TITLE_H), "rpm", true);
        c.popup(PROFILE, &self.profile_label(), f == Focus::Profile);
        let temps = format!("CPU {}°  GPU {}°", temp_text(self.temps[0]), temp_text(self.temps[1]));
        c.text_in(TEMPS, &temps, Align::Right);
        self.draw_list(c);
        c.fill(Rect::new(1, 178, WIDTH - 2, 1), Ink::Black);
        if let Some(row) = self.sel_row() {
            self.draw_mode(c, row);
        }
        c.fill(Rect::new(1, 330, WIDTH - 2, 1), Ink::Black);
        c.text_in(ALERT, &self.status_line(), Align::Left);
        c.button(CALIBRATE, "Calibrate...", Button { focus: f == Focus::Calibrate, ..Button::default() });
        c.button(INFO, "Info...", Button { focus: f == Focus::Info, ..Button::default() });
        c.button(REVERT, "Revert", Button { focus: f == Focus::Revert, disabled: !self.dirty(), ..Button::default() });
        c.button(SAVE, "Save", Button { default: true, focus: f == Focus::Save, ..Button::default() });
    }

    fn draw_list(&self, c: &mut Canvas) {
        c.frame(LIST);
        if self.rows.is_empty() {
            c.text_in(LIST.inset(2), "No fans found yet.", Align::Centre);
            return;
        }
        let focused = self.focus == Focus::Fans;
        for (n, row) in self.rows.iter().skip(self.top).take(VISIBLE).enumerate() {
            let y = LIST_Y + n as i32 * ROW_H;
            let selected = self.sel.as_deref() == Some(row.key());
            c.text_in(Rect::new(14, y, 94, ROW_H), &self.name_of(row.key()), Align::Left);
            c.bar(Rect::new(112, y + 4, 160, 12), self.fraction(row));
            c.text_in(Rect::new(280, y, 112, ROW_H), &rpm_text(row.rpm), Align::Right);
            c.text_in(Rect::new(398, y, 98, ROW_H), &duty_text(row), Align::Right);
            if selected {
                // Dotted ring first, then the row is inverted, so the ring shows white on black.
                if focused {
                    dotted(c, Rect::new(10, y + 1, 492, ROW_H - 2));
                }
                c.fill(Rect::new(9, y, 494, ROW_H), Ink::Invert);
            }
        }
    }

    fn draw_mode(&self, c: &mut Canvas, row: &Row) {
        let f = self.focus;
        let d = self.drive(row.key());
        c.popup(MODE, &self.mode_label(row), f == Focus::Mode);
        match &d {
            Drive::Curve { .. } => {
                let on =
                    |t: Tab, focus: Focus| Button { pressed: self.tab == t, focus: f == focus, ..Button::default() };
                c.button(TAB_CPU, "CPU temp", on(Tab::Cpu, Focus::CpuTab));
                c.button(TAB_GPU, "GPU temp", on(Tab::Gpu, Focus::GpuTab));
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
            dotted(c, PLOT);
        }
    }

    fn draw_dialog(&self, c: &mut Canvas, d: &Dialog) {
        let r = dialog_rect(d);
        let title = match d {
            Dialog::Fan { .. } => "Fan Info",
            Dialog::Profile { .. } => "Profile",
        };
        c.panel(r);
        c.title_bar(Rect::new(r.x + 1, r.y + 1, r.w - 4, TITLE_H), title, true);
        let f = self.focus;
        let label = |c: &mut Canvas, y: i32, s: &str| c.text_in(Rect::new(60, y, 104, 22), s, Align::Left);
        let caret = |on: bool, s: &str| on.then(|| s.chars().count());
        match d {
            Dialog::Fan { name, role, min, max, start, stop, msg, .. } => {
                label(c, 76, "Name");
                c.field(Rect::new(170, 76, 270, 22), name, caret(f == Focus::Name, name));
                label(c, 106, "Role");
                c.popup(Rect::new(170, 106, 170, 22), role_name(*role), f == Focus::Role);
                for (y, text, value, focus) in [
                    (136, "Min", min, Focus::Min),
                    (166, "Max", max, Focus::Max),
                    (196, "Start", start, Focus::Start),
                    (226, "Stop", stop, Focus::Stop),
                ] {
                    label(c, y, text);
                    c.field(Rect::new(170, y, 90, 22), value, caret(f == focus, value));
                    c.text(266, y + 3, "%");
                }
                c.text_in(Rect::new(60, 262, 370, 16), msg, Align::Left);
                c.button(
                    Rect::new(250, 292, 80, 24),
                    "Cancel",
                    Button { focus: f == Focus::Cancel, ..Button::default() },
                );
                c.button(
                    Rect::new(342, 292, 80, 24),
                    "OK",
                    Button { default: true, focus: f == Focus::Ok, ..Button::default() },
                );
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
        }
    }
}

impl Menu {
    fn new(x: i32, y: i32, items: Vec<(String, Pick, bool)>) -> Self {
        let widest = items.iter().map(|i| text_width(&i.0)).max().unwrap_or(0);
        let w = (widest + 40).max(120);
        let h = 18 * items.len() as i32 + 4;
        let hot = items.iter().position(|i| i.2).or_else(|| items.iter().position(|i| i.1 != Pick::Sep)).unwrap_or(0);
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

/// Dotted outline on the edge of `r`, for keyboard focus.
fn dotted(c: &mut Canvas, r: Rect) {
    for y in r.y..r.y + r.h {
        for x in r.x..r.x + r.w {
            let edge = x == r.x || x == r.x + r.w - 1 || y == r.y || y == r.y + r.h - 1;
            if edge && (x + y) % 2 == 0 {
                c.fill(Rect::new(x, y, 1, 1), Ink::Black);
            }
        }
    }
}

// ----- pure helpers --------------------------------------------------------------------------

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
        Dialog::Fan { .. } => FAN_DLG,
        Dialog::Profile { .. } => PROFILE_DLG,
    }
}

/// Focusable controls of the open dialog, with their rects.
fn dialog_controls(d: &Dialog) -> Vec<(Focus, Rect)> {
    match d {
        Dialog::Fan { .. } => vec![
            (Focus::Name, Rect::new(170, 76, 270, 22)),
            (Focus::Role, Rect::new(170, 106, 170, 22)),
            (Focus::Min, Rect::new(170, 136, 90, 22)),
            (Focus::Max, Rect::new(170, 166, 90, 22)),
            (Focus::Start, Rect::new(170, 196, 90, 22)),
            (Focus::Stop, Rect::new(170, 226, 90, 22)),
            (Focus::Ok, Rect::new(342, 292, 80, 24)),
            (Focus::Cancel, Rect::new(250, 292, 80, 24)),
        ],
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
    fn write_bmp(path: &str, c: &Canvas, scale: usize) {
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
    fn pc() -> Shared {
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
        }
    }

    /// A view with `pc` read once and the defaults stored.
    fn view() -> View {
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

    fn click(v: &mut View, x: i32, y: i32) -> Vec<Action> {
        let mut out = v.input(Input::Down(x, y));
        out.extend(v.input(Input::Up(x, y)));
        out
    }

    fn key(v: &mut View, k: Key) -> Vec<Action> {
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
        // Tab from Fans to Mode, open the menu, walk to "Fixed speed" and pick it.
        key(&mut v, Key::Tab);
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
        // Delete it again, then keep deleting: the last point stays.
        v.focus = Focus::Curve;
        key(&mut v, Key::Delete);
        assert_eq!(curve_of(&v, "ite/0", true).len(), n);
        for _ in 0..10 {
            key(&mut v, Key::Delete);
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
            if step % 2_000 == 0 {
                v.update(&pc());
            }
            let ev = match next(6) {
                0 => Input::Down(next(560) as i32 - 24, next(440) as i32 - 20),
                1 => Input::Double(next(560) as i32 - 24, next(440) as i32 - 20),
                2 => Input::Move(next(560) as i32 - 24, next(440) as i32 - 20),
                3 => Input::Up(next(560) as i32 - 24, next(440) as i32 - 20),
                4 => Input::Key(keys[next(keys.len() as u64) as usize]),
                _ => Input::Char(char::from(32 + next(95) as u8)),
            };
            let acts = v.input(ev);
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

    #[test]
    fn pictures_for_review() {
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
        v.open_fan_dialog();
        write_bmp("target/rpm-fan-info.bmp", &v.draw(), 2);
        v.cancel();
        v.open_profile_dialog(Some(1), v.cfg.profiles[1].clone());
        v.set_message_in_dialog("CPU ceiling must be 50-90 °C".into());
        write_bmp("target/rpm-profile-dialog.bmp", &v.draw(), 2);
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
    }
}
