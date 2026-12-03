//! From samples to noise figures (docs/PLAN.md section 5.3). Pure functions, no I/O. Input is 48 kHz mono.
#![allow(dead_code)] // until calibration uses it

pub const RATE: f32 = 48_000.0;
pub const FFT: usize = 16_384;

/// Power per bin, `FFT / 2 + 1` bins, scaled so that the bins of a full-scale sine sum to 0.5 (its mean square).
#[derive(Clone, Debug, PartialEq)]
pub struct Spectrum(pub Vec<f32>);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub hz: f32,
    /// dB above the noise in the surrounding critical band.
    pub prominence: f32,
}

impl Spectrum {
    /// Hann, 50% overlap, median per bin with the correction from median to mean. Needs at least one frame.
    pub fn of(_samples: &[f32]) -> Self {
        todo!()
    }
    /// Without the room. Never negative.
    pub fn minus(&self, _room: &Spectrum) -> Self {
        todo!()
    }
    /// A-weighted level in dB, 20 Hz to 20 kHz. Relative to full scale, so usually negative. Silence gives -200.
    pub fn level(&self) -> f32 {
        todo!()
    }
    /// Peaks between 40 Hz and 10 kHz that stand out by 6 dB or more, strongest first.
    pub fn tones(&self) -> Vec<Tone> {
        todo!()
    }
}

/// Blades (3-13) that best explain the peaks in spectra of one fan at several RPMs. `None` if nothing fits clearly.
pub fn blades(_at: &[(f32, &Spectrum)]) -> Option<u8> {
    todo!()
}

/// Frequencies that peak at one place while the RPM changes: the case resonates there.
pub fn resonances(_at: &[(f32, &Spectrum)]) -> Vec<f32> {
    todo!()
}

/// Throbbing: modulation frequency (0.5-10 Hz) and depth (0-1) of the loudness envelope. `None` below 5% depth.
pub fn beat(_samples: &[f32]) -> Option<(f32, f32)> {
    todo!()
}

/// A-weighted level of each full second, to see whether noise suppression fades a steady sound.
pub fn per_second(_samples: &[f32]) -> Vec<f32> {
    todo!()
}

pub fn clipped(_samples: &[f32]) -> bool {
    todo!()
}
