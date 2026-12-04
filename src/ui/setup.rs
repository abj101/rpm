//! Set up rpm: the first start, and Settings > Calibrate (docs/MY-RIG.md). Four steps: ask, find the fans, show the PC,
//! then say which fan is which. The rig, names and roles are drafts until the end, where they are stored at once.
//! Cancel puts back what was there. Only the view's state and its drawing live here; `ui.rs` runs the actions.

use super::{
    rig_panel::{SPIN_AGAIN_S, SPIN_S},
    *,
};
use crate::{
    app::Setup,
    calibrate::Found,
    config::Role,
    rig::Place,
    rig::{Rig, Side, Slot},
};
use std::{collections::BTreeMap, path::Path};

/// Updates to wait after a command before the app's answer is believed. It answers within a moment, and by the next
/// update the answer is the new one, not the one from before the command.
const WAIT: u8 = 1;
const SETUP_ASK: &str = "rpm looks for your fans, then you show where each one is. About 2 minutes. No load, no microphone. Each fan gets loud for a moment.";

// Buttons of the setup, at the bottom: the one left of the default, and the default.
const LEFT: Rect = Rect::new(328, 418, 80, 24);
const RIGHT: Rect = Rect::new(420, 418, 80, 24);
/// The card of step 3, and what is in it.
const CARD: Rect = Rect::new(318, 152, 184, 182);
const CARD_NAME: Rect = Rect::new(384, 275, 110, 21);
const CARD_WHERE: Rect = Rect::new(384, 301, 110, 21);
/// Column of the PC's right side: the header and the card.
const X: i32 = 322;

/// The buttons and fields of the setup. The dropdowns and the PC are `Focus::Rig`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum SetupCtl {
    Later,
    Start,
    Cancel,
    TryAgain,
    Next,
    Name,
    Where,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Step {
    /// The question.
    Ask,
    /// Step 1 of 3: the check runs.
    Look,
    /// The check found no fan that reacts.
    NoFan,
    /// Step 2 of 3: the PC.
    Pc,
    /// Step 3 of 3: the fan at `at` spins.
    Which,
}

/// What the setup decided about a fan. Stored at the end, never before.
#[derive(Clone, Debug)]
pub(super) struct Named {
    pub name: String,
    pub role: Role,
}

#[derive(Clone, Debug)]
pub(super) struct Wizard {
    pub step: Step,
    /// The first start: "Later" is offered, and it stores the default rig.
    pub first: bool,
    /// The rig as it was, for Cancel.
    saved_rig: Rig,
    /// The tab as it was, for Cancel.
    prev_panel: Panel,
    /// The fans that react and are not the card's, in the order they are asked about.
    todo: Vec<Found>,
    at: usize,
    progress: Option<crate::calibrate::Progress>,
    pub named: BTreeMap<String, Named>,
    /// The app spins the fan asked about.
    spinning: bool,
    /// What the app failed with, shown with Try again.
    failed: Option<String>,
    /// Updates to skip before the app's answers count.
    wait: u8,
}

impl Wizard {
    /// The fan asked about, in step 3.
    pub(super) fn asking(&self) -> Option<&Found> {
        if self.step == Step::Which { self.todo.get(self.at) } else { None }
    }
}

/// True at the first start: none of the files of the settings is there yet.
pub fn first_start(dir: &Path) -> bool {
    !["rig.toml", "model.toml", "config.toml"].iter().any(|f| dir.join(f).exists())
}

impl View {
    /// Starts the setup: at the first start, or from Settings. Nothing is spun before the first click.
    pub fn begin_setup(&mut self, first: bool) {
        if self.setup.is_some() || self.cal_active() {
            return;
        }
        let saved_rig = self.rig.clone();
        if first {
            self.rig = Rig::default();
        }
        self.air.clear();
        self.setup = Some(Wizard {
            step: Step::Ask,
            first,
            saved_rig,
            prev_panel: self.panel,
            todo: Vec::new(),
            at: 0,
            progress: None,
            named: BTreeMap::new(),
            spinning: false,
            failed: None,
            wait: 0,
        });
        self.panel = Panel::Rig;
        self.slot = None;
        self.menu = None;
        self.dialog = None;
        self.name_edit = None;
        self.hover = None;
        self.message = None;
        self.drag = None;
        self.focus = Focus::Wizard(SetupCtl::Start);
        self.sel = None;
        // Keys that were held down when it opened do not press anything.
        self.guard = true;
    }

    /// The fan that step 3 asks about, if that is the step.
    pub(super) fn asking_id(&self) -> Option<String> {
        self.setup.as_ref()?.asking().map(|f| f.id.clone())
    }

    /// The fan that step 3 asks about, for `lit`.
    pub(super) fn asked(&self) -> Option<String> {
        self.asking_id()
    }

    /// Whether the dropdowns of My Rig are shown: always, except during the setup's other steps.
    pub(super) fn dropdowns_on(&self) -> bool {
        self.setup.as_ref().is_none_or(|w| w.step == Step::Pc && w.failed.is_none())
    }

    /// The buttons and fields of the setup that can be used now, in Tab order.
    pub(super) fn setup_controls(&self) -> Vec<(Focus, Rect)> {
        let Some(w) = &self.setup else { return vec![] };
        let b = |ctl: SetupCtl, r: Rect| (Focus::Wizard(ctl), r);
        let failed = w.failed.is_some();
        let mut v = Vec::new();
        match (w.step, failed) {
            (Step::Ask, _) => {
                let no = if w.first { SetupCtl::Later } else { SetupCtl::Cancel };
                v.extend([b(no, LEFT), b(SetupCtl::Start, RIGHT)]);
            }
            (_, true) => v.extend([b(SetupCtl::TryAgain, LEFT), b(SetupCtl::Cancel, RIGHT)]),
            (Step::Look, false) => v.push(b(SetupCtl::Cancel, RIGHT)),
            (Step::NoFan, false) => v.extend([b(SetupCtl::TryAgain, LEFT), b(SetupCtl::Cancel, RIGHT)]),
            (Step::Pc, false) => v.extend([b(SetupCtl::Cancel, LEFT), b(SetupCtl::Next, RIGHT)]),
            (Step::Which, false) => v.extend([
                b(SetupCtl::Name, CARD_NAME),
                b(SetupCtl::Where, CARD_WHERE),
                b(SetupCtl::Cancel, LEFT),
                b(SetupCtl::Next, RIGHT),
            ]),
        }
        if matches!(w.step, Step::Pc | Step::Which) {
            v.insert(0, (Focus::Rig(Ctl::Stage), self.rig_stage()));
        }
        if w.step == Step::Pc && !failed {
            v.extend(self.dropdown_controls().into_iter().map(|(c, r)| (Focus::Rig(c), r)));
        }
        v
    }

    /// Keeps the focus on a control that is there.
    fn fix_focus(&mut self) {
        let stops = self.setup_controls();
        if !stops.iter().any(|(f, _)| *f == self.focus) {
            self.focus = stops.first().map_or(Focus::Optimize, |s| s.0);
        }
    }

    /// Answers from the app, once per update. A check's result, or a spin that ends or fails.
    pub(super) fn setup_update(&mut self, shown: &Option<Setup>) -> Vec<Action> {
        let Some(w) = self.setup.as_mut() else { return vec![] };
        if let Some(Setup::Checking(p)) = shown {
            w.progress = Some(p.clone());
        }
        if w.wait > 0 {
            w.wait -= 1;
            return vec![];
        }
        let mut again = None;
        match shown {
            Some(Setup::Failed(text)) => {
                w.failed = Some(text.clone());
                w.spinning = false;
            }
            Some(Setup::Found(found)) if w.step == Step::Look => {
                w.todo = found.iter().filter(|f| f.reacts && !is_card(&f.id)).cloned().collect();
                w.step = if found.iter().any(|f| f.reacts) { Step::Pc } else { Step::NoFan };
                w.at = 0;
                w.progress = None;
            }
            // Asked for again in time, so that it goes on until the user does.
            Some(Setup::Spinning { left, .. }) if w.step == Step::Which => {
                w.spinning = true;
                if *left < SPIN_AGAIN_S {
                    again = w.asking().map(|f| f.id.clone());
                }
            }
            // It ended all the same, such as after a long hang of this window.
            Some(Setup::Found(_)) if w.step == Step::Which && w.spinning => {
                w.spinning = false;
                w.wait = WAIT;
                again = w.asking().map(|f| f.id.clone());
            }
            _ => {}
        }
        self.fix_focus();
        again.map(|id| Action::Spin(id, SPIN_S)).into_iter().collect()
    }

    /// The setup's keys and presses, and its drafts. Called instead of the window's input.
    pub(super) fn setup_input(&mut self, i: Input) -> Vec<Action> {
        if self.name_edit.is_some() {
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
                Input::Key(Key::Enter) => return self.commit_setup_name(),
                // The release of the click that opened the field is not a leave.
                Input::Move(..) | Input::Up(..) => {}
                _ => {
                    let mut acts = self.commit_setup_name();
                    acts.extend(self.setup_route(i));
                    return acts;
                }
            }
        }
        self.setup_route(i)
    }

    fn setup_route(&mut self, i: Input) -> Vec<Action> {
        let acts = match i {
            Input::Down(x, y) => self.setup_down(x, y),
            // A quick second click would press the same button or place twice: it is ignored.
            Input::Double(..) | Input::Char(_) => vec![],
            Input::Move(x, y) => {
                self.drag_move(x, y);
                self.rig_hover(x, y);
                vec![]
            }
            Input::Up(..) => self.drag_end(),
            Input::Key(k) => self.setup_key(k),
        };
        self.fix_focus();
        // Actions that store the rig are for the end only: the drafts of the setup are kept until then.
        acts
    }

    fn setup_down(&mut self, x: i32, y: i32) -> Vec<Action> {
        if y < TITLE_H {
            return vec![title_action(x, y)];
        }
        let hit = self.setup_controls().into_iter().find(|(f, r)| *f != Focus::Rig(Ctl::Stage) && r.contains(x, y));
        if let Some((f, _)) = hit {
            return self.setup_press(f);
        }
        if matches!(self.setup.as_ref().map(|w| w.step), Some(Step::Pc | Step::Which))
            && self.rig_stage().contains(x, y)
        {
            return self.rig_down(x, y);
        }
        vec![]
    }

    fn setup_key(&mut self, k: Key) -> Vec<Action> {
        match k {
            Key::Escape => self.end_setup(),
            Key::Tab => self.setup_cycle(1),
            Key::BackTab => self.setup_cycle(-1),
            Key::Enter | Key::Space => {
                let f = self.focus;
                if self.setup_controls().iter().any(|(g, _)| *g == f) { self.setup_press(f) } else { vec![] }
            }
            _ => {
                if self.focus == Focus::Rig(Ctl::Stage) {
                    self.rig_stage_key(k);
                }
                vec![]
            }
        }
    }

    fn setup_cycle(&mut self, d: i32) -> Vec<Action> {
        let stops: Vec<Focus> = self.setup_controls().iter().map(|c| c.0).collect();
        if stops.is_empty() {
            return vec![];
        }
        let i = stops.iter().position(|&f| f == self.focus).map_or(0, |i| i as i32);
        self.focus = stops[((i + d).rem_euclid(stops.len() as i32)) as usize];
        vec![]
    }

    /// A press on a button, a field, a checkbox or a dropdown of the setup.
    fn setup_press(&mut self, f: Focus) -> Vec<Action> {
        self.focus = f;
        match f {
            Focus::Rig(c) => self.rig_press(c),
            Focus::Wizard(ctl) => match ctl {
                SetupCtl::Later => self.later(),
                SetupCtl::Start | SetupCtl::TryAgain => self.start_check(),
                SetupCtl::Cancel => self.end_setup(),
                SetupCtl::Next if self.asking_id().is_some() => self.advance(),
                SetupCtl::Next => self.next(),
                SetupCtl::Name => {
                    if let Some(id) = self.asking_id() {
                        self.name_edit = Some(self.name_of(&id));
                    }
                    vec![]
                }
                SetupCtl::Where => {
                    self.open_where();
                    vec![]
                }
            },
            _ => vec![],
        }
    }

    /// Starts the check: step 1. Also Try again.
    fn start_check(&mut self) -> Vec<Action> {
        if self.idle {
            self.message("Resume rpm first.");
            return vec![];
        }
        let Some(w) = self.setup.as_mut() else { return vec![] };
        w.step = Step::Look;
        w.failed = None;
        w.progress = None;
        w.wait = WAIT;
        vec![Action::CheckFans]
    }

    /// Step 2 done: the links of the draft go (the fans are asked again), and step 3 starts with the first fan.
    fn next(&mut self) -> Vec<Action> {
        if self.idle {
            self.message("Resume rpm first.");
            return vec![];
        }
        let Some(w) = self.setup.as_mut() else { return vec![] };
        if w.todo.is_empty() {
            return self.finish();
        }
        w.step = Step::Which;
        w.at = 0;
        w.spinning = false;
        w.wait = WAIT;
        let id = w.todo[0].id.clone();
        self.rig.unlink_all();
        vec![self.apply(), Action::Spin(id, SPIN_S)]
    }

    /// Goes on to the next fan, or ends the setup after the last one.
    fn advance(&mut self) -> Vec<Action> {
        if self.idle {
            self.message("Resume rpm first.");
            return vec![];
        }
        self.name_edit = None;
        let Some(w) = self.setup.as_mut() else { return vec![] };
        w.at += 1;
        if w.at >= w.todo.len() {
            return self.finish();
        }
        w.spinning = false;
        w.wait = WAIT;
        let id = w.todo[w.at].id.clone();
        vec![Action::Spin(id, SPIN_S)]
    }

    /// The fan asked about goes to a place: a fan, the cooler's body or a free +. The card's fans need no link. Several
    /// places may have it (a splitter), and a place that has it loses it again.
    pub(super) fn link_at(&mut self, k: Slot) -> Vec<Action> {
        let Some(w) = &self.setup else { return vec![] };
        if w.step != Step::Which || w.failed.is_some() {
            return vec![];
        }
        let Some(fan) = w.asking() else { return vec![] };
        let (id, pump) = (fan.id.clone(), fan.pump);
        if k.side == Side::Card {
            self.message("The graphics card looks after its own fans.");
            return vec![];
        }
        let has = |p: &Place| p.fan == id && p.on;
        if self.places().iter().any(|p| has(p) && p.slot.side == k.side && (k.side == Side::Cooler || p.slot == k)) {
            if k.side == Side::Cooler {
                let [a, b] = &mut self.rig.cooler.plugs;
                if *a == id {
                    a.clear();
                }
                // A cooler's second fan is on the first one's plug until told otherwise.
                if *b == id {
                    b.clone_from(a);
                }
            } else {
                self.rig.link(k, "");
            }
            // A name that came from the place goes with the last one.
            if !self.places().iter().any(has)
                && self.has_auto_name(&id)
                && let Some(w) = self.setup.as_mut()
            {
                w.named.remove(&id);
            }
            return vec![];
        }
        // A second plug for a cooler with two fans goes to its second fan.
        let [first, _] = &self.rig.cooler.plugs;
        let second = self.rig.cooler.fans == 2 && !first.is_empty() && *first != id;
        let k = if k.side == Side::Cooler { Slot::new(Side::Cooler, second as u8) } else { k };
        if k.side != Side::Cooler {
            // A free + takes the fan. A place that has a fan keeps it, and only its link changes.
            self.rig.add(k, &id);
            if !self.rig.slots.contains_key(&k) {
                return vec![];
            }
        }
        self.rig.link(k, &id);
        self.name_place(k, &id, pump);
        vec![]
    }

    /// The fan's name is the board's, or came from a place.
    fn has_auto_name(&self, id: &str) -> bool {
        let current = self.name_of(id);
        self.hw_names.get(id) == Some(&current)
            || current == "CPU Fan"
            || Side::WALLS.iter().any(|s| (0..3).any(|i| Slot::new(*s, i).name() == current))
    }

    /// A click on a place names the fan after the place, unless the user typed a name, or sets a name of its own.
    /// Roles: the cooler is the CPU's, a case place is the case's, but a pump is never a case fan.
    fn name_place(&mut self, k: Slot, id: &str, pump: bool) {
        let cooler = k.side == Side::Cooler;
        let auto = if cooler { "CPU Fan".to_string() } else { k.name() };
        let role = if cooler {
            Role::Cpu
        } else if pump {
            Role::Unknown
        } else {
            Role::Case
        };
        let current = self.name_of(id);
        let guessed = self.has_auto_name(id);
        let Some(w) = self.setup.as_mut() else { return };
        // With several places, the first one names it.
        let name = if guessed { auto } else { current };
        let n = w.named.entry(id.into()).or_insert(Named { name, role });
        n.role = role;
    }

    /// Enter or a click elsewhere leaves the name field: the typed name is kept as the draft.
    fn commit_setup_name(&mut self) -> Vec<Action> {
        let Some(text) = self.name_edit.take() else { return vec![] };
        let name = text.trim().to_string();
        let Some(id) = self.asking_id() else { return vec![] };
        if name.is_empty() || name == self.name_of(&id) {
            return vec![];
        }
        let (current, role) = (self.name_of(&id), self.role_of(&id));
        if let Some(w) = self.setup.as_mut() {
            let n = w.named.entry(id).or_insert(Named { name: current, role });
            n.name = name;
        }
        vec![]
    }

    /// The popup "Where": every place by name, for the keyboard. The same as a click.
    fn open_where(&mut self) {
        let Some(id) = self.asking_id() else { return };
        let items = self
            .places()
            .into_iter()
            .filter(|p| p.slot.side != Side::Card && (p.slot.side != Side::Cooler || p.slot.i == 0))
            .map(|p| (p.slot.name(), Pick::Where(p.slot), p.fan == id))
            .collect();
        self.menu = Some(Menu::new(CARD_WHERE.x, CARD_WHERE.y + CARD_WHERE.h, items));
    }

    /// Later, at the first start: the default rig is stored, so that the question is not asked again.
    fn later(&mut self) -> Vec<Action> {
        let Some(w) = self.setup.take() else { return vec![] };
        self.rig = Rig::default();
        self.panel = w.prev_panel;
        self.listed = self.panel == Panel::Rig; // as in `end_setup`
        self.slot = None;
        self.focus = Focus::Optimize;
        vec![Action::SaveRig(Box::new(self.rig.clone()))]
    }

    /// Cancel, Escape, and closing the window: the spin or check stops, and the rig, the tab and the names are as
    /// they were. Nothing is stored.
    pub fn end_setup(&mut self) -> Vec<Action> {
        let Some(w) = self.setup.take() else { return vec![] };
        // Only a check or a spin that is still going is stopped.
        let running = matches!(w.step, Step::Look | Step::Which) && w.failed.is_none();
        self.rig = w.saved_rig;
        self.panel = w.prev_panel;
        // The setup cleared the selection, and the other tabs need one: the next update selects the first fan.
        self.listed = self.panel == Panel::Rig;
        self.slot = None;
        self.name_edit = None;
        self.menu = None;
        self.air.clear();
        self.focus = Focus::Optimize;
        let mut acts = vec![];
        if running {
            acts.push(Action::StopCalibration);
        }
        acts.push(Action::DismissCalibration);
        acts
    }

    /// After the last fan: the drafts are stored, the spin stops, and the tab is My Rig with nothing selected.
    fn finish(&mut self) -> Vec<Action> {
        let Some(w) = self.setup.take() else { return vec![] };
        let mut acts = vec![Action::StopCalibration, Action::SaveRig(Box::new(self.rig.clone()))];
        if !w.named.is_empty() {
            for (id, n) in &w.named {
                for list in [&mut self.cfg.fans, &mut self.stored.fans] {
                    if let Some(f) = list.iter_mut().find(|f| f.id == *id) {
                        f.name = n.name.clone();
                        f.role = n.role;
                    }
                }
            }
            acts.push(self.apply());
            acts.push(Action::Save(Box::new(self.stored.clone())));
        }
        acts.push(Action::DismissCalibration);
        self.panel = Panel::Rig;
        self.sel = None;
        self.slot = None;
        self.focus = Focus::Optimize;
        self.message = Some("Done. Press Optimize when the room is quiet.".into());
        self.scroll();
        acts
    }

    /// A click on the PC, without a fan being selected: a + in step 2, or a place in step 3.
    pub(super) fn setup_click(&mut self, at: (i32, i32)) -> Vec<Action> {
        let Some(k) = self.pc.borrow().pick(at.0, at.1) else { return vec![] };
        match self.setup.as_ref().map(|w| w.step) {
            Some(Step::Pc) if self.is_free(k) => {
                self.rig.add(k, "");
                vec![]
            }
            Some(Step::Which) => self.link_at(k),
            _ => vec![],
        }
    }

    /// What the footer says: a message or an alert first, then the hint of the step.
    fn setup_footer(&self) -> String {
        if let Some(m) = &self.message {
            return m.clone();
        }
        if let Some(a) = self.alerts.first() {
            return a.clone();
        }
        let Some(w) = &self.setup else { return String::new() };
        if self.idle {
            return "rpm is not controlling the fans.".into();
        }
        match (w.step, w.failed.is_some()) {
            (_, true) => "The fans are back to normal.".into(),
            (Step::Ask, _) if w.first => "You can also do it later, with Settings > Calibrate.".into(),
            (Step::Ask, _) => "Nothing is stored until the last step.".into(),
            (Step::Look, _) => "About 40 seconds on a real PC. No load, no microphone.".into(),
            (Step::NoFan, _) => "Fans that are not plugged in do not react.".into(),
            (Step::Pc, _) => "Choose what your PC looks like. You can change it later.".into(),
            (Step::Which, _) => "Several fans on one plug? Click each of them, then Next.".into(),
        }
    }

    /// The setup's screen below the fan list, and its footer.
    pub(super) fn draw_setup(&self, c: &mut Canvas) {
        let Some(w) = &self.setup else { return };
        c.fill(Rect::new(1, TABS_Y, WIDTH - 2, 1), Ink::Black);
        let f = self.focus;
        let btn = |ctl: SetupCtl| Button { focus: f == Focus::Wizard(ctl), ..Button::default() };
        let failed = w.failed.as_deref();
        if matches!(w.step, Step::Pc | Step::Which) {
            self.draw_rig(c);
        }
        let title = if w.first { "Set up rpm" } else { "Calibrate" };
        match w.step {
            Step::Ask => {
                c.text_in(Rect::new(16, 140, 480, 16), title, Align::Left);
                for (i, line) in wrap(SETUP_ASK, 480).iter().enumerate() {
                    c.text(16, 164 + 16 * i as i32, line);
                }
                if self.idle {
                    c.text_in(Rect::new(16, 240, 480, 16), "rpm is paused. Resume it first, then Start.", Align::Left);
                }
            }
            Step::Look | Step::NoFan => {
                c.text_in(Rect::new(16, 140, 480, 16), "1 of 3   Looking for fans", Align::Left);
                if w.step == Step::Look {
                    let done = w.progress.as_ref().map_or(0.0, |p| p.done);
                    c.bar(Rect::new(16, 164, 480, 14), done.clamp(0.0, 1.0));
                    c.text_in(Rect::new(16, 186, 480, 16), "Every fan speeds up and slows down once.", Align::Left);
                } else {
                    c.text_in(
                        Rect::new(16, 186, 480, 16),
                        "No fan reacted. Check the fan cables, then try again.",
                        Align::Left,
                    );
                }
            }
            Step::Pc => {
                c.text_in(Rect::new(X, 132, 180, 16), "2 of 3   Your PC", Align::Left);
            }
            Step::Which => {
                c.text_in(Rect::new(X, 132, 180, 16), "3 of 3   Which is it?", Align::Left);
                if failed.is_none() {
                    self.draw_card(c, w);
                }
            }
        }
        if let Some(msg) = failed {
            let (x, y, width) = match w.step {
                Step::Pc => (X, 152, 180),
                Step::Which => (X + 4, 156, 170),
                _ => (16, 214, 480),
            };
            for (i, line) in wrap(msg, width).iter().take(8).enumerate() {
                c.text(x, y + 16 * i as i32, line);
            }
        }
        match (w.step, failed.is_some()) {
            (Step::Ask, _) => {
                let (no, text) = if w.first { (SetupCtl::Later, "Later") } else { (SetupCtl::Cancel, "Cancel") };
                c.button(LEFT, text, btn(no));
                c.button(RIGHT, "Start", Button { default: true, disabled: self.idle, ..btn(SetupCtl::Start) });
            }
            (_, true) => {
                c.button(LEFT, "Try again", btn(SetupCtl::TryAgain));
                c.button(RIGHT, "Cancel", Button { default: true, ..btn(SetupCtl::Cancel) });
            }
            (Step::Look, false) => c.button(RIGHT, "Cancel", btn(SetupCtl::Cancel)),
            (Step::NoFan, false) => {
                c.button(LEFT, "Try again", btn(SetupCtl::TryAgain));
                c.button(RIGHT, "Close", Button { default: true, ..btn(SetupCtl::Cancel) });
            }
            (Step::Pc, false) => {
                c.button(LEFT, "Cancel", btn(SetupCtl::Cancel));
                c.button(RIGHT, "Next", Button { default: true, ..btn(SetupCtl::Next) });
            }
            (Step::Which, false) => {
                let text = if w.at + 1 < w.todo.len() { "Next" } else { "Done" };
                c.button(LEFT, "Cancel", btn(SetupCtl::Cancel));
                c.button(RIGHT, text, Button { default: true, ..btn(SetupCtl::Next) });
            }
        }
        c.fill(Rect::new(1, FOOT_LINE, WIDTH - 2, 1), Ink::Black);
        c.text_in(STATUS, &self.setup_footer(), Align::Left);
        let version = format!("v{}", env!("CARGO_PKG_VERSION"));
        c.faded(WIDTH - 10 - text_width(&version), STATUS.y, &version);
    }

    /// Step 3's card: the fan asked about, its live speed, its name, and the Where popup.
    fn draw_card(&self, c: &mut Canvas, w: &Wizard) {
        let Some(fan) = w.asking() else { return };
        let id = fan.id.clone();
        c.panel(CARD);
        c.text_in(Rect::new(326, 156, 170, 16), &format!("Fan {} of {}", w.at + 1, w.todo.len()), Align::Left);
        c.text_in(Rect::new(326, 172, 170, 16), &self.name_of(&id), Align::Left);
        for (i, line) in ["is the only fast one.", "Find it in your PC,", "click it, then Next."].iter().enumerate() {
            c.text(326, 190 + 16 * i as i32, line);
        }
        let rpm = self.rows.iter().find(|r| r.ids.contains(&id)).and_then(|r| r.rpm);
        c.text_in(Rect::new(326, 240, 100, 16), &rpm_text(rpm), Align::Left);
        c.text_in(Rect::new(326, 276, 54, 21), "Name", Align::Left);
        let name = self.name_of(&id);
        match &self.name_edit {
            Some(text) => c.field(CARD_NAME, text, Some(text.chars().count())),
            None => c.field(CARD_NAME, &name, None),
        }
        if self.focus == Focus::Wizard(SetupCtl::Name) {
            c.dotted(CARD_NAME.inset(-2), Ink::Black);
        }
        c.text_in(Rect::new(326, 302, 54, 21), "Where", Align::Left);
        let at: Vec<String> = self.places().iter().filter(|p| p.on && p.fan == id).map(|p| p.slot.name()).collect();
        let at = match at.as_slice() {
            [] => "Choose".into(),
            // Both fans of a cooler have the same name.
            [a, rest @ ..] if rest.iter().all(|b| a == b) => a.clone(),
            many => format!("{} places", many.len()),
        };
        c.popup(CARD_WHERE, &at, self.focus == Focus::Wizard(SetupCtl::Where));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{click, key, pc, view, write_bmp};
    use super::*;
    use crate::{app::Shared, calibrate::Progress};
    use std::sync::Arc;

    /// The check's result: the card, four fans that react (one of them a pump), and one that does not.
    fn found() -> Vec<Found> {
        let f = |id: &str, name: &str, reacts: bool, pump: bool| Found {
            id: id.into(),
            name: name.into(),
            max_rpm: 1500.0,
            reacts,
            pump,
        };
        vec![
            f("nvml0/0", "GPU Fan 1", true, false),
            f("ite/0", "CPU Fan", true, false),
            f("ite/1", "Front", true, false),
            f("ite/2", "Rear", true, false),
            f("ite/3", "Bottom 1", true, true),
            f("ite/4", "Ghost", false, false),
        ]
    }

    fn nothing_reacts() -> Vec<Found> {
        found().into_iter().map(|f| Found { reacts: false, ..f }).collect()
    }

    fn progress() -> Progress {
        Progress { step: 1, text: "Looking for fans".into(), done: 0.4, seconds_left: 24.0, level: None }
    }

    fn shared_with(setup: Option<Setup>) -> Shared {
        Shared { setup, ..pc() }
    }

    /// The window with the setup begun, a draft rig with a bottom slot, and the fans of `pc`.
    fn begun(first: bool) -> View {
        let mut v = view();
        v.rig = Rig::default();
        v.rig.set_count(Side::Bottom, 1);
        v.begin_setup(first);
        v.update(&pc());
        v
    }

    /// Clicks the middle of a button.
    fn press(v: &mut View, r: Rect) -> Vec<Action> {
        click(v, r.x + 5, r.y + 5)
    }

    /// The app answers with `s`, and the view gives back its actions.
    fn show(v: &mut View, s: Option<Setup>) -> Vec<Action> {
        v.update(&shared_with(s))
    }

    fn step(v: &View) -> Step {
        v.setup.as_ref().unwrap().step
    }

    /// Where a slot is on screen.
    fn at_slot(v: &View, k: Slot) -> (i32, i32) {
        let _ = v.draw();
        let p = v.places().into_iter().find(|p| p.slot == k).unwrap();
        v.pc.borrow().on_screen(p.pos)
    }

    /// Clicks Start, and the check reports its fans: step 2 is shown.
    fn to_pc(v: &mut View) {
        assert_eq!(press(v, RIGHT), vec![Action::CheckFans]);
        show(v, Some(Setup::Checking(progress())));
        show(v, Some(Setup::Found(Arc::new(found()))));
        assert_eq!(step(v), Step::Pc);
    }

    /// Step 2 by Next: the first fan spins. The app answers twice, the first answer being the one before the command.
    fn to_which(v: &mut View) {
        to_pc(v);
        assert_eq!(press(v, RIGHT).last(), Some(&Action::Spin("ite/0".into(), SPIN_S)));
        show(v, Some(Setup::Spinning { fan: "ite/0".into(), left: SPIN_S }));
        show(v, Some(Setup::Spinning { fan: "ite/0".into(), left: 50.0 }));
        assert_eq!(step(v), Step::Which);
    }

    /// The whole setup by mouse: the cooler, the front, the rear and the bottom wall. Returns the last actions.
    fn place_all(v: &mut View) -> Vec<Action> {
        to_which(v);
        let mut last = vec![];
        for k in [
            Slot::new(Side::Cooler, 0),
            Slot::new(Side::Front, 0),
            Slot::new(Side::Rear, 0),
            Slot::new(Side::Bottom, 0),
        ] {
            let (x, y) = at_slot(v, k);
            assert!(click(v, x, y).is_empty());
            last = press(v, RIGHT);
        }
        last
    }

    fn no_overlap(stops: &[(Focus, Rect)]) {
        let hit = |a: &Rect, b: &Rect| a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
        for (i, (f, a)) in stops.iter().enumerate() {
            for (g, b) in &stops[i + 1..] {
                // The stage and its dropdowns are drawn over each other on purpose.
                if matches!(f, Focus::Rig(_)) || matches!(g, Focus::Rig(_)) {
                    continue;
                }
                assert!(!hit(a, b), "two controls overlap");
            }
        }
    }

    #[test]
    fn first_start_asks_and_spins_nothing() {
        let mut v = begun(true);
        assert_eq!(step(&v), Step::Ask);
        assert!(v.setup.as_ref().unwrap().first);
        for _ in 0..5 {
            assert!(show(&mut v, Some(Setup::Found(Arc::new(found())))).is_empty());
        }
        assert_eq!(step(&v), Step::Ask, "nothing starts by itself");
        assert_eq!(key(&mut v, Key::Escape), vec![Action::DismissCalibration]);
        assert!(v.setup.is_none());
    }

    #[test]
    fn later_stores_the_default_rig() {
        let mut v = begun(true);
        v.rig.set_count(Side::Front, 2);
        assert_eq!(press(&mut v, LEFT), vec![Action::SaveRig(Box::default())]);
        assert!(v.setup.is_none());
        assert_eq!(v.rig, Rig::default());
    }

    #[test]
    fn an_existing_user_is_not_asked() {
        let dir = std::env::temp_dir().join(format!("rpm-setup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["rig.toml", "model.toml", "config.toml"] {
            let _ = std::fs::remove_file(dir.join(f));
        }
        assert!(first_start(&dir));
        for f in ["rig.toml", "model.toml", "config.toml"] {
            std::fs::write(dir.join(f), "").unwrap();
            assert!(!first_start(&dir), "{f} means an existing user");
            std::fs::remove_file(dir.join(f)).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_calibrate_has_no_later_button() {
        let mut v = begun(false);
        assert!(!v.setup.as_ref().unwrap().first);
        assert!(v.setup_controls().iter().all(|c| c.0 != Focus::Wizard(SetupCtl::Later)));
        assert_eq!(press(&mut v, LEFT), vec![Action::DismissCalibration]);
        assert!(v.setup.is_none());
    }

    #[test]
    fn paused_means_start_does_nothing() {
        let mut v = begun(false);
        v.idle = true;
        assert!(press(&mut v, RIGHT).is_empty());
        assert_eq!(step(&v), Step::Ask);
        assert!(v.message.is_some());
    }

    #[test]
    fn the_whole_path_by_mouse_links_names_and_roles() {
        let mut v = begun(true);
        to_pc(&mut v);
        // Step 2: a + adds an unlinked fan, and nothing gets selected.
        let (x, y) = at_slot(&v, Slot::new(Side::Bottom, 0));
        assert!(click(&mut v, x, y).is_empty());
        assert!(v.sel.is_none());
        assert_eq!(press(&mut v, RIGHT).last(), Some(&Action::Spin("ite/0".into(), SPIN_S)));
        assert!(v.rig.slots.values().all(|f| f.fan.is_empty()), "Next clears the links");
        show(&mut v, Some(Setup::Spinning { fan: "ite/0".into(), left: SPIN_S }));
        show(&mut v, Some(Setup::Spinning { fan: "ite/0".into(), left: 50.0 }));

        // The cooler's body is the CPU's fan.
        let (x, y) = at_slot(&v, Slot::new(Side::Cooler, 0));
        assert!(click(&mut v, x, y).is_empty(), "the fan goes on until Next");
        assert_eq!(press(&mut v, RIGHT), vec![Action::Spin("ite/1".into(), SPIN_S)]);
        assert_eq!(v.rig.cooler.plugs[0], "ite/0");
        let named = &v.setup.as_ref().unwrap().named;
        assert_eq!(named["ite/0"].name, "CPU Fan");
        assert_eq!(named["ite/0"].role, Role::Cpu);

        // A fan on the front is named after its place, and is a case fan.
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        click(&mut v, x, y);
        assert_eq!(v.rig.slots[&Slot::new(Side::Front, 0)].fan, "ite/1");
        let named = &v.setup.as_ref().unwrap().named;
        assert_eq!(named["ite/1"].name, Slot::new(Side::Front, 0).name());
        assert_eq!(named["ite/1"].role, Role::Case);
        press(&mut v, RIGHT);

        // The rear, then the pump on the bottom wall: a pump is never a case fan.
        let (x, y) = at_slot(&v, Slot::new(Side::Rear, 0));
        click(&mut v, x, y);
        assert_eq!(v.rig.slots[&Slot::new(Side::Rear, 0)].fan, "ite/2");
        press(&mut v, RIGHT);
        let (x, y) = at_slot(&v, Slot::new(Side::Bottom, 0));
        click(&mut v, x, y);
        let acts = press(&mut v, RIGHT);

        // The last fan ends the setup: the rig is stored, and My Rig is shown with nothing selected.
        assert!(acts.contains(&Action::StopCalibration));
        assert!(
            acts.iter().any(|a| matches!(a, Action::SaveRig(r) if r.slots[&Slot::new(Side::Bottom, 0)].fan == "ite/3"))
        );
        assert!(v.setup.is_none());
        assert_eq!(v.panel, Panel::Rig);
        assert!(v.sel.is_none());
        assert_eq!(v.name_of("ite/1"), Slot::new(Side::Front, 0).name());
        assert_eq!(v.role_of("ite/1"), Role::Case);
        assert_eq!(v.role_of("ite/3"), Role::Unknown);
    }

    #[test]
    fn a_typed_name_survives_a_click() {
        let mut v = begun(false);
        to_which(&mut v);
        press(&mut v, CARD_NAME);
        assert!(v.name_edit.is_some());
        v.name_edit = Some("My CPU".into());
        assert!(key(&mut v, Key::Enter).is_empty());
        let (x, y) = at_slot(&v, Slot::new(Side::Cooler, 0));
        click(&mut v, x, y);
        let named = &v.setup.as_ref().unwrap().named;
        assert_eq!(named["ite/0"].name, "My CPU");
    }

    #[test]
    fn more_fans_on_one_plug_stay_on_the_same_fan() {
        let mut v = begun(false);
        to_which(&mut v);
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        assert!(click(&mut v, x, y).is_empty(), "the same fan is still asked about");
        assert_eq!(v.rig.slots[&Slot::new(Side::Front, 0)].fan, "ite/0");
        assert_eq!(v.setup.as_ref().unwrap().asking().unwrap().id, "ite/0");
        // The first of several places names it.
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 1));
        click(&mut v, x, y);
        assert_eq!(v.rig.slots[&Slot::new(Side::Front, 1)].fan, "ite/0");
        assert_eq!(v.name_of("ite/0"), "Front 1");
        // A second click takes it away again, and the last place takes its name along.
        click(&mut v, x, y);
        assert_eq!(v.rig.slots[&Slot::new(Side::Front, 1)].fan, "");
        let (x, y) = at_slot(&v, Slot::new(Side::Front, 0));
        click(&mut v, x, y);
        assert_eq!(v.name_of("ite/0"), "CPU Fan");
        let (x, y) = at_slot(&v, Slot::new(Side::Rear, 0));
        click(&mut v, x, y);
        assert_eq!(v.name_of("ite/0"), "Rear");
        assert_eq!(press(&mut v, RIGHT), vec![Action::Spin("ite/1".into(), SPIN_S)]);
    }

    #[test]
    fn a_cooler_with_two_fans_takes_two_plugs() {
        let mut v = begun(false);
        v.rig.set_count(Side::Cooler, 2);
        to_which(&mut v);
        for want in [["ite/0", "ite/0"], ["ite/0", "ite/1"]] {
            let (x, y) = at_slot(&v, Slot::new(Side::Cooler, 0));
            click(&mut v, x, y);
            assert_eq!(v.rig.cooler.plugs, want);
            press(&mut v, RIGHT);
        }
    }

    #[test]
    fn next_goes_on_without_a_link() {
        let mut v = begun(false);
        to_which(&mut v);
        assert_eq!(press(&mut v, RIGHT).last(), Some(&Action::Spin("ite/1".into(), SPIN_S)));
        assert!(v.rig.cooler.plugs.iter().all(|p| p.as_str() != "ite/0"));
        assert!(v.rig.slots.values().all(|f| f.fan != "ite/0"));
    }

    #[test]
    fn a_fan_spins_until_the_user_goes_on() {
        let mut v = begun(false);
        to_which(&mut v);
        let spin = vec![Action::Spin("ite/0".into(), SPIN_S)];
        for _ in 0..5 {
            assert!(show(&mut v, Some(Setup::Spinning { fan: "ite/0".into(), left: 50.0 })).is_empty());
            assert_eq!(show(&mut v, Some(Setup::Spinning { fan: "ite/0".into(), left: 30.0 })), spin);
        }
        // Also when it ended all the same.
        assert_eq!(show(&mut v, Some(Setup::Found(Arc::new(found())))), spin);
        assert_eq!(v.setup.as_ref().unwrap().asking().unwrap().id, "ite/0");
    }

    #[test]
    fn cancel_restores_the_rig_and_stops_a_running_spin() {
        let mut v = begun(false);
        let (rig, cfg, panel) = (v.rig.clone(), v.cfg.clone(), view().panel);
        to_pc(&mut v);
        v.rig.set_count(Side::Top, 1);
        let (x, y) = at_slot(&v, Slot::new(Side::Top, 0));
        click(&mut v, x, y);
        press(&mut v, RIGHT);
        show(&mut v, Some(Setup::Spinning { fan: "ite/0".into(), left: SPIN_S }));
        assert_eq!(press(&mut v, LEFT), vec![Action::StopCalibration, Action::DismissCalibration]);
        assert!(v.setup.is_none());
        assert_eq!(v.rig, rig);
        assert_eq!(v.cfg, cfg);
        assert_eq!(v.panel, panel);
        show(&mut v, None);
        assert!(v.sel.is_some(), "the curve tab shows a fan again");
    }

    #[test]
    fn cancel_stops_only_what_runs() {
        // Nothing runs on the first screen or on the PC.
        let mut v = begun(false);
        assert_eq!(press(&mut v, LEFT), vec![Action::DismissCalibration]);
        let mut v = begun(false);
        to_pc(&mut v);
        assert_eq!(press(&mut v, LEFT), vec![Action::DismissCalibration]);
        // The check runs.
        let mut v = begun(false);
        press(&mut v, RIGHT);
        assert_eq!(press(&mut v, RIGHT), vec![Action::StopCalibration, Action::DismissCalibration]);
        assert!(v.setup.is_none());
    }

    #[test]
    fn a_failure_at_any_step_offers_try_again_and_cancel() {
        // In the check.
        let mut v = begun(false);
        press(&mut v, RIGHT);
        show(&mut v, Some(Setup::Checking(progress())));
        show(&mut v, Some(Setup::Failed("The fan check stopped.".into())));
        assert!(v.setup_controls().iter().any(|c| c.0 == Focus::Wizard(SetupCtl::TryAgain)));
        assert!(v.setup_controls().iter().all(|c| c.0 != Focus::Wizard(SetupCtl::Next)));
        assert_eq!(press(&mut v, LEFT), vec![Action::CheckFans], "Try again starts step 1 again");
        assert!(v.setup.as_ref().unwrap().failed.is_none());

        // On the PC: the draft stays.
        let mut v = begun(false);
        to_pc(&mut v);
        v.rig.set_count(Side::Top, 1);
        show(&mut v, Some(Setup::Failed("The app stopped.".into())));
        assert!(v.rig.count(Side::Top) == 1);
        assert_eq!(press(&mut v, LEFT), vec![Action::CheckFans]);
        assert!(v.rig.count(Side::Top) == 1, "the draft of the PC stays");

        // While a fan spins.
        let mut v = begun(false);
        to_which(&mut v);
        show(&mut v, Some(Setup::Failed("The fan went quiet.".into())));
        assert!(v.setup_controls().iter().all(|c| c.0 != Focus::Wizard(SetupCtl::Next)));
        // The app has stopped it already: nothing is left to stop.
        assert_eq!(press(&mut v, RIGHT), vec![Action::DismissCalibration]);
    }

    #[test]
    fn unsaved_curve_edits_survive_the_setup() {
        let mut v = begun(false);
        v.cfg.profiles[1].fans.insert("ite/2".into(), Drive::Firmware);
        assert!(v.dirty());
        let acts = place_all(&mut v);
        assert!(v.setup.is_none());
        assert!(v.dirty(), "the curve edit is still unsaved");
        assert!(v.cfg.profiles[1].fans.contains_key("ite/2"));
        assert!(acts.iter().all(|a| !matches!(a, Action::Save(c) if c.profiles[1].fans.contains_key("ite/2"))));
    }

    #[test]
    fn stale_answers_start_nothing() {
        let mut v = begun(false);
        assert!(show(&mut v, Some(Setup::Spinning { fan: "ite/0".into(), left: 3.0 })).is_empty());
        assert!(show(&mut v, Some(Setup::Found(Arc::new(found())))).is_empty());
        assert_eq!(step(&v), Step::Ask);
    }

    #[test]
    fn the_buttons_do_not_overlap_on_any_step() {
        let v = begun(true);
        no_overlap(&v.setup_controls());
        let mut v = begun(false);
        press(&mut v, RIGHT);
        no_overlap(&v.setup_controls());
        show(&mut v, Some(Setup::Checking(progress())));
        show(&mut v, Some(Setup::Found(Arc::new(nothing_reacts()))));
        assert_eq!(step(&v), Step::NoFan);
        no_overlap(&v.setup_controls());
        let mut v = begun(false);
        to_pc(&mut v);
        no_overlap(&v.setup_controls());
        press(&mut v, RIGHT);
        show(&mut v, Some(Setup::Spinning { fan: "ite/0".into(), left: SPIN_S }));
        show(&mut v, Some(Setup::Spinning { fan: "ite/0".into(), left: 50.0 }));
        no_overlap(&v.setup_controls());
    }

    #[test]
    fn random_setup_inputs_never_panic_and_escape_leaves_no_draft() {
        let mut seed = 7u64;
        let mut next = move |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) % n
        };
        let keys = [Key::Tab, Key::BackTab, Key::Enter, Key::Space, Key::Backspace, Key::Escape];
        let mut v = begun(false);
        let mut saved = v.rig.clone();
        for n in 0..3000 {
            if v.setup.is_none() {
                v = begun(false);
                saved = v.rig.clone();
            }
            let (x, y) = (next(512) as i32, next(472) as i32);
            let input = match next(9) {
                0 => Input::Down(x, y),
                1 => Input::Up(x, y),
                2 => Input::Move(x, y),
                3 => Input::Double(x, y),
                4 => Input::Char(char::from(b'a' + next(26) as u8)),
                5 | 6 => Input::Key(keys[next(6) as usize]),
                _ => {
                    let s = match next(5) {
                        0 => None,
                        1 => Some(Setup::Checking(progress())),
                        2 => Some(Setup::Found(Arc::new(found()))),
                        3 => Some(Setup::Spinning { fan: "ite/1".into(), left: 9.0 }),
                        _ => Some(Setup::Failed("Stopped.".into())),
                    };
                    show(&mut v, s);
                    continue;
                }
            };
            let escape = matches!(input, Input::Key(Key::Escape)) && v.setup.is_some();
            v.input(input);
            if escape {
                assert!(v.setup.is_none());
                assert_eq!(v.rig, saved, "Escape at step {n} leaves no draft");
            }
            if n % 50 == 0 && v.setup.is_some() {
                let _ = v.draw();
            }
        }
    }

    /// The screens of the setup, as pictures for review: `target/rpm-setup-*.bmp`.
    #[test]
    fn pictures_for_review() {
        let shot = |name: &str, v: &View| write_bmp(&format!("target/rpm-setup-{name}.bmp"), &v.draw(), 2);

        shot("1-ask-first-start", &begun(true));
        let mut v = begun(false);
        shot("2-ask-calibrate", &v);

        press(&mut v, RIGHT);
        show(&mut v, Some(Setup::Checking(progress())));
        shot("3-look", &v);

        show(&mut v, Some(Setup::Found(Arc::new(nothing_reacts()))));
        shot("4-no-fan", &v);

        let mut v = begun(false);
        to_pc(&mut v);
        shot("5-pc", &v);

        show(
            &mut v,
            Some(Setup::Failed("The check stopped: the sensor reported too hot a CPU, so it was cancelled.".into())),
        );
        shot("6-failed-pc", &v);

        let mut v = begun(false);
        to_which(&mut v);
        shot("7-which", &v);

        v.setup.as_mut().unwrap().named.insert(
            "ite/0".into(),
            Named { name: "A fan with a very long name that goes on and on".into(), role: Role::Cpu },
        );
        shot("8-which-long-name", &v);

        let mut v = begun(false);
        to_which(&mut v);
        for i in 0..2 {
            let (x, y) = at_slot(&v, Slot::new(Side::Front, i));
            click(&mut v, x, y);
        }
        shot("9-which-placed", &v);

        show(&mut v, Some(Setup::Failed("The fan went quiet.".into())));
        shot("10-which-failed", &v);

        let mut v = begun(false);
        v.idle = true;
        shot("11-paused", &v);
    }
}
