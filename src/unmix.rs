//! Several fans at once, at speeds that keep changing: how loud is each of them alone? Listening to one fan after the
//! other takes ten times as long and is no better: on a real PC both told the level of any mix to about 1 dB.

use std::f64::consts::LN_10;

/// Expected slope of a fan's noise in dB per decade of speed, and how far from it a fan may well be.
const SLOPE: f64 = 55.0;
const SLOPE_SPREAD: f64 = 8.0;
/// Expected error of one band in dB.
const ERR_DB: f64 = 1.2;
const ROUNDS: usize = 100;

/// One short recording: power per band, and the speed of every fan, 0 if it cannot be heard.
pub struct Heard {
    pub power: Vec<f64>,
    pub rpm: Vec<f64>,
}

/// One fan alone.
pub struct Alone {
    /// Its fastest speed, and its power per band there.
    top: f64,
    power: Vec<f64>,
    slope: f64,
    /// Whether it made most of the sound beyond the room at least once. If not, others may have taken its share.
    pub clear: bool,
}

impl Alone {
    /// Power at this speed as a part of that at the fastest.
    fn gain(&self, rpm: f64) -> f64 {
        if rpm > 0.0 && self.top > 0.0 { (rpm / self.top).powf(self.slope / 10.0) } else { 0.0 }
    }

    /// dB at this speed, in all bands together.
    pub fn db(&self, rpm: f64) -> f64 {
        10.0 * (self.gain(rpm) * self.power.iter().sum::<f64>()).max(1e-20).log10()
    }
}

/// Every recording is the room plus each fan's own spectrum times a power of its speed. Finds both by turns:
/// Itakura-Saito updates for the spectra, which count an error of 1 dB the same in loud and in quiet bands, and Newton
/// steps for the slopes. Also returns how far the fit is from the recordings, RMS in dB of the whole level.
pub fn unmix(heard: &[Heard], room: &[f64]) -> (Vec<Alone>, f64) {
    let n = heard.first().map_or(0, |h| h.rpm.len());
    // At first as if each fan made all the sound where it is fastest.
    let mut fans: Vec<Alone> = (0..n)
        .map(|i| {
            let loud = heard.iter().max_by(|a, b| a.rpm[i].total_cmp(&b.rpm[i])).unwrap();
            let power = loud.power.iter().zip(room).map(|(p, r)| (p - r).max(0.05 * r).max(1e-20)).collect();
            Alone { top: loud.rpm[i], power, slope: SLOPE, clear: false }
        })
        .collect();
    let total = |fans: &[Alone], h: &Heard| -> Vec<f64> {
        let mut p: Vec<f64> = room.iter().map(|r| r.max(1e-20)).collect();
        for (f, &rpm) in fans.iter().zip(&h.rpm) {
            let g = f.gain(rpm);
            p.iter_mut().zip(&f.power).for_each(|(p, f)| *p += g * f);
        }
        p
    };
    let weight = (10.0 / LN_10 / ERR_DB).powi(2);
    for _ in 0..ROUNDS {
        for i in 0..n {
            let (mut up, mut down) = (vec![1e-300; room.len()], vec![1e-300; room.len()]);
            let mut pull = (SLOPE - fans[i].slope) / SLOPE_SPREAD.powi(2);
            let mut stiff = 1.0 / SLOPE_SPREAD.powi(2);
            for h in heard {
                let g = fans[i].gain(h.rpm[i]);
                if g <= 0.0 {
                    continue;
                }
                let per_slope = (h.rpm[i] / fans[i].top).ln() / 10.0;
                for (b, p) in total(&fans, h).into_iter().enumerate() {
                    up[b] += g * h.power[b] / (p * p);
                    down[b] += g / p;
                    let d = g * fans[i].power[b] * per_slope / p;
                    pull += weight * d * (h.power[b] / p - 1.0).clamp(-1.0, 1.0);
                    stiff += weight * d * d;
                }
            }
            let f = &mut fans[i];
            f.slope = (f.slope + 0.5 * pull / stiff).clamp(30.0, 90.0);
            f.power.iter_mut().zip(up.iter().zip(&down)).for_each(|(p, (u, d))| *p *= (u / d).sqrt());
        }
    }
    let off = |h: &Heard| {
        (10.0 * (h.power.iter().sum::<f64>().max(1e-20) / total(&fans, h).iter().sum::<f64>()).log10()).powi(2)
    };
    let rms = (heard.iter().map(off).sum::<f64>() / heard.len().max(1) as f64).sqrt();
    let room_sum: f64 = room.iter().sum();
    for i in 0..n {
        let f = &fans[i];
        let clear = heard.iter().any(|h| {
            let mine = f.gain(h.rpm[i]) * f.power.iter().sum::<f64>();
            mine > 0.0 && mine >= 0.5 * (total(&fans, h).iter().sum::<f64>() - room_sum)
        });
        fans[i].clear = clear;
    }
    (fans, rms)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_overlapping_fans_apart() {
        let mut seed = 7u64;
        let mut unit = || {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            (seed >> 33) as f64 / (1u64 << 31) as f64
        };
        let (n, bands) = (5usize, 24);
        let room: Vec<f64> = (0..bands).map(|b| 10f64.powf(-(b as f64) / 15.0)).collect();
        let mut truth: Vec<Alone> = (0..n)
            .map(|i| {
                let peak = 4.0 + 3.5 * i as f64;
                let power = (0..bands).map(|b| 30.0 * (-((b as f64 - peak) / 5.0).powi(2)).exp() + 0.01).collect();
                Alone { top: 1500.0 + 400.0 * i as f64, power, slope: 50.0 + 2.5 * i as f64, clear: true }
            })
            .collect();
        // The wave: every fan at full, middle and low speed, one step after the other, three recordings a step.
        let mut wave = |truth: &[Alone]| {
            let mix = |rpm: &[f64]| -> Vec<f64> {
                (0..bands).map(|b| room[b] + truth.iter().zip(rpm).map(|(f, r)| f.gain(*r) * f.power[b]).sum::<f64>()).collect()
            };
            let mut heard = vec![];
            for step in 0..n + 2 {
                for k in 0..3 {
                    let speed = |i: usize| [1.0, 0.62, 0.4].get(step.wrapping_sub(i)).map_or(0.0, |s| s + 0.02 * k as f64);
                    let rpm: Vec<f64> = truth.iter().enumerate().map(|(i, f)| f.top * speed(i).min(1.0)).collect();
                    let power = mix(&rpm).into_iter().map(|p| p * (1.0 + 0.1 * (unit() - 0.5))).collect();
                    heard.push(Heard { power, rpm });
                }
            }
            heard
        };
        let (got, rms) = unmix(&wave(&truth), &room);
        assert!(rms < 0.5, "{rms}");
        for (i, (g, t)) in got.iter().zip(&truth).enumerate() {
            for s in [0.4, 0.6, 1.0] {
                let (g, t) = (g.db(s * t.top), t.db(s * t.top));
                assert!((g - t).abs() < 2.0, "fan {i} at {s}: {g:.1} dB, really {t:.1}");
            }
            assert!(g.clear, "fan {i}");
        }
        // A fan much quieter than the two that play with it at its fastest is not heard clearly.
        truth[3].power.iter_mut().for_each(|p| *p *= 0.03);
        let (got, _) = unmix(&wave(&truth), &room);
        assert!(!got[3].clear && got.iter().filter(|f| f.clear).count() == n - 1);
        assert!(unmix(&[], &room).0.is_empty());
    }
}
