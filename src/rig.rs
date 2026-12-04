//! What the user's PC looks like, for the My Rig tab (docs/MY-RIG.md). Only a picture: nothing here reaches the model
//! or the curves. Kept in its own file, because older versions refuse a config with fields they do not know.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path};

/// Case fans, in mm.
pub const SIZES: [u16; 4] = [80, 92, 120, 140];
/// Fans on the CPU cooler.
pub const COOLER_SIZES: [u16; 3] = [92, 120, 140];
/// Half the thickness of a fan.
pub const HALF: f32 = 12.5;
/// The card goes this far down from `Rig::card_y`: two slots and a bit.
const CARD_DOWN: f32 = 30.0;

/// Millimetres from the middle of the case: +x is the front, +y the top, +z the open side.
pub type V3 = [f32; 3];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Case {
    Itx,
    Matx,
    Atx,
}

impl Case {
    pub const ALL: [Self; 3] = [Self::Itx, Self::Matx, Self::Atx];

    pub fn name(self) -> &'static str {
        match self {
            Self::Itx => "Mini-ITX",
            Self::Matx => "Micro-ATX",
            Self::Atx => "ATX",
        }
    }

    /// Length, height and width in mm. ATX is after the NZXT H6 Flow (415 long, 435 high), and Micro-ATX after
    /// its smaller sister, the H3 Flow (389 long, 400 high with its feet), shortened to the user's taste.
    pub fn dims(self) -> V3 {
        match self {
            Self::Itx => [335.0, 320.0, 200.0],
            Self::Matx => [355.0, 380.0, 220.0],
            Self::Atx => [415.0, 440.0, 225.0],
        }
    }

    /// How many fans fit on this side of the case, up to 120 mm. See `Rig::fits`.
    fn fits(self, side: Side) -> u8 {
        match side {
            Side::Rear => 1,
            Side::Cooler => 2,
            Side::Card => 3,
            _ if self == Self::Atx => 3,
            _ => 2,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Side {
    Front,
    Top,
    Rear,
    Bottom,
    Cooler,
    Card,
}

impl Side {
    /// The sides of the case, where each fan is chosen on its own.
    pub const WALLS: [Self; 4] = [Self::Front, Self::Top, Self::Rear, Self::Bottom];

    pub fn name(self) -> &'static str {
        match self {
            Self::Front => "Front",
            Self::Top => "Top",
            Self::Rear => "Rear",
            Self::Bottom => "Bottom",
            Self::Cooler => "CPU cooler",
            Self::Card => "GPU",
        }
    }

    /// The cooler and the card are one thing each: all their fans are chosen together.
    pub fn is_group(self) -> bool {
        matches!(self, Self::Cooler | Self::Card)
    }
}

/// A place for a fan. Front slots count from the top, top and bottom slots from the rear.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Slot {
    pub side: Side,
    pub i: u8,
}

impl Slot {
    pub const fn new(side: Side, i: u8) -> Self {
        Self { side, i }
    }

    /// "Front 1", "Rear", "CPU cooler".
    pub fn name(self) -> String {
        match self.side {
            Side::Front | Side::Top | Side::Bottom => format!("{} {}", self.side.name(), self.i + 1),
            s => s.name().into(),
        }
    }
}

impl From<Slot> for String {
    fn from(s: Slot) -> Self {
        format!("{}{}", s.side.name().to_lowercase(), s.i)
    }
}

impl TryFrom<String> for Slot {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        let all = Side::WALLS.into_iter().flat_map(|side| (0..3).map(move |i| Self::new(side, i)));
        all.into_iter().find(|&k| String::from(k) == s).ok_or(format!("unknown slot {s}"))
    }
}

/// A fan in a wall of the case.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CaseFan {
    pub size: u16,
    /// Blows out of the case.
    pub out: bool,
    /// `config::FanCfg::id` of the plug it hangs on. Empty if rpm does not see it. Several fans may share one plug.
    #[serde(default)]
    pub fan: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cooler {
    /// 1 or 2.
    pub fans: u8,
    pub size: u16,
    /// Blows towards the front of the case instead of the rear.
    pub forward: bool,
    /// As `CaseFan::fan`.
    #[serde(default)]
    pub plugs: [String; 2],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rig {
    pub version: u32,
    pub case: Case,
    /// Show the airflow sketch.
    pub airflow: bool,
    /// Clean View: only the PC, without the dropdowns and the free slots.
    #[serde(default)]
    pub clean: bool,
    /// Fans of the graphics card, 0 to 3. 0 is no card.
    pub card_fans: u8,
    pub cooler: Cooler,
    #[serde(default)]
    pub slots: BTreeMap<Slot, CaseFan>,
}

/// Where a fan is, or could be.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub slot: Slot,
    pub pos: V3,
    /// Where its air goes, length 1, along one axis.
    pub dir: V3,
    /// mm
    pub size: f32,
    /// There is a fan. Only walls have places without one.
    pub on: bool,
    /// Id of its plug, empty if not known.
    pub fan: String,
}

/// The big parts, as two opposite corners.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Parts {
    pub board: [V3; 2],
    /// Fins of the CPU cooler.
    pub cooler: [V3; 2],
    /// M.2, right below the CPU.
    pub ssd: [V3; 2],
    pub card: Option<[V3; 2]>,
}

impl Default for Rig {
    /// A common PC: two fans in, one out.
    fn default() -> Self {
        let mut r = Self {
            version: 1,
            case: Case::Atx,
            airflow: true,
            clean: false,
            card_fans: 2,
            cooler: Cooler { fans: 1, size: 120, forward: false, plugs: Default::default() },
            slots: BTreeMap::new(),
        };
        r.set_count(Side::Front, 2);
        r.set_count(Side::Rear, 1);
        r
    }
}

impl Rig {
    /// `None` if there is no file yet. A broken file is an error, so it is never silently overwritten.
    pub fn load(path: &Path) -> Result<Option<Self>, String> {
        let text = match fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.to_string()),
        };
        let mut r: Self = toml::from_str(&text).map_err(|e| e.to_string())?;
        r.settle();
        r.check()?;
        Ok(Some(r))
    }

    /// Writes a temp file, then swaps.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        self.check()?;
        let text = toml::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, text).and_then(|()| fs::rename(&tmp, path)).map_err(|e| e.to_string())
    }

    pub fn check(&self) -> Result<(), String> {
        if self.version != 1 {
            return Err(format!("unknown version {}", self.version));
        }
        if self.card_fans > 3 || !(1..=2).contains(&self.cooler.fans) || !COOLER_SIZES.contains(&self.cooler.size) {
            return Err("impossible cooler or graphics card".into());
        }
        for (k, f) in &self.slots {
            if k.i >= self.fits(k.side) || !SIZES.contains(&f.size) {
                return Err(format!("impossible fan at {}", k.name()));
            }
        }
        Ok(())
    }

    /// Fans that do not fit into the new case are taken out.
    pub fn set_case(&mut self, case: Case) {
        self.case = case;
        self.settle();
    }

    /// How many fans fit on this side: two of 140 mm take the room of three of 120 mm.
    pub fn fits(&self, side: Side) -> u8 {
        let large = self.slots.iter().any(|(k, f)| k.side == side && f.size > 120);
        self.case.fits(side).min(if large && !side.is_group() { 2 } else { 3 })
    }

    /// Whether a fan of 140 mm could be here: not at the rear, and not as one of three.
    pub fn takes_large(&self, side: Side) -> bool {
        side == Side::Cooler || (side != Side::Rear && self.count(side) < 3)
    }

    /// Sets the size of a fan. Returns its slot, as it may have moved up when a third slot went away.
    pub fn set_size(&mut self, k: Slot, size: u16) -> Slot {
        if k.side == Side::Cooler {
            self.cooler.size = size;
            return k;
        }
        let third = Slot::new(k.side, 2);
        let had = self.slots.contains_key(&third);
        if let Some(f) = self.slots.get_mut(&k) {
            f.size = size;
        }
        self.settle();
        let moved = had && !self.slots.contains_key(&third);
        Slot { i: k.i.saturating_sub(moved.into()), ..k }
    }

    /// Makes the fans of each side fit: three are 120 mm at most, two next to a large one have no gap, and a smaller case
    /// has no third.
    fn settle(&mut self) {
        // No room for more next to the ports.
        if let Some(f) = self.slots.get_mut(&Slot::new(Side::Rear, 0)) {
            f.size = f.size.min(120);
        }
        for side in Side::WALLS {
            let [a, b, c] = [0, 1, 2].map(|i| Slot::new(side, i));
            if self.fits(side) == 3 || !self.slots.contains_key(&c) {
                continue;
            }
            if self.count(side) == 3 && self.case.fits(side) < 3 {
                self.slots.remove(&c);
            } else if self.count(side) == 3 {
                self.slots.iter_mut().filter(|(k, _)| k.side == side).for_each(|(_, f)| f.size = f.size.min(120));
            } else if let Some(f) = self.slots.remove(&c) {
                if let Some(f) = self.slots.remove(&b) {
                    self.slots.insert(a, f);
                }
                self.slots.insert(b, f);
            }
        }
    }

    pub fn count(&self, side: Side) -> u8 {
        match side {
            Side::Cooler => self.cooler.fans,
            Side::Card => self.card_fans,
            _ => self.slots.keys().filter(|k| k.side == side).count() as u8,
        }
    }

    /// Fills the first free slots of a side, or empties the last ones. The other fans stay where they are.
    pub fn set_count(&mut self, side: Side, n: u8) {
        match side {
            Side::Cooler => {
                self.cooler.fans = n.clamp(1, 2);
                if self.cooler.plugs[1].is_empty() {
                    self.cooler.plugs[1] = self.cooler.plugs[0].clone();
                }
            }
            Side::Card => self.card_fans = n.min(3),
            _ => {
                let all: Vec<Slot> = (0..self.fits(side)).map(|i| Slot::new(side, i)).collect();
                for &k in &all {
                    if self.count(side) < n && !self.slots.contains_key(&k) {
                        self.add(k, "");
                    }
                }
                for k in all.iter().rev() {
                    if self.count(side) > n {
                        self.slots.remove(k);
                    }
                }
            }
        }
    }

    /// Puts a fan into exactly this slot, if it is free. Top and rear fans blow out, as warm air rises.
    pub fn add(&mut self, k: Slot, fan: &str) {
        if !k.side.is_group() && k.i < self.fits(k.side) {
            let out = matches!(k.side, Side::Top | Side::Rear);
            self.slots.entry(k).or_insert(CaseFan { size: 120, out, fan: fan.into() });
        }
    }

    /// Ties the fan in this slot to a plug, or to none. Does nothing for an empty slot and for the card, whose fans are
    /// always the card's.
    pub fn link(&mut self, k: Slot, fan: &str) {
        if k.side == Side::Cooler {
            // Two fans on a cooler mostly share a plug.
            let [a, b] = &mut self.cooler.plugs;
            if k.i == 1 {
                *b = fan.into();
            } else {
                if b.is_empty() || a == b {
                    *b = fan.into();
                }
                *a = fan.into();
            }
        } else if let Some(f) = self.slots.get_mut(&k) {
            f.fan = fan.into();
        }
    }

    /// What the fans on this plug are called: their places. `None` if it has none. No two plugs get the same name.
    pub fn name_of(&self, fan: &str) -> Option<String> {
        let mut names = Vec::new();
        let plugs = &self.cooler.plugs[..usize::from(self.cooler.fans.min(2))];
        if let Some(i) = plugs.iter().position(|p| p == fan) {
            let shared = plugs.iter().all(|p| p == fan);
            names.push(if shared { "CPU cooler".into() } else { format!("CPU cooler {}", i + 1) });
        }
        for side in Side::WALLS {
            let on: Vec<Slot> =
                self.slots.iter().filter(|(k, f)| k.side == side && f.fan == fan).map(|s| *s.0).collect();
            match on.as_slice() {
                [] => {}
                [k] => names.push(k.name()),
                // "Front 1-3", or "Front 1+3" with another one in between.
                [a, .., b] => {
                    let to = if usize::from(b.i - a.i) + 1 == on.len() { '-' } else { '+' };
                    names.push(format!("{}{to}{}", a.name(), b.i + 1));
                }
            }
        }
        (!fan.is_empty() && !names.is_empty()).then(|| names.join(", "))
    }

    /// No slot is tied to a plug any more.
    pub fn unlink_all(&mut self) {
        self.cooler.plugs = Default::default();
        self.slots.values_mut().for_each(|f| f.fan.clear());
    }

    pub fn parts(&self) -> Parts {
        let [l, _, w] = self.case.dims().map(|v| v / 2.0);
        // Real sizes, as everything here.
        let board = match self.case {
            Case::Itx => [170.0, 170.0],
            Case::Matx => [244.0, 244.0],
            Case::Atx => [244.0, 305.0],
        };
        let top = self.board_top();
        let [x, y, z] = self.cpu();
        let half = f32::from(self.cooler.size) / 2.0;
        let gy = self.card_y();
        Parts {
            board: [[-l + 6.0, top - board[1], -w + 4.0], [-l + 6.0 + board[0], top, -w + 10.0]],
            cooler: [[x - 24.0, y - half, z - 58.0], [x + 24.0, y + half, z + 60.0]],
            ssd: [[x - 52.0, gy + 26.0, -w + 10.0], [x + 28.0, gy + 48.0, -w + 14.0]],
            // From the back of the case, where its ports are.
            card: (self.card_fans > 0).then(|| {
                [[-l + 1.0, gy - CARD_DOWN, -w + 12.0], [-l + 14.0 + self.card_length(), gy + 20.0, -w + 140.0]]
            }),
        }
    }

    /// Every fan, and every free slot in the walls. `card` is the id of the graphics card's fans.
    pub fn places(&self, card: &str) -> Vec<Place> {
        let [l, h, w] = self.case.dims().map(|v| v / 2.0);
        let mut out = Vec::new();
        for side in Side::WALLS {
            let n = self.fits(side);
            let slot = |i| self.slots.get(&Slot::new(side, i));
            let size = |i| slot(i).map_or(120.0, |f| f32::from(f.size));
            let pitch = (0..n).map(size).fold(0.0, f32::max) + 5.0;
            for i in 0..n {
                let along = (f32::from(i) - f32::from(n - 1) / 2.0) * pitch;
                let wall = HALF + 4.5;
                let (pos, inwards) = match side {
                    Side::Front => ([l - wall, -along, 0.0], [-1.0, 0.0, 0.0]),
                    Side::Top => ([along, h - wall, 0.0], [0.0, -1.0, 0.0]),
                    // From the rear on.
                    Side::Bottom => ([-l + 2.0 + pitch * (f32::from(i) + 0.5), -h + wall, 0.0], [0.0, 1.0, 0.0]),
                    // Next to the ports of the board.
                    _ => ([-l + wall, self.cpu()[1], w - 78.0], [1.0, 0.0, 0.0]),
                };
                let f = slot(i);
                let blows_out = f.map_or(matches!(side, Side::Top | Side::Rear), |f| f.out);
                out.push(Place {
                    slot: Slot::new(side, i),
                    pos,
                    dir: if blows_out { inwards.map(|v| 0.0 - v) } else { inwards },
                    size: size(i),
                    on: f.is_some(),
                    fan: f.map_or(String::new(), |f| f.fan.clone()),
                });
            }
        }
        let [x, y, z] = self.cpu();
        let d = if self.cooler.forward { 1.0 } else { -1.0 };
        for i in 0..self.cooler.fans {
            // The first one pushes, the second one pulls.
            let side = if i == 0 { -d } else { d };
            out.push(Place {
                slot: Slot::new(Side::Cooler, i),
                pos: [x + side * 38.0, y, z],
                dir: [d, 0.0, 0.0],
                size: self.cooler.size.into(),
                on: true,
                fan: self.cooler.plugs[usize::from(i)].clone(),
            });
        }
        for i in 0..self.card_fans {
            let each = self.card_length() / f32::from(self.card_fans);
            out.push(Place {
                slot: Slot::new(Side::Card, i),
                // Sunk into the card: the side that takes in air is level with its bottom.
                pos: [-l + 10.0 + each * (f32::from(i) + 0.5), self.card_y() - CARD_DOWN + HALF - 0.5, -w + 76.0],
                dir: [0.0, 1.0, 0.0],
                size: (each - 4.0).min(104.0),
                on: true,
                fan: card.into(),
            });
        }
        out
    }

    /// Space above the board, as for a radiator.
    fn board_top(&self) -> f32 {
        self.case.dims()[1] / 2.0 - if self.case == Case::Itx { 40.0 } else { 52.0 }
    }

    /// Middle of the cooler. On every board the CPU is about as far from the top and the rear.
    fn cpu(&self) -> V3 {
        let [l, _, w] = self.case.dims().map(|v| v / 2.0);
        [-l + if self.case == Case::Itx { 98.0 } else { 124.0 }, self.board_top() - 80.0, -w + 114.0]
    }

    /// Middle of the card's first slot. The first slot of an ATX board is above it.
    pub fn card_y(&self) -> f32 {
        self.board_top() - if self.case == Case::Atx { 202.0 } else { 182.0 }
    }

    fn card_length(&self) -> f32 {
        [0.0, 160.0, 230.0, 290.0][usize::from(self.card_fans.min(3))]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fans_are_named_after_their_places() {
        let mut r = Rig::default();
        r.set_count(Side::Front, 3);
        r.set_count(Side::Cooler, 2);
        assert_eq!((r.name_of("a"), r.name_of("")), (None, None));
        let front = |i| Slot::new(Side::Front, i);
        r.link(front(0), "a");
        assert_eq!(r.name_of("a").unwrap(), "Front 1");
        r.link(front(2), "a");
        assert_eq!(r.name_of("a").unwrap(), "Front 1+3");
        r.link(front(1), "a");
        assert_eq!(r.name_of("a").unwrap(), "Front 1-3");
        r.link(Slot::new(Side::Rear, 0), "a");
        assert_eq!(r.name_of("a").unwrap(), "Front 1-3, Rear");
        r.link(Slot::new(Side::Cooler, 0), "b");
        assert_eq!(r.name_of("b").unwrap(), "CPU cooler");
        r.link(Slot::new(Side::Cooler, 1), "c");
        assert_eq!((r.name_of("b").unwrap(), r.name_of("c").unwrap()), ("CPU cooler 1".into(), "CPU cooler 2".into()));
        // Its second plug does not count once it has one fan.
        r.set_count(Side::Cooler, 1);
        assert_eq!(r.name_of("c"), None);
    }

    #[test]
    fn everything_is_inside_every_case() {
        for case in Case::ALL {
            for size in SIZES {
                for n in 0..=3 {
                    let mut r = Rig { case, ..Rig::default() };
                    r.set_case(case);
                    for s in Side::WALLS {
                        r.set_count(s, n);
                        assert_eq!(r.count(s), n.min(case.fits(s)));
                    }
                    r.slots.values_mut().for_each(|f| f.size = size);
                    r.settle();
                    r.set_count(Side::Cooler, n);
                    r.set_count(Side::Card, n);
                    r.cooler.size = size.max(92);
                    r.check().unwrap();
                    let half = case.dims().map(|v| v / 2.0);
                    let p = r.parts();
                    let corners = [Some(p.board), Some(p.cooler), p.card].into_iter().flatten().flatten();
                    let fans = r.places("card").into_iter().flat_map(|p| {
                        let reach = p.dir.map(|d| if d == 0.0 { p.size / 2.0 } else { HALF });
                        [0, 1].map(|s| [0, 1, 2].map(|i| p.pos[i] + reach[i] * (s * 2 - 1) as f32))
                    });
                    for c in corners.chain(fans) {
                        assert!((0..3).all(|i| c[i].abs() <= half[i]), "{case:?} {size} {n}: {c:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn adding_and_removing_moves_no_other_fan() {
        let mut r = Rig::default();
        r.add(Slot::new(Side::Bottom, 2), "ite/2");
        assert_eq!(r.slots[&Slot::new(Side::Bottom, 2)].fan, "ite/2");
        assert_eq!(r.count(Side::Bottom), 1);
        r.set_count(Side::Bottom, 2);
        assert_eq!(r.slots[&Slot::new(Side::Bottom, 2)].fan, "ite/2");
        r.slots.remove(&Slot::new(Side::Front, 0));
        assert!(r.slots.contains_key(&Slot::new(Side::Front, 1)));
        // Not over a fan that is there, and not where none fits.
        r.add(Slot::new(Side::Bottom, 2), "ite/9");
        r.add(Slot::new(Side::Rear, 1), "ite/9");
        assert!(r.slots.values().all(|f| f.fan != "ite/9"));
        r.set_case(Case::Itx);
        assert!(!r.slots.contains_key(&Slot::new(Side::Bottom, 2)));
        r.check().unwrap();
        // Two fans with a gap both stay in a smaller case.
        let mut r = Rig::default();
        r.add(Slot::new(Side::Top, 0), "ite/1");
        r.add(Slot::new(Side::Top, 2), "ite/2");
        r.set_case(Case::Matx);
        assert_eq!(r.slots[&Slot::new(Side::Top, 1)].fan, "ite/2");
        r.check().unwrap();
    }

    #[test]
    fn two_large_fans_take_the_room_of_three() {
        let mut r = Rig::default();
        let [a, b, c] = [0, 1, 2].map(|i| Slot::new(Side::Front, i));
        r.set_count(Side::Front, 3);
        r.link(c, "ite/2");
        // Three stay three.
        assert_eq!(r.set_size(c, 140), c);
        assert_eq!((r.slots[&c].size, r.fits(Side::Front)), (120, 3));
        // The last of two moves up and keeps its plug.
        r.slots.remove(&b);
        assert_eq!(r.set_size(c, 140), b);
        assert_eq!((r.slots[&b].size, r.slots[&b].fan.as_str(), r.fits(Side::Front)), (140, "ite/2", 2));
        assert_eq!(r.places("").iter().filter(|p| p.slot.side == Side::Front).count(), 2);
        r.add(c, "");
        assert!(!r.slots.contains_key(&c));
        r.slots.remove(&a);
        assert_eq!(r.set_size(b, 120), b);
        assert_eq!(r.fits(Side::Front), 3);
        let rear = Slot::new(Side::Rear, 0);
        r.set_size(rear, 140);
        assert_eq!(r.slots[&rear].size, 120);
        r.check().unwrap();
    }

    #[test]
    fn cooler_fans_share_a_plug_until_told_otherwise() {
        let mut r = Rig::default();
        let [a, b] = [0, 1].map(|i| Slot::new(Side::Cooler, i));
        r.link(a, "ite/0");
        r.set_count(Side::Cooler, 2);
        assert_eq!(r.cooler.plugs, ["ite/0", "ite/0"]);
        r.link(b, "ite/5");
        r.link(a, "ite/1");
        assert_eq!(r.cooler.plugs, ["ite/1", "ite/5"]);
    }

    #[test]
    fn file_round_trip_and_broken_files() {
        let dir = std::env::temp_dir().join(format!("rpm-rig-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rig.toml");
        assert_eq!(Rig::load(&path), Ok(None));
        let mut r = Rig::default();
        r.add(Slot::new(Side::Top, 1), "ite/3");
        r.save(&path).unwrap();
        r.save(&path).unwrap(); // over an old one
        assert_eq!(Rig::load(&path), Ok(Some(r.clone())));
        for (a, b) in [("top1", "top7"), ("version = 1", "version = 2"), ("size = 120", "size = 7")] {
            let text = fs::read_to_string(&path).unwrap().replace(a, b);
            fs::write(dir.join("bad.toml"), text).unwrap();
            assert!(Rig::load(&dir.join("bad.toml")).is_err(), "{b}");
        }
        fs::remove_dir_all(&dir).unwrap();
    }
}
