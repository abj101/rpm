//! From samples to noise figures. Pure functions, no I/O. Input is 48 kHz mono.

use realfft::RealFftPlanner;
use std::f64::consts::TAU;

pub const RATE: f32 = 48_000.0;
pub const FFT: usize = 16_384;

const HOP: usize = FFT / 2;
const BIN_HZ: f64 = RATE as f64 / FFT as f64;
/// A frame whose energy is above this multiple of the median frame is a transient (click, speech) and is dropped.
const TRANSIENT: f64 = 1.5;
/// Blocks of about 20 ms for the loudness envelope used by `beat`.
const BLOCK: usize = 960;
const SECOND: usize = RATE as usize;

/// Power per bin, `FFT / 2 + 1` bins, scaled so that the bins of a full-scale sine sum to 0.5 (its mean square).
#[derive(Clone, Debug, PartialEq)]
pub struct Spectrum(pub Vec<f32>);

impl Spectrum {
    /// Hann, 50% overlap, median per bin with the correction from median to mean. Needs at least one frame.
    pub fn of(samples: &[f32]) -> Self {
        // Short input becomes one zero-padded frame.
        let mut x: Vec<f64> = samples.iter().map(|&v| v as f64).collect();
        x.resize(x.len().max(FFT), 0.0);
        let win: Vec<f64> = (0..FFT).map(|n| 0.5 - 0.5 * (TAU * n as f64 / FFT as f64).cos()).collect();
        let scale = 1.0 / (FFT as f64 * win.iter().map(|w| w * w).sum::<f64>());
        let mut planner = RealFftPlanner::<f64>::new();
        let fft = planner.plan_fft_forward(FFT);
        let mut frames: Vec<(f64, Vec<f64>)> = (0..=x.len() - FFT)
            .step_by(HOP)
            .map(|s| {
                let mut buf: Vec<f64> = (0..FFT).map(|n| x[s + n] * win[n]).collect();
                let energy = buf.iter().map(|v| v * v).sum();
                let mut out = fft.make_output_vec();
                fft.process(&mut buf, &mut out).unwrap();
                let power = out
                    .iter()
                    .enumerate()
                    .map(|(k, c)| {
                        // One-sided: double everything except DC and Nyquist.
                        let edge = k == 0 || k == FFT / 2;
                        c.norm_sqr() * scale * if edge { 1.0 } else { 2.0 }
                    })
                    .collect();
                (energy, power)
            })
            .collect();

        // Drop transients. The min-energy frame always survives, so one frame is always left.
        let mut energies: Vec<f64> = frames.iter().map(|f| f.0).collect();
        let limit = TRANSIENT * median(&mut energies);
        frames.retain(|f| f.0 <= limit);

        let n = frames.len();
        let bias = median_bias(n);
        let mut col = vec![0.0; n];
        let bins = (0..=FFT / 2)
            .map(|k| {
                for (c, f) in col.iter_mut().zip(&frames) {
                    *c = f.1[k];
                }
                let mean = col.iter().sum::<f64>() / n as f64;
                let sd = (col.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / n as f64).sqrt();
                let med = median(&mut col);
                // Noise power is exponential (sd equals mean) and its median is biased low, so it gets
                // corrected. A steady tone has sd near 0 and its median is already exact, so it is not
                // corrected: the blanket correction would read pure tones 1.6 dB low.
                (if sd > 0.5 * mean { med / bias } else { med }) as f32
            })
            .collect();
        Spectrum(bins)
    }

    /// A-weighted level in dB, 20 Hz to 20 kHz. Relative to full scale, so usually negative. Silence gives -200.
    pub fn level(&self) -> f32 {
        let sum: f64 = self
            .0
            .iter()
            .enumerate()
            .map(|(k, &p)| (k as f64 * BIN_HZ, p as f64))
            .filter(|(f, _)| (20.0..=20_000.0).contains(f))
            .map(|(f, p)| p * 10f64.powf(a_weight(f) / 10.0))
            .sum();
        (10.0 * sum.max(1e-20).log10()) as f32
    }

    /// A-weighted power in 24 bands from 100 Hz to 6 kHz, where fans are heard, for `unmix`.
    pub fn bands(&self) -> Vec<f64> {
        let mut out = vec![0.0; 24];
        for (k, &p) in self.0.iter().enumerate() {
            let f = k as f64 * BIN_HZ;
            if (100.0..6000.0).contains(&f) {
                out[(24.0 * (f / 100.0).ln() / 60f64.ln()) as usize] += f64::from(p) * 10f64.powf(a_weight(f) / 10.0);
            }
        }
        out
    }
}

/// Throbbing: modulation frequency (0.5-10 Hz) and depth (0-1) of the loudness envelope. `None` below 5% depth.
pub fn beat(samples: &[f32]) -> Option<(f32, f32)> {
    // 50-1000 Hz keeps blade-pass tones and drops the broadband hiss that would mask their envelope.
    let x = band_limit(samples, 50.0, 1000.0);
    let env: Vec<f64> =
        x.as_chunks::<BLOCK>().0.iter().map(|c| (c.iter().map(|v| v * v).sum::<f64>() / BLOCK as f64).sqrt()).collect();
    let m = env.len();
    if m < 2 {
        return None;
    }
    // Remove the mean and a straight-line trend (a fade would otherwise sit at the 0.5 Hz end).
    let mu = env.iter().sum::<f64>() / m as f64;
    let tbar = (m - 1) as f64 / 2.0;
    let slope = {
        let (mut sxy, mut sxx) = (0.0, 0.0);
        for (i, &e) in env.iter().enumerate() {
            let t = i as f64 - tbar;
            sxy += t * (e - mu);
            sxx += t * t;
        }
        sxy / sxx
    };
    let resid: Vec<f64> = env.iter().enumerate().map(|(i, &e)| e - mu - slope * (i as f64 - tbar)).collect();
    let block_s = BLOCK as f64 / RATE as f64;

    // Direct DFT on a 0.01 Hz grid: the envelope has only ~300 points, so this is cheap.
    let (mut best_f, mut best_a) = (0.0, -1.0);
    for step in 0..=950 {
        let f = 0.5 + 0.01 * step as f64;
        let (mut re, mut im) = (0.0, 0.0);
        for (i, &r) in resid.iter().enumerate() {
            let phase = TAU * f * i as f64 * block_s;
            re += r * phase.cos();
            im -= r * phase.sin();
        }
        let amp = 2.0 * re.hypot(im) / m as f64;
        if amp > best_a {
            (best_f, best_a) = (f, amp);
        }
    }
    let depth = best_a / mu;
    (depth >= 0.05).then_some((best_f as f32, depth.min(1.0) as f32))
}

/// A-weighted level of each full second, to see whether noise suppression fades a steady sound.
pub fn per_second(samples: &[f32]) -> Vec<f32> {
    samples.as_chunks::<SECOND>().0.iter().map(|s| Spectrum::of(s).level()).collect()
}

/// Clipping shows as runs of full-scale samples. A single one is a click, so require three.
pub fn clipped(samples: &[f32]) -> bool {
    samples.iter().filter(|s| s.abs() >= 0.999).count() >= 3
}

/// IEC 61672 A-weighting in dB, 0 dB at 1 kHz.
fn a_weight(f: f64) -> f64 {
    let f2 = f * f;
    let ra = 12_194f64.powi(2) * f2 * f2
        / ((f2 + 20.6f64.powi(2))
            * ((f2 + 107.7f64.powi(2)) * (f2 + 737.9f64.powi(2))).sqrt()
            * (f2 + 12_194f64.powi(2)));
    20.0 * ra.log10() + 2.0
}

/// Expected median of `n` exponential powers, in units of their mean (scipy's Welch median bias).
fn median_bias(n: usize) -> f64 {
    (1..=(n - 1) / 2).fold(1.0, |b, i| b + 1.0 / (2 * i + 1) as f64 - 1.0 / (2 * i) as f64)
}

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    let n = v.len();
    if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 }
}

/// Zero everything outside [lo, hi] Hz with one FFT over the whole capture.
fn band_limit(samples: &[f32], lo: f64, hi: f64) -> Vec<f64> {
    let n = samples.len();
    let mut planner = RealFftPlanner::<f64>::new();
    let fwd = planner.plan_fft_forward(n);
    let inv = planner.plan_fft_inverse(n);
    let mut x: Vec<f64> = samples.iter().map(|&v| v as f64).collect();
    let mut spec = fwd.make_output_vec();
    fwd.process(&mut x, &mut spec).unwrap();
    for (k, c) in spec.iter_mut().enumerate() {
        let f = k as f64 * RATE as f64 / n as f64;
        if f < lo || f > hi {
            *c = realfft::num_complex::Complex::new(0.0, 0.0);
        }
    }
    let mut out = vec![0.0; n];
    inv.process(&mut spec, &mut out).unwrap();
    out.iter().map(|v| v / n as f64).collect() // realfft's inverse is unnormalised
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Seeded PRNG (splitmix64), so the synthetic signals are the same on every run.
    struct Rng(u64);

    impl Rng {
        fn uniform(&mut self) -> f64 {
            self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = self.0;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^= z >> 31;
            ((z >> 11) as f64 + 0.5) / (1u64 << 53) as f64
        }

        fn gauss(&mut self) -> f64 {
            let (u, v) = (self.uniform(), self.uniform());
            (-2.0 * u.ln()).sqrt() * (TAU * v).cos()
        }
    }

    const LEN: usize = 6 * RATE as usize;

    fn noise(seed: u64, sigma: f64) -> Vec<f32> {
        let mut r = Rng(seed);
        (0..LEN).map(|_| (sigma * r.gauss()) as f32).collect()
    }

    /// Sum of sines given as (Hz, amplitude, phase).
    fn sines(parts: &[(f64, f64, f64)]) -> Vec<f32> {
        (0..LEN)
            .map(|i| {
                let t = i as f64 / RATE as f64;
                parts.iter().map(|&(hz, a, ph)| a * (TAU * hz * t + ph).sin()).sum::<f64>() as f32
            })
            .collect()
    }

    fn add(a: &[f32], b: &[f32]) -> Vec<f32> {
        a.iter().zip(b).map(|(x, y)| x + y).collect()
    }

    /// Expected A-weighted level of white noise with RMS `sigma`, summed over the same bins as `level`.
    fn expected_white_db(sigma: f64) -> f64 {
        let sum: f64 = (0..=FFT / 2)
            .map(|k| (k as f64 * BIN_HZ, if k == 0 || k == FFT / 2 { 1.0 } else { 2.0 }))
            .filter(|(f, _)| (20.0..=20_000.0).contains(f))
            .map(|(f, w)| w / FFT as f64 * 10f64.powf(a_weight(f) / 10.0))
            .sum();
        10.0 * (sigma * sigma * sum).log10()
    }

    #[test]
    fn white_noise_level_matches_formula() {
        for seed in 1..=3 {
            let got = Spectrum::of(&noise(seed, 0.05)).level() as f64;
            let want = expected_white_db(0.05);
            assert!((got - want).abs() <= 0.3, "seed {seed}: got {got:.2}, want {want:.2}");
        }
    }

    #[test]
    fn sine_1k_level_matches_formula() {
        for seed in 1..=3 {
            let amp = 0.1;
            let phase = seed as f64;
            let got = Spectrum::of(&sines(&[(1000.0, amp, phase)])).level() as f64;
            let want = 10.0 * (amp * amp / 2.0).log10() + a_weight(1000.0);
            assert!((got - want).abs() <= 0.3, "seed {seed}: got {got:.2}, want {want:.2}");
        }
    }

    #[test]
    fn clicks_do_not_move_level() {
        for seed in 1..=3 {
            let base = noise(seed, 0.05);
            let mut r = Rng(seed + 100);
            let mut loud = base.clone();
            for _ in 0..10 {
                let start = (r.uniform() * (LEN - 480) as f64) as usize;
                for s in &mut loud[start..start + 480] {
                    *s += (0.5 * r.gauss()) as f32; // 10 ms burst, far above the noise
                }
            }
            let (a, b) = (Spectrum::of(&base).level(), Spectrum::of(&loud).level());
            assert!((a - b).abs() <= 0.5, "seed {seed}: {a:.2} vs {b:.2}");
        }
    }

    #[test]
    fn finds_beat_in_tones() {
        for seed in 1..=3 {
            let sig = add(&sines(&[(150.0, 0.1, seed as f64), (154.0, 0.1, 0.0)]), &noise(seed, 0.01));
            let (f, depth) = beat(&sig).expect("beat should be found");
            assert!((f - 4.0).abs() <= 0.3, "seed {seed}: beat {f:.2} Hz");
            assert!(depth > 0.3, "seed {seed}: depth {depth:.2}");
        }
    }

    #[test]
    fn no_beat_in_pure_noise() {
        for seed in 1..=3 {
            assert_eq!(beat(&noise(seed, 0.1)), None, "seed {seed}");
        }
    }

    /// The simulator was written independently, so its sounds are a fair test of the thresholds here.
    #[test]
    fn measures_the_simulated_pc() {
        use crate::hw::{Hw, sim::Sim};
        let case = ["ite/1", "ite/2", "ite/3", "ite/4"];
        for seed in 1..=3 {
            let mut pc = Sim::new(seed);
            pc.set("ite/0", 20.0).unwrap();
            case.iter().for_each(|f| pc.set(f, 0.0).unwrap());
            pc.advance(30.0);
            // 7 blades at 1000 and 1031 RPM: 3.6 Hz.
            pc.set("ite/2", 50.0).unwrap();
            pc.set("ite/4", 50.0).unwrap();
            pc.advance(15.0);
            let got = beat(&pc.record(6.0));
            println!("seed {seed} pair: {got:?}");
            assert!(got.is_some_and(|(hz, _)| (hz - 3.6).abs() < 0.3), "seed {seed}: {got:?}");
            pc.set("ite/4", 0.0).unwrap();
            pc.advance(30.0);
            let alone = beat(&pc.record(6.0));
            println!("seed {seed} alone: {alone:?}");
            assert_eq!(alone, None, "seed {seed}");
        }
    }
}
