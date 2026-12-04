//! My Rig: what the PC, the popup of a selected slot and the dropdowns do, and how they are drawn. The state is
//! `View`'s (`rig`, `slot`, `sel`). The layout follows docs/mockups/my-rig.html. Only a picture: nothing here reaches
//! the model or the curves (docs/MY-RIG.md).

use super::*;
use crate::rig::{COOLER_SIZES, Case, Place, SIZES, Side, Slot};

/// Radians per pixel of a drag, and the limits that `Scene::turn` clamps to.
const TURN_PER_PX: f32 = 0.009;
const YAW_MAX: f32 = 1.2;
const PITCH_MAX: f32 = 0.95;
/// Arrow keys turn by this much.
const KEY_TURN: f32 = 0.1;
/// Find it and Calibrate ask for this many seconds (the most that `App::spin` gives), and again when fewer than
/// `SPIN_AGAIN_S` are left. So it goes on for as long as the user wants, but not if this window hangs.
pub(super) const SPIN_S: f32 = 60.0;
pub(super) const SPIN_AGAIN_S: f32 = 40.0;
/// A press that moves further than this many pixels turns the PC. Otherwise it is a click.
const CLICK_PX: i32 = 3;
/// A fan at this many rpm pushes air at full strength (`Air::step`).
const RPM_FLOW: f32 = 1100.0;
/// The PC is left of this; the popup and the dropdowns start at `SIDE_X`.
const STAGE_W: i32 = 315;
const SIDE_X: i32 = 322;
const POPUP_W: i32 = 182;
/// Distance between two rows of the popup or the dropdowns.
const ROW_STEP: i32 = 25;

/// Every control of My Rig that can have the keyboard. `Focus::Rig` carries one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Ctl {
    /// The PC itself: arrow keys turn it.
    Stage,
    Close,
    Name,
    /// The number of fans of a cooler or the card.
    Count,
    /// A plug: the cooler's first or second, or the one of a case fan.
    Plug(u8),
    Size,
    Blows,
    Find,
    Limits,
    Remove,
    Case,
    /// Fans on one side of the case.
    Wall(Side),
    Cooler,
    Card,
    /// Show airflow.
    Flow,
    /// Clean View.
    Clean,
}

/// What a menu of My Rig sets.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum RigPick {
    Case(Case),
    /// Fans on a side. 0 is none.
    Count(Side, u8),
    /// The plug of a slot gets this fan id, or "" for none.
    Link(Slot, String),
    Size(Slot, u16),
    /// Out of the case, or in. For the cooler: towards the front.
    Blows(Slot, bool),
}

/// A cooler or the card is one slot: its fans are chosen together.
fn group(k: Slot) -> Slot {
    if k.side.is_group() { Slot::new(k.side, 0) } else { k }
}

/// The plug a popup row sets: a cooler has one per fan, a case fan has its own slot.
fn plug_slot(p: &Place, plug: u8) -> Slot {
    if p.slot.side == Side::Cooler { Slot::new(Side::Cooler, plug) } else { p.slot }
}

fn count_text(n: u8) -> String {
    match n {
        0 => "None".into(),
        1 => "1 fan".into(),
        n => format!("{n} fans"),
    }
}

impl View {
    /// Only the PC: no dropdowns and no free slots. The setup needs both.
    fn clean(&self) -> bool {
        self.rig.clean && self.setup.is_none()
    }

    /// The PC's part of the window: all of it in Clean View, until a popup needs its place.
    pub(super) fn rig_stage(&self) -> Rect {
        let s = self.stage();
        let w = if self.clean() && self.slot_place().is_none() { s.w } else { STAGE_W };
        Rect::new(s.x, s.y, w, s.h)
    }

    /// Every fan, and every free slot of the walls. The card's fans are the row of the graphics card.
    pub(super) fn places(&self) -> Vec<Place> {
        let card = self.rows.iter().find(|r| r.card()).map_or("", Row::key);
        self.rig.places(card)
    }

    /// The row that has this fan id among its fans.
    pub(super) fn row_of_fan(&self, fan: &str) -> Option<&Row> {
        self.rows.iter().find(|r| !fan.is_empty() && r.ids.iter().any(|i| i == fan))
    }

    /// Speed (rpm, as it glides) and angle (in turns) of a fan. A fan that is not on screen stands still.
    pub(super) fn spin_of(&self, fan: &str) -> (f32, f32) {
        self.row_of_fan(fan).and_then(|r| self.spins.get(r.key())).copied().unwrap_or((0.0, 0.0))
    }

    /// The slot that a list row selects: the first one linked to it.
    pub(super) fn slot_of_row(&self, key: &str) -> Option<Slot> {
        self.places()
            .into_iter()
            .find(|p| p.on && self.row_of_fan(&p.fan).is_some_and(|r| r.key() == key))
            .map(|p| group(p.slot))
    }

    /// The place of the selected slot, if it has a fan. Its popup is shown.
    pub(super) fn slot_place(&self) -> Option<Place> {
        let k = self.slot?;
        self.places().into_iter().find(|p| p.on && p.slot == k)
    }

    /// The list row of the selected slot's fan.
    pub(super) fn slot_row(&self) -> Option<Row> {
        let p = self.slot_place()?;
        self.row_of_fan(&p.fan).cloned()
    }

    /// The fan id in a plug: a cooler's own, or the fan of a case slot.
    fn plug_id(&self, p: &Place, plug: u8) -> String {
        if p.slot.side == Side::Cooler { self.rig.cooler.plugs[usize::from(plug)].clone() } else { p.fan.clone() }
    }

    fn plug_name(&self, p: &Place, plug: u8) -> String {
        let id = self.plug_id(p, plug);
        self.row_of_fan(&id).map_or("None".into(), |r| self.name_of(r.key()))
    }

    fn size_of(&self, p: &Place) -> u16 {
        if p.slot.side == Side::Cooler {
            self.rig.cooler.size
        } else {
            self.rig.slots.get(&p.slot).map_or(0, |f| f.size)
        }
    }

    fn blows_on(&self, p: &Place) -> bool {
        if p.slot.side == Side::Cooler {
            self.rig.cooler.forward
        } else {
            self.rig.slots.get(&p.slot).is_some_and(|f| f.out)
        }
    }

    /// A free slot of a wall: a + is drawn there, and a click puts a fan in.
    pub(super) fn is_free(&self, k: Slot) -> bool {
        !k.side.is_group() && !self.rig.slots.contains_key(&k)
    }

    fn is_linked(&self, id: &str) -> bool {
        self.places().iter().any(|p| p.fan == id)
    }

    /// The changes of My Rig are stored at once, except during the setup: its drafts are stored at its end.
    fn store_rig(&self) -> Vec<Action> {
        if self.setup.is_some() { vec![] } else { vec![Action::SaveRig(Box::new(self.rig.clone()))] }
    }

    /// Find it is possible for a linked fan, when rpm is not paused and not calibrating.
    fn find_on(&self) -> bool {
        self.slot_row().is_some() && !self.idle && !self.busy()
    }

    /// Rows of the popup of a slot, under its title. The name comes first.
    fn popup_rows(&self, p: &Place) -> Vec<Ctl> {
        match p.slot.side {
            Side::Card => vec![Ctl::Name, Ctl::Count],
            Side::Cooler => {
                let mut rows = vec![Ctl::Name, Ctl::Count];
                rows.extend((0..self.rig.cooler.fans).map(Ctl::Plug));
                rows.extend([Ctl::Size, Ctl::Blows]);
                rows
            }
            _ => vec![Ctl::Name, Ctl::Plug(0), Ctl::Size, Ctl::Blows],
        }
    }

    pub(super) fn popup_rect(&self, p: &Place) -> Rect {
        let stage = self.rig_stage();
        let rows = self.popup_rows(p).len() as i32;
        let h = rows * ROW_STEP + if p.slot.side.is_group() { 86 } else { 114 };
        Rect::new(SIDE_X, stage.y + ((stage.h - 44 - h) / 2).max(4), POPUP_W, h)
    }

    /// The popup's controls: close box, one per row, then Find it, Limits and (case fans only) Remove.
    fn popup_controls(&self, p: &Place) -> Vec<(Ctl, Rect)> {
        let w = self.popup_rect(p);
        let rows = self.popup_rows(p);
        let mut v = vec![(Ctl::Close, Canvas::close_box(Rect::new(w.x + 1, w.y + 1, w.w - 2, 19)).inset(-2))];
        for (i, ctl) in rows.iter().enumerate() {
            v.push((*ctl, Rect::new(w.x + 62, w.y + 26 + ROW_STEP * i as i32, 110, 21)));
        }
        // The live speed sits on the line after the rows, the buttons after that.
        let y = w.y + 26 + ROW_STEP * (rows.len() as i32 + 1);
        v.push((Ctl::Find, Rect::new(w.x + 8, y, 78, 22)));
        v.push((Ctl::Limits, Rect::new(w.x + 94, y, 78, 22)));
        if !p.slot.side.is_group() {
            v.push((Ctl::Remove, Rect::new(w.x + 8, y + 28, 164, 22)));
        }
        v
    }

    /// The dropdowns, shown when no slot is selected: case, the four walls, cooler, card.
    pub(super) fn dropdown_controls(&self) -> Vec<(Ctl, Rect)> {
        let stage = self.rig_stage();
        let y = stage.y + ((stage.h - 188) / 2).max(4);
        [
            Ctl::Case,
            Ctl::Wall(Side::Front),
            Ctl::Wall(Side::Top),
            Ctl::Wall(Side::Rear),
            Ctl::Wall(Side::Bottom),
            Ctl::Cooler,
            Ctl::Card,
        ]
        .into_iter()
        .enumerate()
        .map(|(i, c)| (c, Rect::new(SIDE_X + 74, y + ROW_STEP * i as i32, 106, 21)))
        .collect()
    }

    /// Clean View above Show airflow, at the bottom right.
    fn switches(&self) -> [(Ctl, Rect); 2] {
        let s = self.stage();
        [(Ctl::Clean, 42), (Ctl::Flow, 22)].map(|(c, up)| (c, Rect::new(400, s.y + s.h - up, 104, 18)))
    }

    /// Every control of My Rig in Tab order: the PC, then the popup or the dropdowns, then the switches.
    pub(super) fn rig_controls(&self) -> Vec<(Ctl, Rect)> {
        // Left of the switches, also where the PC has the whole width.
        let mut v = vec![(Ctl::Stage, Rect { w: STAGE_W, ..self.rig_stage() })];
        match self.slot_place() {
            Some(p) => v.extend(self.popup_controls(&p)),
            None if self.dropdowns_on() && !self.clean() => v.extend(self.dropdown_controls()),
            None => {}
        }
        // The setup has no switches.
        if self.setup.is_none() {
            v.extend(self.switches());
        }
        v
    }

    /// Whether the airflow sketch moves now. Only on My Rig, and never under the calibration panel.
    pub fn air_moves(&self) -> bool {
        self.panel == Panel::Rig && self.rig.airflow && !self.cal_active()
    }

    /// One step of the airflow sketch, from the speeds that the fans have now.
    pub(super) fn air_step(&mut self, dt: f32) {
        let flows: Vec<(Place, f32)> = self
            .places()
            .into_iter()
            .map(|p| {
                let flow = self.spin_of(&p.fan).0 / RPM_FLOW;
                (p, flow)
            })
            .collect();
        self.air.step(&self.rig, &flows, dt);
    }

    /// Sets the rig that is on disk, at start.
    pub fn set_rig(&mut self, rig: Rig) {
        self.rig = rig;
        self.air.clear();
        self.slot = None;
        self.name_edit = None;
        self.hover = None;
    }

    pub(super) fn rig_status(&self) -> String {
        let linked = self.places().iter().any(|p| p.on && !p.fan.is_empty() && p.slot.side != Side::Card);
        if self.slot_place().is_some() {
            "Configure fan settings.".into()
        } else if self.clean() {
            "Drag to turn. Click a fan to configure it.".into()
        } else if self.sel_row().is_some_and(|r| self.slot_of_row(r.key()).is_none()) {
            "Not placed yet. Click a + where this fan is.".into()
        } else if !linked {
            "Fans are not placed yet. Settings > Calibrate does it, or click a +.".into()
        } else {
            "Configure your rig. Drag to turn. Use + to add and configure fans.".into()
        }
    }

    /// Selects the slot and the row at once, as the PC's clicks and the menus do. No row: the list has none.
    pub(super) fn choose_in_rig(&mut self, row: Option<String>, slot: Option<Slot>) {
        match row {
            Some(key) => self.select(key),
            None => {
                self.sel = None;
                self.scroll();
            }
        }
        self.slot = slot.map(group);
        self.name_edit = None;
    }

    /// A press in My Rig that is not on a control of the window: a control of My Rig, a turn, or the buttons.
    /// A press inside the popup goes nowhere else.
    pub(super) fn rig_down(&mut self, x: i32, y: i32) -> Vec<Action> {
        let hit = self.rig_controls().into_iter().find(|(c, r)| *c != Ctl::Stage && r.contains(x, y));
        if let Some((ctl, _)) = hit {
            self.focus = Focus::Rig(ctl);
            return self.rig_press(ctl);
        }
        if self.slot_place().is_some_and(|p| self.popup_rect(&p).contains(x, y)) {
            return vec![];
        }
        if self.rig_stage().contains(x, y) {
            self.drag = Some(Drag::Turn { at: (x, y), angles: self.pc.borrow().angles(), moved: false });
            return vec![];
        }
        self.buttons_at(x, y)
    }

    /// The PC follows the pointer from the angles it had at the press.
    pub(super) fn rig_drag(&mut self, x: i32, y: i32, at: (i32, i32), angles: (f32, f32), moved: bool) {
        let (dx, dy) = (x - at.0, y - at.1);
        if !moved && dx * dx + dy * dy <= CLICK_PX * CLICK_PX {
            return;
        }
        self.drag = Some(Drag::Turn { at, angles, moved: true });
        let (yaw, pitch) = self.pc.borrow().angles();
        let want = (
            (angles.0 + dx as f32 * TURN_PER_PX).clamp(-YAW_MAX, YAW_MAX),
            (angles.1 + dy as f32 * TURN_PER_PX).clamp(-PITCH_MAX, PITCH_MAX),
        );
        self.pc.borrow_mut().turn(want.0 - yaw, want.1 - pitch);
    }

    /// The release of a press that did not move: a click on the PC at the press.
    pub(super) fn rig_click(&mut self, at: (i32, i32)) -> Vec<Action> {
        let hit = self.pc.borrow().pick(at.0, at.1);
        match hit {
            Some(k) if self.is_free(k) => self.rig_add(k),
            Some(k) => {
                self.rig_select(k);
                vec![]
            }
            None => {
                self.choose_in_rig(None, None);
                vec![]
            }
        }
    }

    /// A fan or a body of the PC: its slot, and its row in the list.
    fn rig_select(&mut self, k: Slot) {
        let k = group(k);
        let fan = self.places().into_iter().find(|p| p.slot == k).map(|p| p.fan).unwrap_or_default();
        let row = self.row_of_fan(&fan).map(|r| r.key().to_string());
        self.choose_in_rig(row, Some(k));
    }

    /// A click on a free + puts a fan there. The selected row's fan goes in, if nothing else has it.
    fn rig_add(&mut self, k: Slot) -> Vec<Action> {
        let spare = self.sel_row().filter(|r| !r.card() && !self.is_linked(r.key())).map(|r| r.key().to_string());
        self.rig.add(k, spare.as_deref().unwrap_or(""));
        self.choose_in_rig(spare, Some(k));
        self.store_rig()
    }

    /// The free slot under the pointer shows its +, lit.
    pub(super) fn rig_hover(&mut self, x: i32, y: i32) {
        self.hover = None;
        if self.panel == Panel::Rig && self.drag.is_none() && self.rig_stage().contains(x, y) {
            let hit = self.pc.borrow().pick(x, y);
            self.hover = hit.filter(|&k| self.is_free(k));
        }
    }

    /// Arrow keys turn the PC. Returns false for other keys.
    pub(super) fn rig_stage_key(&mut self, k: Key) -> bool {
        let (yaw, pitch) = match k {
            Key::Left => (-KEY_TURN, 0.0),
            Key::Right => (KEY_TURN, 0.0),
            Key::Up => (0.0, -KEY_TURN),
            Key::Down => (0.0, KEY_TURN),
            _ => return false,
        };
        self.pc.borrow_mut().turn(yaw, pitch);
        true
    }

    /// Enter, Space or a click on a control of My Rig.
    pub(super) fn rig_press(&mut self, ctl: Ctl) -> Vec<Action> {
        match ctl {
            Ctl::Stage => vec![],
            Ctl::Close => {
                self.choose_in_rig(None, None);
                vec![]
            }
            Ctl::Name => {
                if let Some(row) = self.slot_row() {
                    self.name_edit = Some(self.name_of(row.key()));
                }
                vec![]
            }
            Ctl::Find => self.find(),
            Ctl::Limits => self.limits(),
            Ctl::Remove => self.remove_slot(),
            Ctl::Flow => {
                self.rig.airflow = !self.rig.airflow;
                self.air.clear();
                self.store_rig()
            }
            Ctl::Clean => {
                self.rig.clean = !self.rig.clean;
                self.hover = None;
                if self.rig.clean {
                    self.choose_in_rig(None, None);
                }
                self.store_rig()
            }
            _ => {
                self.open_rig_menu(ctl);
                vec![]
            }
        }
    }

    /// On until it is clicked again: this fan at full speed, the others off.
    fn find(&mut self) -> Vec<Action> {
        if self.finding.is_some() {
            return self.stop_find();
        }
        let Some(row) = self.slot_row().filter(|_| self.find_on()) else { return vec![] };
        self.finding = Some(row.key().into());
        self.spin_seen = false;
        vec![Action::Spin(row.key().into(), SPIN_S)]
    }

    /// Ends Find it, if it is on.
    pub fn stop_find(&mut self) -> Vec<Action> {
        self.spin_seen = false;
        self.finding.take().map(|_| Action::StopCalibration).into_iter().collect()
    }

    /// Find it belongs to the popup: it ends when another fan, another tab or a calibration is shown.
    pub(super) fn leave_find(&mut self) -> Vec<Action> {
        let shown = self.panel == Panel::Rig && self.setup.is_none() && !self.busy();
        let here = shown && self.slot_row().is_some_and(|r| Some(r.key()) == self.finding.as_deref());
        if here { vec![] } else { self.stop_find() }
    }

    /// Once per update: keeps the fan at full speed while Find it is on, and notices its end. A failure is shown once.
    pub(super) fn find_update(&mut self, shown: &Option<Setup>) -> Vec<Action> {
        let Some(key) = self.finding.clone() else { return vec![] };
        match shown {
            Some(Setup::Spinning { fan, left }) if *fan == key => {
                self.spin_seen = true;
                if *left < SPIN_AGAIN_S { vec![Action::Spin(key, SPIN_S)] } else { vec![] }
            }
            Some(Setup::Failed(e)) => {
                self.finding = None;
                self.message(e);
                vec![Action::DismissCalibration]
            }
            // Something else took the fans back, such as a pause or a change of the settings.
            None | Some(Setup::Found(_)) if self.spin_seen => self.stop_find(),
            _ => vec![],
        }
    }

    fn limits(&mut self) -> Vec<Action> {
        let Some(row) = self.slot_row() else { return vec![] };
        self.sel = Some(row.key().into());
        self.open_fan_dialog(true)
    }

    fn remove_slot(&mut self) -> Vec<Action> {
        let Some(p) = self.slot_place() else { return vec![] };
        if p.slot.side.is_group() {
            return vec![];
        }
        self.rig.slots.remove(&p.slot);
        self.choose_in_rig(None, None);
        self.store_rig()
    }

    /// Writes the name of the selected fan, for all its ids. Unsaved curve edits stay unsaved.
    pub(super) fn commit_name(&mut self) -> Vec<Action> {
        let Some(text) = self.name_edit.take() else { return vec![] };
        let name = text.trim().to_string();
        let Some(row) = self.slot_row() else { return vec![] };
        if name.is_empty() || name == self.name_of(row.key()) {
            return vec![];
        }
        for f in self.cfg.fans.iter_mut().filter(|f| row.ids.contains(&f.id)) {
            f.name = name.clone();
        }
        for f in self.stored.fans.iter_mut().filter(|f| row.ids.contains(&f.id)) {
            f.name = name.clone();
        }
        vec![self.apply(), Action::Save(Box::new(self.stored.clone()))]
    }

    /// A typed character of the name. The field has the same length limit as the dialogs.
    pub(super) fn type_name(&mut self, c: char) {
        if let Some(s) = &mut self.name_edit
            && s.chars().count() < MAX_TEXT
        {
            s.push(c);
        }
    }

    /// Opens the menu of a dropdown or of a popup row, under the control.
    fn open_rig_menu(&mut self, ctl: Ctl) {
        let Some(rect) = self.rig_controls().into_iter().find(|c| c.0 == ctl).map(|c| c.1) else { return };
        let place = self.slot_place();
        let items: Vec<(String, Pick, bool)> = match (ctl, place) {
            (Ctl::Case, _) => {
                Case::ALL.iter().map(|&c| (c.name().into(), Pick::Rig(RigPick::Case(c)), c == self.rig.case)).collect()
            }
            (Ctl::Wall(side), _) => self.count_items(side, 0, self.rig.fits(side)),
            (Ctl::Cooler, _) => self.count_items(Side::Cooler, 1, 2),
            (Ctl::Card, _) => self.count_items(Side::Card, 0, 3),
            (Ctl::Count, Some(p)) if p.slot.side == Side::Cooler => self.count_items(Side::Cooler, 1, 2),
            (Ctl::Count, _) => self.count_items(Side::Card, 1, 3),
            (Ctl::Plug(i), Some(p)) => {
                let slot = plug_slot(&p, i);
                let cur = self.plug_id(&p, i);
                let mut items: Vec<(String, Pick, bool)> = self
                    .rows
                    .iter()
                    .filter(|r| !r.card())
                    .map(|r| {
                        let on = r.key() == cur;
                        (self.name_of(r.key()), Pick::Rig(RigPick::Link(slot, r.key().into())), on)
                    })
                    .collect();
                items.push(("None".into(), Pick::Rig(RigPick::Link(slot, String::new())), cur.is_empty()));
                items
            }
            (Ctl::Size, Some(p)) => {
                let cur = self.size_of(&p);
                let mut sizes = if p.slot.side == Side::Cooler { COOLER_SIZES.to_vec() } else { SIZES.to_vec() };
                // Three large ones do not fit.
                sizes.retain(|&s| s <= 120 || p.slot.side == Side::Cooler || self.rig.count(p.slot.side) < 3);
                sizes.into_iter().map(|s| (format!("{s} mm"), Pick::Rig(RigPick::Size(p.slot, s)), s == cur)).collect()
            }
            (Ctl::Blows, Some(p)) => {
                let (no, yes) =
                    if p.slot.side == Side::Cooler { ("To the rear", "To the front") } else { ("In", "Out") };
                let on = self.blows_on(&p);
                vec![
                    (no.into(), Pick::Rig(RigPick::Blows(p.slot, false)), !on),
                    (yes.into(), Pick::Rig(RigPick::Blows(p.slot, true)), on),
                ]
            }
            _ => return,
        };
        self.menu = Some(Menu::new(rect.x, rect.y + rect.h, items));
    }

    /// One item for each number of fans from `lo` to `hi`, the current one ticked.
    fn count_items(&self, side: Side, lo: u8, hi: u8) -> Vec<(String, Pick, bool)> {
        let cur = self.rig.count(side);
        (lo..=hi).map(|n| (count_text(n), Pick::Rig(RigPick::Count(side, n)), n == cur)).collect()
    }

    /// Applies what a menu of My Rig picked. Every change is stored at once.
    pub(super) fn rig_pick(&mut self, p: RigPick) -> Vec<Action> {
        match p {
            RigPick::Case(c) => {
                self.rig.set_case(c);
                self.air.clear();
            }
            RigPick::Count(side, n) => self.rig.set_count(side, n),
            RigPick::Link(k, id) => {
                self.rig.link(k, &id);
                let row = (!id.is_empty()).then_some(id);
                self.choose_in_rig(row, Some(k));
            }
            RigPick::Size(k, v) => {
                let at = self.rig.set_size(k, v);
                if self.slot == Some(k) {
                    self.slot = Some(at);
                }
            }
            RigPick::Blows(k, on) => {
                if k.side == Side::Cooler {
                    self.rig.cooler.forward = on;
                } else if let Some(f) = self.rig.slots.get_mut(&k) {
                    f.out = on;
                }
                self.air.clear();
            }
        }
        self.store_rig()
    }

    /// The whole of My Rig: the PC, then the popup or the dropdowns, then the switches.
    /// Lit: the selected slot's group, and every slot with the selected row's fan (a splitter).
    pub(super) fn lit(&self, places: &[Place]) -> Vec<bool> {
        // The setup lights the places of the fan it asks about.
        if let Some(id) = self.asked() {
            return places.iter().map(|p| p.on && p.fan == id).collect();
        }
        let sel = self.sel.as_deref();
        places
            .iter()
            .map(|p| {
                p.on && (Some(group(p.slot)) == self.slot
                    || self.row_of_fan(&p.fan).is_some_and(|r| Some(r.key()) == sel))
            })
            .collect()
    }

    pub(super) fn draw_rig(&self, c: &mut Canvas) {
        let stage = self.rig_stage();
        let places = self.places();
        let lit = self.lit(&places);
        let arrows: Vec<bool> = places
            .iter()
            .map(|p| {
                p.on && Some(group(p.slot)) == self.slot
                    && (p.slot.side != Side::Cooler || p.slot.i + 1 == self.rig.cooler.fans)
            })
            .collect();
        let turns: Vec<f32> = places.iter().map(|p| self.spin_of(&p.fan).1).collect();
        let air = if self.rig.airflow && self.setup.is_none() { self.air.lines() } else { Vec::new() };
        let look = Look {
            rig: &self.rig,
            places: &places,
            turns: &turns,
            lit: &lit,
            arrows: &arrows,
            hover: self.hover,
            plus: !self.clean(),
            air: &air,
        };
        self.pc.borrow_mut().draw(c, stage, &look);
        if self.focus == Focus::Rig(Ctl::Stage) {
            c.dotted(stage.inset(2), Ink::Black);
        }
        match self.slot_place() {
            Some(p) if self.setup.is_none() => {
                // The line from the part to the popup, and a dot on the part.
                let w = self.popup_rect(&p);
                let (ax, ay) = self.pc.borrow().on_screen(p.pos);
                for d in [0, 1] {
                    c.line((ax, ay + d), (SIDE_X, w.y + 34 + d));
                }
                for dy in -3..=3 {
                    for dx in -3..=3 {
                        let d = dx * dx + dy * dy;
                        if d < 12 {
                            c.fill(Rect::new(ax + dx, ay + dy, 1, 1), if d < 5 { Ink::Black } else { Ink::White });
                        }
                    }
                }
                self.draw_popup(c, &p);
            }
            None if self.dropdowns_on() && !self.clean() => self.draw_dropdowns(c),
            _ => {}
        }
        if self.setup.is_none() {
            for (ctl, at) in self.switches() {
                let (text, on) = match ctl {
                    Ctl::Flow => ("Show airflow", self.rig.airflow),
                    _ => ("Clean View", self.rig.clean),
                };
                c.check(at, text, on, self.focus == Focus::Rig(ctl));
            }
        }
    }

    fn draw_popup(&self, c: &mut Canvas, p: &Place) {
        let w = self.popup_rect(p);
        let f = self.focus;
        let focus = |ctl: Ctl| f == Focus::Rig(ctl);
        c.panel(w);
        c.title_bar(Rect::new(w.x + 1, w.y + 1, w.w - 2, 19), &p.slot.name(), true);
        let row = self.slot_row();
        let rows = self.popup_rows(p);
        for (i, ctl) in rows.iter().enumerate() {
            let y = w.y + 26 + ROW_STEP * i as i32;
            let label = match ctl {
                Ctl::Name => "Name",
                Ctl::Count => "Fans",
                Ctl::Plug(_) if p.slot.side == Side::Cooler && self.rig.cooler.fans > 1 => {
                    if *ctl == Ctl::Plug(0) {
                        "Plug 1"
                    } else {
                        "Plug 2"
                    }
                }
                Ctl::Plug(_) => "Plug",
                Ctl::Size => "Size",
                _ => "Blows",
            };
            c.text_in(Rect::new(w.x + 8, y, 54, 20), label, Align::Left);
            let r = Rect::new(w.x + 62, y, 110, 21);
            match *ctl {
                Ctl::Name => match (&self.name_edit, &row) {
                    (Some(text), _) => c.field(r, text, Some(text.chars().count())),
                    (None, Some(row)) => c.field(r, &self.name_of(row.key()), None),
                    (None, None) => c.text_in(r, "not linked", Align::Left),
                },
                Ctl::Count => c.popup(r, &count_text(self.rig.count(p.slot.side)), focus(*ctl)),
                Ctl::Plug(i) => c.popup(r, &self.plug_name(p, i), focus(*ctl)),
                Ctl::Size => c.popup(r, &format!("{} mm", self.size_of(p)), focus(*ctl)),
                _ => {
                    let text = match (p.slot.side == Side::Cooler, self.blows_on(p)) {
                        (true, true) => "To the front",
                        (true, false) => "To the rear",
                        (false, true) => "Out",
                        (false, false) => "In",
                    };
                    c.popup(r, text, focus(*ctl));
                }
            }
            if focus(*ctl) && *ctl == Ctl::Name {
                c.dotted(r.inset(-2), Ink::Black);
            }
        }
        let y = w.y + 26 + ROW_STEP * rows.len() as i32;
        let speed = match &row {
            Some(r) => format!("{}   {}", rpm_text(r.rpm), duty_text(r)),
            None => "Speed unknown".into(),
        };
        c.text_in(Rect::new(w.x + 8, y, 164, 20), &speed, Align::Left);
        let y = y + ROW_STEP;
        let button = |ctl: Ctl, disabled: bool| Button { focus: focus(ctl), disabled, ..Button::default() };
        let find = Button { pressed: self.finding.is_some(), ..button(Ctl::Find, !self.find_on()) };
        c.button(Rect::new(w.x + 8, y, 78, 22), "Find it", find);
        c.button(Rect::new(w.x + 94, y, 78, 22), "Limits", button(Ctl::Limits, row.is_none()));
        if !p.slot.side.is_group() {
            c.button(Rect::new(w.x + 8, y + 28, 164, 22), "Remove this fan", button(Ctl::Remove, false));
        }
    }

    fn draw_dropdowns(&self, c: &mut Canvas) {
        for (ctl, r) in self.dropdown_controls() {
            let (label, value) = match ctl {
                Ctl::Case => ("Case", self.rig.case.name().to_string()),
                Ctl::Wall(side) => (side.name(), count_text(self.rig.count(side))),
                Ctl::Cooler => ("Cooler", count_text(self.rig.cooler.fans)),
                _ => ("GPU", count_text(self.rig.card_fans)),
            };
            c.text_in(Rect::new(SIDE_X, r.y, 70, 21), label, Align::Left);
            c.popup(r, &value, self.focus == Focus::Rig(ctl));
        }
    }

    /// The footer line while Find it is on.
    pub(super) fn spin_status(&self) -> Option<String> {
        self.finding.as_ref().map(|k| format!("{} runs at 100%. The others are off.", self.name_of(k)))
    }
}
