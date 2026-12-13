//! Tempo and beat grid.
//!
//! 1. **Onsets**: cut the track into short overlapping slices (FFT), and measure
//!    how much louder each slice got than the one before, summed over all
//!    frequencies ("spectral flux"). Kicks, claps and hats make sharp peaks.
//! 2. **Tempo**: a beat at `b` BPM makes that peak curve repeat `b / 60` times a
//!    second. For each candidate tempo we measure how strongly the curve repeats
//!    at that rate (one frequency of a Fourier transform), and keep the best.
//! 3. **Phase**: the same measurement also tells *when* in each beat the peaks
//!    are, which places the grid.
//! 4. **Downbeat**: new parts (bass in, breakdown, drop) start on the first beat
//!    of a bar, so the beat position (1-4) where the sound changes most is "1".
//!
//! Like Rekordbox's default, the grid is straight: one tempo for the whole track.

use realfft::RealFftPlanner;
use realfft::num_complex::Complex;

use crate::decode::Mono;

/// Slice length and step for the onset curve (at about 22 kHz: 46 ms and 5.8 ms).
const FRAME: usize = 1024;
const HOP: usize = 128;

/// The peak curve: one value per `HOP` samples.
pub struct Onsets {
    pub values: Vec<f32>,
    /// The same from the bass alone (kick drums): it places the beats, since
    /// off-beat hi-hats are often louder in the full curve.
    pub low: Vec<f32>,
    /// Values per second.
    pub fps: f64,
    /// Time of value `n` is `n / fps + delay` seconds.
    pub delay: f64,
}

pub fn onsets(audio: &Mono) -> Onsets {
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FRAME);
    let window: Vec<f32> = (0..FRAME)
        .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / FRAME as f64).cos()) as f32)
        .collect();
    let bin_hz = audio.rate as f64 / FRAME as f64;
    // up to 8 kHz; the kick and bass region (below 150 Hz) counts double
    let top = ((8_000.0 / bin_hz) as usize).min(FRAME / 2);
    let kick = (150.0 / bin_hz) as usize;
    let frames = audio.samples.len().saturating_sub(FRAME) / HOP;
    let mut previous = vec![0.0f32; top];
    let mut current = vec![0.0f32; top];
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    let mut flux = Vec::with_capacity(frames);
    let mut low_flux = Vec::with_capacity(frames);
    for f in 0..frames {
        let start = f * HOP;
        for ((x, s), w) in input.iter_mut().zip(&audio.samples[start..start + FRAME]).zip(&window) {
            *x = s * w;
        }
        fft.process(&mut input, &mut output).expect("sizes match");
        let (mut sum, mut low_sum) = (0.0f32, 0.0f32);
        for (k, c) in output[..top].iter().enumerate() {
            // log compression: quiet details count, loud ones don't swamp everything
            current[k] = (1.0 + 1000.0 * c.norm() / FRAME as f32).ln();
            let rise = (current[k] - previous[k]).max(0.0);
            sum += if k <= kick { 2.0 * rise } else { rise };
            if k <= kick {
                low_sum += rise;
            }
        }
        std::mem::swap(&mut previous, &mut current);
        flux.push(if f == 0 { 0.0 } else { sum });
        low_flux.push(if f == 0 { 0.0 } else { low_sum });
    }
    let fps = audio.rate as f64 / HOP as f64;
    Onsets {
        values: peaks_only(&flux),
        low: peaks_only(&low_flux),
        fps,
        // a slice's change shows up when the new sound reaches its middle
        delay: FRAME as f64 / 2.0 / audio.rate as f64,
    }
}

/// Keeps only what sticks out of its surroundings (about 0.1 s either side).
fn peaks_only(flux: &[f32]) -> Vec<f32> {
    let half = 16;
    let mut prefix = vec![0.0f64; flux.len() + 1];
    for (i, v) in flux.iter().enumerate() {
        prefix[i + 1] = prefix[i] + *v as f64;
    }
    (0..flux.len())
        .map(|i| {
            let (a, b) = (i.saturating_sub(half), (i + half + 1).min(flux.len()));
            let mean = (prefix[b] - prefix[a]) / (b - a) as f64;
            (flux[i] as f64 - mean).max(0.0) as f32
        })
        .collect()
}

/// How strongly (and where) the onset curve repeats `per_second` times a second:
/// one frequency of the Fourier transform of the curve.
fn component(values: &[f32], fps: f64, per_second: f64) -> Complex<f64> {
    let step = -2.0 * std::f64::consts::PI * per_second / fps;
    let turn = Complex::new(step.cos(), step.sin());
    let mut phasor = Complex::new(1.0, 0.0);
    let mut sum = Complex::new(0.0, 0.0);
    for (n, &v) in values.iter().enumerate() {
        sum += phasor * v as f64;
        phasor *= turn;
        if n % 1024 == 1023 {
            phasor /= phasor.norm(); // keep rounding errors from growing
        }
    }
    sum
}

/// Tempo strength: the beat rate itself plus its doubles (eighths, sixteenths),
/// which also sharpens the estimate.
fn strength(values: &[f32], fps: f64, bpm: f64) -> f64 {
    let f = bpm / 60.0;
    component(values, fps, f).norm()
        + 0.5 * component(values, fps, 2.0 * f).norm()
        + 0.25 * component(values, fps, 4.0 * f).norm()
}

#[derive(Debug, Clone, Copy)]
pub struct Grid {
    pub bpm: f64,
    /// Time of a beat (any beat), in seconds.
    pub beat_s: f64,
}

impl Grid {
    pub fn period(&self) -> f64 {
        60.0 / self.bpm
    }
}

/// Finds the tempo between `min` and `max` BPM, and where the beats fall.
pub fn grid(onsets: &Onsets, min: f64, max: f64) -> Option<Grid> {
    let v = &onsets.values;
    if v.len() < (onsets.fps * 8.0) as usize || v.iter().all(|&x| x == 0.0) {
        return None;
    }
    // coarse: every 0.1 BPM, gently preferring the middle of dance music (~125)
    let prior = |bpm: f64| (-0.5 * ((bpm / 125.0).log2() / 1.0).powi(2)).exp();
    let mut best = (min, f64::MIN);
    let mut bpm = min;
    while bpm <= max {
        let s = strength(v, onsets.fps, bpm) * prior(bpm);
        if s > best.1 {
            best = (bpm, s);
        }
        bpm += 0.1;
    }
    // fine: every 0.005 BPM around it
    let mut fine = (best.0, f64::MIN);
    let mut bpm = best.0 - 0.15;
    while bpm <= best.0 + 0.15 {
        let s = strength(v, onsets.fps, bpm);
        if s > fine.1 {
            fine = (bpm, s);
        }
        bpm += 0.005;
    }
    // most dance tracks have a whole-number tempo; take it when it fits as well
    let round = fine.0.round();
    let bpm = if (fine.0 - round).abs() < 0.05 && strength(v, onsets.fps, round) >= 0.97 * fine.1 {
        round
    } else {
        (fine.0 * 100.0).round() / 100.0
    };
    // where the beats are: the phase of the beat-rate component, from the kicks
    // when there are any, else from everything
    let f = bpm / 60.0;
    let low = component(&onsets.low, onsets.fps, f);
    let low_total: f64 = onsets.low.iter().map(|&x| x as f64).sum();
    let c = if low_total > 0.0 && low.norm() / low_total > 0.1 {
        low
    } else {
        component(v, onsets.fps, f)
    };
    let period = 60.0 / bpm;
    let first = (-c.arg() / (2.0 * std::f64::consts::PI * f)).rem_euclid(period);
    Some(Grid {
        bpm,
        beat_s: first + onsets.delay,
    })
}

/// The first downbeat ("1" of a bar) at or after the start of the track: the beat
/// position where the sound changes most from one beat to the next.
pub fn downbeat(audio: &Mono, grid: Grid) -> f64 {
    let period = grid.period();
    let first = grid.beat_s.rem_euclid(period);
    let rate = audio.rate as f64;
    let beats = ((audio.duration_s() - first) / period).floor().max(0.0) as usize;
    if beats < 16 {
        return first;
    }
    // loudness of each beat, overall and in the bass (simple one-pole low-pass)
    let alpha = (2.0 * std::f64::consts::PI * 150.0 / rate).min(1.0) as f32;
    let mut low = 0.0f32;
    let lows: Vec<f32> = audio
        .samples
        .iter()
        .map(|&s| {
            low += alpha * (s - low);
            low
        })
        .collect();
    let energy = |signal: &[f32], k: usize| {
        let a = ((first + k as f64 * period) * rate) as usize;
        let b = (((first + (k + 1) as f64 * period) * rate) as usize).min(signal.len());
        let part = &signal[a.min(b)..b];
        (part.iter().map(|x| (x * x) as f64).sum::<f64>() / part.len().max(1) as f64 + 1e-10).ln()
    };
    let mut change = [0.0f64; 4];
    let (mut prev_all, mut prev_low) = (energy(&audio.samples, 0), energy(&lows, 0));
    for k in 1..beats {
        let (all, bass) = (energy(&audio.samples, k), energy(&lows, k));
        change[k % 4] += (all - prev_all).abs() + (bass - prev_low).abs();
        (prev_all, prev_low) = (all, bass);
    }
    let one = (0..4).max_by(|&a, &b| change[a].total_cmp(&change[b])).unwrap_or(0);
    first + one as f64 * period
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A kick drum: a short falling sine.
    fn kick(out: &mut [f32], at: usize, rate: f64, gain: f32) {
        for i in 0..(0.12 * rate) as usize {
            let t = i as f64 / rate;
            let freq = 50.0 + 100.0 * (-t * 40.0).exp();
            let s = (2.0 * std::f64::consts::PI * freq * t).sin() * (-t * 25.0).exp();
            if let Some(o) = out.get_mut(at + i) {
                *o += gain * s as f32;
            }
        }
    }

    /// Four-on-the-floor at `bpm` from `start` seconds, with a bass line that
    /// starts on bar 9 and stops on bar 17, so bars are recognisable.
    pub(crate) fn techno(bpm: f64, start: f64, secs: f64, rate: u32) -> Mono {
        let r = rate as f64;
        let mut out = vec![0.0f32; (secs * r) as usize];
        let period = 60.0 / bpm;
        let mut k = 0;
        loop {
            let t = start + k as f64 * period;
            if t >= secs {
                break;
            }
            kick(&mut out, (t * r) as usize, r, 0.6);
            // an off-beat hat: short noise burst
            let hat = ((t + period / 2.0) * r) as usize;
            let mut x = 0x9E3779B97F4A7C15u64 ^ k as u64;
            for i in 0..(0.03 * r) as usize {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                let n = (x >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
                if let Some(o) = out.get_mut(hat + i) {
                    *o += 0.15 * n * (-(i as f32) / (0.008 * r as f32)).exp();
                }
            }
            // bass from beat 32 to beat 64, then again from 96
            if (32..64).contains(&k) || k >= 96 {
                let a = (t * r) as usize;
                for i in 0..(period * r) as usize {
                    if let Some(o) = out.get_mut(a + i) {
                        *o += 0.3 * (2.0 * std::f64::consts::PI * 55.0 * i as f64 / r).sin() as f32;
                    }
                }
            }
            k += 1;
        }
        Mono { samples: out, rate }
    }

    #[test]
    fn finds_tempo_phase_and_downbeat_of_a_techno_loop() {
        let audio = techno(124.0, 0.37, 60.0, 22_050);
        let o = onsets(&audio);
        let g = grid(&o, 85.0, 175.0).unwrap();
        assert!((g.bpm - 124.0).abs() < 0.02, "{g:?}");
        let period = g.period();
        let off = (g.beat_s - 0.37).rem_euclid(period);
        let err = off.min(period - off);
        assert!(err < 0.012, "beat off by {err:.4}s ({g:?})");
        let one = downbeat(&audio, g);
        let bar_err = (one - 0.37).rem_euclid(4.0 * period);
        assert!(bar_err.min(4.0 * period - bar_err) < 0.012, "downbeat at {one}");
    }

    #[test]
    fn fractional_and_fast_tempos() {
        for bpm in [126.5, 172.0, 98.0] {
            let audio = techno(bpm, 0.1, 50.0, 22_050);
            let g = grid(&onsets(&audio), 85.0, 175.0).unwrap();
            assert!((g.bpm - bpm).abs() < 0.03, "{bpm}: {g:?}");
        }
    }
}
