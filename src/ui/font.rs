//! Our own proportional bold bitmap font, drawn for rpm. Not a copy of any Apple font.
#![allow(dead_code)] // until draw.rs uses it

/// Height of every glyph in pixels, with ascent 12 and descent 4.
pub const HEIGHT: i32 = 16;

pub struct Glyph {
    /// Advance includes the gap to the next character.
    pub advance: i32,
    /// One row per entry, bit 15 is the leftmost pixel.
    pub rows: [u16; 16],
}

/// ASCII 32-126 and `° … – ×`. Anything else gives a box.
pub fn glyph(_c: char) -> &'static Glyph {
    todo!()
}
