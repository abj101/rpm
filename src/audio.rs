//! Raw microphone capture through WASAPI. Audio stays in memory and is never written to disk.
#![allow(dead_code)] // until calibration uses it

use crate::hw::Res;

#[derive(Clone, Debug, PartialEq)]
pub struct Mic {
    /// WASAPI endpoint id.
    pub id: String,
    pub name: String,
    pub default: bool,
    /// The endpoint says it can deliver unprocessed audio.
    pub raw: bool,
    /// Why this mic must not be used, for the user. Bluetooth, virtual, loopback.
    pub refuse: Option<String>,
}

/// Active capture endpoints, usable ones first.
pub fn list() -> Res<Vec<Mic>> {
    todo!()
}

pub struct Capture {}

impl Capture {
    /// Raw mode if the mic has it, else shared default. See `raw`.
    pub fn open(_id: &str) -> Res<Self> {
        todo!()
    }
    /// False: Windows may be processing the sound, warn the user.
    pub fn raw(&self) -> bool {
        todo!()
    }
    /// 48 kHz mono, -1..1, only sound from after this call. Fails if samples were lost, or if the mic
    /// vanished, was muted, or its gain changed since `open`.
    pub fn record(&mut self, _seconds: f32) -> Res<Vec<f32>> {
        todo!()
    }
}
