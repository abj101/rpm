//! The main window without Windows: layout, state, editing and drawing. `ui.rs` feeds it input and shows the canvas.
#![allow(dead_code)] // until ui.rs uses it

use super::draw::Canvas;
use crate::{app::Shared, config::Config, model::Model};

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
    Calibrate,
    /// Close the window; rpm goes on in the tray.
    Close,
    /// Drag the window by its title bar from here on.
    MoveWindow,
}

pub struct View {}

impl View {
    /// `cfg` is what is stored. Fans that it does not list yet are added from the first snapshot
    /// with a guessed role, and stay under firmware control until the user changes that.
    pub fn new(_cfg: Config, _model: Option<Model>) -> Self {
        todo!()
    }
    /// New readings, once per second. Must not disturb what the user is doing.
    pub fn update(&mut self, _s: &Shared) {
        todo!()
    }
    pub fn input(&mut self, _i: Input) -> Vec<Action> {
        todo!()
    }
    /// The whole window, always `WIDTH` x `HEIGHT`.
    pub fn draw(&self) -> Canvas {
        todo!()
    }
    /// The last save failed, or another message for the user. Shown until dismissed.
    pub fn message(&mut self, _text: &str) {
        todo!()
    }
    /// Window scale chosen by the user, 1 or 2.
    pub fn scale(&self) -> i32 {
        todo!()
    }
}
