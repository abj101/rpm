//! The microphone as a live meter. Sound stays in memory for a third of a second and never reaches a file.

use crate::{
    audio::{self, Capture},
    dsp::{FFT, RATE, Spectrum},
    hw::Res,
};
use std::{
    sync::mpsc::{Receiver, Sender, channel},
    thread::spawn,
};

/// Samples per piece: 50 ms.
const PIECE: usize = RATE as usize / 20;
/// Samples per column of the waveform: 10 ms.
const COLUMN: usize = PIECE / 5;
/// Pieces per second.
pub const RATE_HZ: usize = 20;

#[derive(Clone, Debug, PartialEq)]
pub enum Heard {
    /// The name of the microphone, once it listens.
    Open(String),
    /// 50 ms: lowest and highest sample of each 10 ms, and the A-weighted level in dB of full scale.
    Sound { wave: Vec<[f32; 2]>, db: f32 },
    /// It stopped, and why.
    Failed(String),
}

/// Listens with the default microphone until the receiver is dropped.
pub fn start() -> Receiver<Heard> {
    let (tx, rx) = channel();
    spawn(move || {
        if let Err(e) = listen(&tx) {
            let _ = tx.send(Heard::Failed(e));
        }
    });
    rx
}

fn listen(tx: &Sender<Heard>) -> Res<()> {
    let mics = audio::list()?;
    let mic = mics.first().ok_or("No microphone found.")?;
    // Usable ones come first, so this is the reason why none is.
    if let Some(why) = &mic.refuse {
        return Err(why.clone());
    }
    let mut cap = Capture::open(&mic.id)?;
    let _ = tx.send(Heard::Open(mic.name.clone()));
    let mut last = Vec::new();
    cap.stream(PIECE, |s| {
        let h = hear(&mut last, s);
        // A level from less sound is too low.
        last.len() < FFT || tx.send(h).is_ok()
    })
}

/// `last` keeps the sound that the level is taken from.
fn hear(last: &mut Vec<f32>, s: &[f32]) -> Heard {
    last.extend(s);
    last.drain(..last.len().saturating_sub(FFT));
    let ends = |c: &[f32]| c.iter().fold([0.0f32; 2], |[lo, hi], &v| [lo.min(v), hi.max(v)]);
    Heard::Sound { wave: s.chunks(COLUMN).map(ends).collect(), db: Spectrum::of(last).level() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ten_times_the_sound_is_20_db_more() {
        let level = |gain: f32| {
            let mut last = Vec::new();
            let mut db = 0.0;
            for k in 0..10 {
                let s: Vec<f32> = (0..PIECE)
                    .map(|i| gain * (std::f32::consts::TAU * 1000.0 * (k * PIECE + i) as f32 / RATE).sin())
                    .collect();
                let Heard::Sound { wave, db: d } = hear(&mut last, &s) else { unreachable!() };
                assert!(wave.len() == 5 && wave.iter().all(|[lo, hi]| (hi - gain).abs() < 0.01 && *lo < -0.9 * gain));
                db = d;
            }
            db
        };
        assert!((level(0.1) - level(0.01) - 20.0).abs() < 0.1);
        assert!((level(0.1) + 23.0).abs() < 0.2, "a sine of amplitude 0.1 has a mean square of -23 dB");
    }

    #[test]
    #[ignore = "needs a microphone"]
    fn hears_something() {
        let rx = start();
        for _ in 0..40 {
            println!("{:?}", rx.recv().unwrap());
        }
    }
}
