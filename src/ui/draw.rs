//! One-bit drawing in the System 6 style (docs/PLAN.md section 8). Pure code: no window, no GDI.
#![allow(dead_code)] // until the main window uses it

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ink {
    Black,
    White,
    /// 50% checkerboard `AA 55`, aligned to the canvas.
    Grey,
    /// 25%
    Light,
    /// 75%
    Dark,
    /// Diagonal lines, for avoid bands.
    Hatch,
    /// Swaps black and white.
    Invert,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Align {
    Left,
    Centre,
    Right,
}

/// One byte per pixel, 0 white, 1 black. Drawing outside is clipped, never a panic.
#[derive(Clone)]
pub struct Canvas {
    pub w: i32,
    pub h: i32,
    pub px: Vec<u8>,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.w && y < self.y + self.h
    }
    pub fn inset(&self, d: i32) -> Self {
        Self::new(self.x + d, self.y + d, self.w - 2 * d, self.h - 2 * d)
    }
}

impl Canvas {
    pub fn new(_w: i32, _h: i32) -> Self {
        todo!()
    }
    pub fn fill(&mut self, _r: Rect, _ink: Ink) {
        todo!()
    }
    /// 1 px outline.
    pub fn frame(&mut self, _r: Rect) {
        todo!()
    }
    pub fn line(&mut self, _a: (i32, i32), _b: (i32, i32)) {
        todo!()
    }
    /// Baseline-free: `y` is the top of the 16 px line. Returns the width.
    pub fn text(&mut self, _x: i32, _y: i32, _s: &str) -> i32 {
        todo!()
    }
    /// Vertically centred, cut with an ellipsis if too long.
    pub fn text_in(&mut self, _r: Rect, _s: &str, _align: Align) {
        todo!()
    }
    /// White body, 1 px border, hard shadow right and below inside `r`.
    pub fn panel(&mut self, _r: Rect) {
        todo!()
    }
    /// Striped when active. Draws the close box, see `close_box`.
    pub fn title_bar(&mut self, _r: Rect, _title: &str, _active: bool) {
        todo!()
    }
    pub fn close_box(_title_bar: Rect) -> Rect {
        todo!()
    }
    /// Round-rect button. `default` adds the 3 px ring outside `r`, `focus` a dotted inner outline.
    pub fn button(&mut self, _r: Rect, _label: &str, _state: Button) {
        todo!()
    }
    pub fn check(&mut self, _r: Rect, _label: &str, _on: bool, _focus: bool) {
        todo!()
    }
    pub fn radio(&mut self, _r: Rect, _label: &str, _on: bool, _focus: bool) {
        todo!()
    }
    /// Closed pop-up menu with a small down arrow and shadow.
    pub fn popup(&mut self, _r: Rect, _value: &str, _focus: bool) {
        todo!()
    }
    /// Open menu: one 18 px row per item, `hot` inverted, `tick` marked.
    pub fn menu(&mut self, _r: Rect, _items: &[&str], _hot: Option<usize>, _tick: Option<usize>) {
        todo!()
    }
    /// Dark dither for `value`, light for the rest, as in "About the Macintosh Finder". Both 0-1.
    pub fn bar(&mut self, _r: Rect, _value: f32) {
        todo!()
    }
    /// Horizontal slider, 0-1.
    pub fn slider(&mut self, _r: Rect, _value: f32, _focus: bool) {
        todo!()
    }
    /// Text box with an optional caret after `caret` characters.
    pub fn field(&mut self, _r: Rect, _text: &str, _caret: Option<usize>) {
        todo!()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Button {
    pub default: bool,
    pub focus: bool,
    pub pressed: bool,
    /// Grey label.
    pub disabled: bool,
}

pub fn text_width(_s: &str) -> i32 {
    todo!()
}
