//! Finds the beat grid.
//!
//! 1. **Attacks**: for every millisecond, how sharply the sound rises there, in
//!    three bands (kick, body, hats). An attack is a spike at its very start.
//! 2. **Which beat**: a neural network listens to a few excerpts and says where
//!    the beats are and which is the "1" (`beat_model`). The tempo is the one that
//!    both it and the attacks of the whole track repeat at.
//! 3. **Exactly where**: of all grids near that one, the one whose lines collect
//!    the most attack. That's exact to a millisecond or two.
//! 4. **Straight or bending**: the hits are followed through the track, 16 beats
//!    at a time. When a straight grid stays on them, it's straight, like the
//!    computer that made the track. When not (a vinyl rip, a drummer), the grid
//!    follows them.

use realfft::RealFftPlanner;

use super::beat_model::{self, EXCERPT, FPS, Heard};
use super::grid::{Anchor, BeatGrid};
use crate::decode::Mono;

/// Excerpts of 30 seconds the model listens to: every second one first, the
/// others when it isn't sure of the "1".
const EXCERPTS: usize = 6;
const SURE: f64 = 0.6;
/// Less likely than this on its own beats: there's no beat (ambient, speech).
const NO_BEAT: f64 = 0.08;

/// The beat grid, with a tempo between `min` and `max` BPM; `None` without a beat.
pub fn find(audio: &Mono, min: f64, max: f64) -> Option<BeatGrid> {
    if audio.duration_s() < 8.0 || audio.samples.iter().all(|s| s.abs() < 1e-4) {
        return None;
    }
    let attacks = Attacks::of(audio);
    let heard = match Listener::new(audio).listen(&attacks, min, max) {
        Ok(h) => h?,
        Err(e) => {
            log::error!("finding the beats: {e:#}");
            return None;
        }
    };
    let straight = heard.fit(&attacks).grid();
    let grid = bend(&attacks, &straight).unwrap_or(straight);
    let (one, _) = heard.one(&grid);
    Some(from_one(&grid, one))
}

/// The same beats, counted from beat number `one` (or from the first "1" in the
/// track, when there's one before it).
fn from_one(grid: &BeatGrid, one: usize) -> BeatGrid {
    let bars_before = ((grid.beat_at(0.0) - one as f64) / 4.0 - 1e-6).ceil();
    let first = one as f64 + 4.0 * bars_before;
    let renumbered = |a: &Anchor| Anchor(a.0 - first, a.1);
    BeatGrid {
        bpm: grid.bpm,
        downbeat_s: grid.time_of(first).max(0.0),
        bends: grid.bends.iter().map(renumbered).collect(),
    }
}

// ------------------------------------------------------------------- attacks

/// Values per second of the attack curve.
const PER_S: f64 = 1000.0;

/// How sharply the sound rises, every millisecond.
struct Attacks {
    raw: Vec<f32>,
    /// Smoothed over about 3 ms, for finding hits that aren't all exactly in time.
    soft: Vec<f32>,
}

/// One band: from, to (Hz; none: no limit), the milliseconds compared before and
/// after, and how much it counts.
const BANDS: [(Option<f64>, Option<f64>, usize, f32); 3] = [
    (Some(35.0), Some(160.0), 18, 1.0),
    (Some(200.0), Some(2_500.0), 8, 1.0),
    (Some(3_000.0), None, 6, 0.7),
];

impl Attacks {
    fn of(audio: &Mono) -> Attacks {
        let per_ms = audio.rate as f64 / PER_S;
        let n = ((audio.samples.len() as f64 / per_ms) as usize).saturating_sub(1);
        let mut raw = vec![0f32; n];
        for (low, high, width, counts) in BANDS {
            let mut filters: Vec<Biquad> = Vec::new();
            filters.extend(low.map(|hz| Biquad::new(audio.rate, hz, true)));
            filters.extend(high.map(|hz| Biquad::new(audio.rate, hz, false)));
            // energy up to each millisecond
            let mut sums = Vec::with_capacity(n + 1);
            let (mut sum, mut next) = (0f64, 0usize);
            for (i, &x) in audio.samples.iter().enumerate() {
                if i == next && sums.len() <= n {
                    sums.push(sum);
                    next = (sums.len() as f64 * per_ms) as usize;
                }
                let y = filters.iter_mut().fold(x as f64, |y, f| f.step(y));
                sum += y * y;
            }
            sums.resize(n + 1, sum);
            let level = |a: usize, b: usize| (sums[b.min(n)] - sums[a]) / width as f64;
            let after: Vec<f32> = (0..n).map(|k| level(k, k + width) as f32).collect();
            let usual = percentile(&after, 0.90).max(1e-12);
            let rise: Vec<f32> = (0..n)
                .map(|k| {
                    let (a, b) = (after[k], level(k.saturating_sub(width), k) as f32);
                    let rise = ((a + 0.01 * usual) / (b + 0.01 * usual)).ln().clamp(0.0, 3.0);
                    rise * (a / usual).min(1.0).sqrt() // quiet ones count less
                })
                .collect();
            let top = percentile(&rise, 0.99).max(1e-9);
            for (sum, r) in raw.iter_mut().zip(&rise) {
                *sum += counts * r / top;
            }
        }
        let soft = smooth(&raw, 3);
        Attacks { raw, soft }
    }

    fn duration_s(&self) -> f64 {
        self.raw.len() as f64 / PER_S
    }
}

/// The curve at a time, between two values if need be.
fn at(curve: &[f32], time_s: f64) -> f64 {
    let pos = time_s * PER_S;
    if pos < 0.0 {
        return 0.0;
    }
    let i = pos as usize;
    match (curve.get(i), curve.get(i + 1)) {
        (Some(&a), Some(&b)) => a as f64 + (b - a) as f64 * (pos - i as f64),
        _ => 0.0,
    }
}

fn percentile(values: &[f32], share: f64) -> f32 {
    if values.is_empty() {
        return 0.0;
    }
    let mut v = values.to_vec();
    let i = ((v.len() - 1) as f64 * share) as usize;
    *v.select_nth_unstable_by(i, f32::total_cmp).1
}

/// Blurs a curve with a bell of this width.
fn smooth(values: &[f32], sigma: usize) -> Vec<f32> {
    let half = 3 * sigma;
    let bell: Vec<f32> = (0..=2 * half)
        .map(|i| (-0.5 * ((i as f32 - half as f32) / sigma as f32).powi(2)).exp())
        .collect();
    let total: f32 = bell.iter().sum();
    (0..values.len())
        .map(|i| {
            let from = i.saturating_sub(half);
            let part = &values[from..(i + half + 1).min(values.len())];
            let bell = &bell[from + half - i..];
            part.iter().zip(bell).map(|(v, b)| v * b).sum::<f32>() / total
        })
        .collect()
}

/// A second-order Butterworth filter: lets through what's above (or below) `hz`.
struct Biquad {
    b: [f64; 3],
    a: [f64; 2],
    x: [f64; 2],
    y: [f64; 2],
}

impl Biquad {
    fn new(rate: u32, hz: f64, high_pass: bool) -> Biquad {
        let w = 2.0 * std::f64::consts::PI * (hz / rate as f64).min(0.49);
        let (sin, cos) = w.sin_cos();
        let alpha = sin / std::f64::consts::SQRT_2;
        let a0 = 1.0 + alpha;
        let (outer, middle) = if high_pass {
            ((1.0 + cos) / 2.0, -(1.0 + cos))
        } else {
            ((1.0 - cos) / 2.0, 1.0 - cos)
        };
        Biquad {
            b: [outer / a0, middle / a0, outer / a0],
            a: [-2.0 * cos / a0, (1.0 - alpha) / a0],
            x: [0.0; 2],
            y: [0.0; 2],
        }
    }

    fn step(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.b[1] * self.x[0] + self.b[2] * self.x[1]
            - self.a[0] * self.y[0]
            - self.a[1] * self.y[1];
        self.x = [x, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }
}

// ----------------------------------------------------------------- listening

/// Runs the model on excerpts.
struct Listener {
    /// At the model's sample rate.
    audio: Vec<f32>,
    /// Where each excerpt starts, in frames.
    starts: Vec<usize>,
}

impl Listener {
    fn new(audio: &Mono) -> Listener {
        let audio = crate::sound::mel::resampled(audio, beat_model::RATE);
        let frames = beat_model::frames(audio.len());
        let starts = if frames <= EXCERPTS * EXCERPT {
            (0..frames.div_ceil(EXCERPT)).map(|i| i * EXCERPT).collect()
        } else {
            (0..EXCERPTS)
                .map(|i| (2 * i + 1) * frames / (2 * EXCERPTS) - EXCERPT / 2)
                .collect()
        };
        Listener { audio, starts }
    }

    /// `None` when there's no beat.
    fn listen(&self, attacks: &Attacks, min: f64, max: f64) -> anyhow::Result<Option<Beats>> {
        let mut beats = Beats {
            beat: vec![None; beat_model::frames(self.audio.len())],
            one: vec![0.0; beat_model::frames(self.audio.len())],
            guess: Line {
                start: 0.0,
                period: 0.5,
            },
        };
        let every_second = self.starts.iter().skip(1).step_by(2);
        let others = self.starts.iter().step_by(2);
        let rounds: [Vec<usize>; 2] = [every_second.copied().collect(), others.copied().collect()];
        for round in rounds.iter().filter(|r| !r.is_empty()) {
            for &from in round {
                beats.add(from, beat_model::hear(&self.audio, from)?);
            }
            let bpm = beats.tempo(attacks, min, max);
            beats.guess = beats.phase(bpm);
            if beats.one(&beats.guess.grid()).1 > SURE {
                break;
            }
        }
        Ok((beats.strength() >= NO_BEAT).then_some(beats))
    }
}

/// Beats at an even pace: number `k` is at `start + k * period` seconds.
#[derive(Debug, Clone, Copy)]
struct Line {
    start: f64,
    period: f64,
}

impl Line {
    fn grid(&self) -> BeatGrid {
        BeatGrid::straight(60.0 / self.period, self.start)
    }

    /// How many beats fit in `seconds`.
    fn count(&self, seconds: f64) -> usize {
        ((seconds - self.start) / self.period).max(0.0) as usize
    }
}

/// What the model heard, 50 times a second.
struct Beats {
    /// `None` where it hasn't listened.
    beat: Vec<Option<f32>>,
    one: Vec<f32>,
    /// The beats by the model alone: right to about 10 ms.
    guess: Line,
}

impl Beats {
    fn add(&mut self, from: usize, heard: Heard) {
        for (i, (beat, one)) in heard.beat.into_iter().zip(heard.one).enumerate() {
            if let Some(slot) = self.beat.get_mut(from + i) {
                *slot = Some(beat);
                self.one[from + i] = one;
            }
        }
    }

    /// The most likely value within a frame of a time.
    fn near(values: impl Fn(usize) -> Option<f32>, time_s: f64) -> Option<f64> {
        let i = (time_s * FPS).round().max(0.0) as usize;
        (i.saturating_sub(1)..=i + 1)
            .filter_map(values)
            .max_by(f32::total_cmp)
            .map(f64::from)
    }

    fn beat_near(&self, time_s: f64) -> Option<f64> {
        Self::near(|i| self.beat.get(i).copied().flatten(), time_s)
    }

    /// How likely the model finds its own beats, on average.
    fn strength(&self) -> f64 {
        let line = self.guess;
        let on: Vec<f64> = (0..line.count(self.beat.len() as f64 / FPS))
            .filter_map(|k| self.beat_near(line.start + k as f64 * line.period))
            .collect();
        on.iter().sum::<f64>() / on.len().max(1) as f64
    }

    /// The tempo that both what the model heard and the attacks repeat at.
    fn tempo(&self, attacks: &Attacks, min: f64, max: f64) -> f64 {
        let known: Vec<f32> = self.beat.iter().flatten().copied().collect();
        let mean = known.iter().sum::<f32>() / known.len().max(1) as f32;
        let model: Vec<f32> = self.beat.iter().map(|b| b.map_or(0.0, |b| b - mean)).collect();
        let step = (PER_S / FPS) as usize;
        let mut hits: Vec<f32> = attacks
            .raw
            .chunks_exact(step)
            .map(|c| c.iter().sum::<f32>() / step as f32)
            .collect();
        let top = percentile(&hits, 0.99);
        hits.iter_mut().for_each(|h| *h = h.min(top));
        let mean = hits.iter().sum::<f32>() / hits.len().max(1) as f32;
        hits.iter_mut().for_each(|h| *h -= mean);

        let (model, hits) = (Spectrum::of(model), Spectrum::of(hits));
        let steps = ((max - min).max(0.0) / 0.005) as usize;
        let candidates: Vec<(f64, f64, f64)> = (0..=steps)
            .map(|i| {
                let bpm = min + i as f64 * 0.005;
                let f = bpm / 60.0;
                (
                    bpm,
                    model.at(f) + 0.5 * model.at(2.0 * f),
                    hits.at(f) + hits.at(2.0 * f) + hits.at(4.0 * f),
                )
            })
            .collect();
        let most = |pick: fn(&(f64, f64, f64)) -> f64| candidates.iter().map(pick).fold(1e-12, f64::max);
        let (m, h) = (most(|c| c.1), most(|c| c.2));
        // The model has the first word: in a track that drifts, the attacks don't
        // repeat clearly at any one rate.
        candidates
            .iter()
            .filter(|c| c.1 >= 0.6 * m)
            .max_by(|a, b| {
                let fits = |c: &(f64, f64, f64)| c.1 / m * (0.25 + c.2 / h);
                fits(a).total_cmp(&fits(b))
            })
            .map_or(min, |c| c.0)
    }

    /// Where the beats are at this tempo, as the model heard them.
    fn phase(&self, bpm: f64) -> Line {
        let period = 60.0 / bpm;
        let (mut re, mut im) = (0.0, 0.0);
        for (i, b) in self.beat.iter().enumerate() {
            let turn = 2.0 * std::f64::consts::PI * (i as f64 / FPS / period).fract();
            let b = b.unwrap_or(0.0) as f64;
            re += b * turn.cos();
            im += b * turn.sin();
        }
        let start = (im.atan2(re) / (2.0 * std::f64::consts::PI) * period).rem_euclid(period);
        Line { start, period }
    }

    /// Which of the grid's first four beats is the "1", and the share of the
    /// model's votes it got.
    fn one(&self, grid: &BeatGrid) -> (usize, f64) {
        let mut votes = [0.0; 4];
        for k in 0..grid.beat_at(self.one.len() as f64 / FPS).max(0.0) as usize {
            let time = grid.time_of(k as f64);
            votes[k % 4] += Self::near(|i| self.one.get(i).copied(), time).unwrap_or(0.0);
        }
        let best = (0..4).max_by(|&a, &b| votes[a].total_cmp(&votes[b])).unwrap_or(0);
        (best, votes[best] / votes.iter().sum::<f64>().max(1e-9))
    }

    /// The straight grid near the model's guess whose lines collect the most attack.
    fn fit(&self, attacks: &Attacks) -> Line {
        let guess = self.guess;
        let n = guess.count(attacks.duration_s());
        if n < 8 {
            return guess;
        }
        // where the model hasn't listened, every beat counts the same
        let weights: Vec<f64> = (0..n)
            .map(|k| self.beat_near(guess.start + k as f64 * guess.period).unwrap_or(0.3) + 0.02)
            .collect();
        let middle = (n - 1) as f64 / 2.0;
        // a grid moved by `shift` seconds in the middle, its beats `longer` apart
        let collect = |curve: &[f32], longer: f64, shift: f64| -> f64 {
            weights
                .iter()
                .enumerate()
                .map(|(k, w)| {
                    let k = k as f64;
                    w * at(curve, guess.start + shift + k * guess.period + (k - middle) * longer)
                })
                .sum()
        };
        let search = |curve: &[f32], around: (f64, f64), ends: (f64, i32), shifts: (f64, i32)| -> (f64, f64) {
            let mut best = (f64::MIN, around);
            for i in -ends.1..=ends.1 {
                let longer = around.0 + i as f64 * ends.0 / middle;
                for j in -shifts.1..=shifts.1 {
                    let shift = around.1 + j as f64 * shifts.0;
                    let sum = collect(curve, longer, shift);
                    if sum > best.0 {
                        best = (sum, (longer, shift));
                    }
                }
            }
            best.1
        };
        // up to 40 ms at the track's ends and 45 ms in the middle, then finer
        let rough = search(&smooth(&attacks.raw, 6), (0.0, 0.0), (0.0025, 16), (0.003, 15));
        let (longer, shift) = search(&smooth(&attacks.raw, 2), rough, (0.0005, 12), (0.0005, 12));
        let mut period = guess.period + longer;
        // music made on a computer mostly has a whole number of beats a minute:
        // take that when it's the same to 5 ms at the ends of the track
        let whole = 60.0 / (60.0 / period).round();
        if (whole - period).abs() * middle < 0.005 {
            period = whole;
        }
        let centre = guess.start + shift + middle * guess.period;
        Line {
            start: (centre - middle * period).rem_euclid(period),
            period,
        }
    }
}

/// How strongly a curve (50 values a second) repeats at any rate.
struct Spectrum {
    values: Vec<f32>,
    per_hz: f64,
}

impl Spectrum {
    fn of(mut curve: Vec<f32>) -> Spectrum {
        // much longer than the track, so that the steps are fine (0.006 BPM)
        let size = (curve.len() * 2).next_power_of_two().max(1 << 19);
        curve.resize(size, 0.0);
        let fft = RealFftPlanner::<f32>::new().plan_fft_forward(size);
        let mut out = fft.make_output_vec();
        fft.process(&mut curve, &mut out).expect("FFT sizes match");
        Spectrum {
            values: out.iter().map(|c| c.norm()).collect(),
            per_hz: size as f64 / FPS,
        }
    }

    fn at(&self, hz: f64) -> f64 {
        let pos = hz * self.per_hz;
        let i = pos as usize;
        match (self.values.get(i), self.values.get(i + 1)) {
            (Some(&a), Some(&b)) => a as f64 + (b - a) as f64 * pos.fract(),
            _ => 0.0,
        }
    }
}

// ------------------------------------------------------------------- bending

/// Beats looked at together.
const BLOCK: usize = 16;
/// The best place collects this many times what a usual place does: a clear beat.
const CLEAR: f64 = 1.8;

/// The hits near a block of beats: how far off they are, how much longer their
/// beats are, how clear that is, and how much attack they collect.
#[derive(Clone, Copy)]
struct Look {
    off: f64,
    longer: f64,
    clear: f64,
    sum: f64,
}

fn look(curve: &[f32], centre: f64, period: f64) -> Look {
    const SHIFTS: i32 = 30; // 1 ms each
    const TEMPOS: i32 = 4;
    let most = 0.012 / (BLOCK as f64 / 2.0); // the block's ends move by 12 ms at most
    let mut best = (f64::MIN, 0.0, 0.0, 0.0);
    let mut sums = Vec::with_capacity(((2 * SHIFTS + 1) * (2 * TEMPOS + 1)) as usize);
    for s in -SHIFTS..=SHIFTS {
        let off = s as f64 / 1000.0;
        for t in -TEMPOS..=TEMPOS {
            let bent = t as f64 / TEMPOS as f64;
            let longer = bent * most;
            let sum = (0..BLOCK)
                .map(|j| {
                    let j = j as f64 - (BLOCK - 1) as f64 / 2.0;
                    at(curve, centre + off + j * (period + longer))
                })
                .sum::<f64>()
                / BLOCK as f64;
            sums.push(sum as f32);
            // small changes are likelier than big ones
            let fits = sum * (-0.5 * (off / 0.02).powi(2) - 0.5 * (bent / 1.2).powi(2)).exp();
            if fits > best.0 {
                best = (fits, off, longer, sum);
            }
        }
    }
    Look {
        off: best.1,
        longer: best.2,
        clear: best.3 / (percentile(&sums, 0.5) as f64 + 1e-9),
        sum: best.3,
    }
}

/// How far the hits are from a grid (seconds), every 8 beats where they're clear.
fn misses(attacks: &Attacks, grid: &BeatGrid) -> Vec<f64> {
    let first = grid.beat_at(0.0).ceil() as i64;
    let last = grid.beat_at(attacks.duration_s()).floor() as i64;
    let mut out = Vec::new();
    for from in (first..last - BLOCK as i64).step_by(8) {
        let times: Vec<f64> = (from..from + BLOCK as i64).map(|k| grid.time_of(k as f64)).collect();
        let sums: Vec<f32> = (-50..=50)
            .map(|ms| {
                times
                    .iter()
                    .map(|t| at(&attacks.soft, t + ms as f64 / 1000.0))
                    .sum::<f64>() as f32
            })
            .collect();
        let best = (0..sums.len())
            .max_by(|&a, &b| sums[a].total_cmp(&sums[b]))
            .unwrap_or(50);
        if sums[best] as f64 > CLEAR * percentile(&sums, 0.5) as f64 {
            out.push((best as f64 - 50.0) / 1000.0);
        }
    }
    out
}

fn share_within(misses: &[f64], seconds: f64) -> f64 {
    misses.iter().filter(|m| m.abs() <= seconds).count() as f64 / misses.len().max(1) as f64
}

/// Follows the hits through the track; `None` when the straight grid is as good.
fn bend(attacks: &Attacks, straight: &BeatGrid) -> Option<BeatGrid> {
    let off = misses(attacks, straight);
    let unclear = off.len() < 4;
    // 80 beats in a row more than 15 ms off
    let slides = off.chunk_by(|a, b| (a.abs() > 0.015) == (b.abs() > 0.015));
    let slides = slides.filter(|run| run[0].abs() > 0.015).any(|run| run.len() >= 10);
    // At a whole tempo a computer made it: then hits beside the grid are the
    // music's (a lazy snare), and half of them on it will do.
    let whole = (straight.bpm - straight.bpm.round()).abs() < 1e-6;
    let on_it = if whole { 0.5 } else { 0.85 };
    if !unclear && !slides && share_within(&off, 0.004) >= on_it {
        return None;
    }
    let bent = follow(attacks, straight)?;
    let now = misses(attacks, &bent);
    let better = share_within(&now, 0.005);
    let enough = if unclear {
        now.len() >= 4 && better > 0.5
    } else {
        better > share_within(&off, 0.005) + 0.05
    };
    enough.then_some(bent)
}

/// From the clearest place outwards, block by block: each is looked for where the
/// one before says it should be.
fn follow(attacks: &Attacks, straight: &BeatGrid) -> Option<BeatGrid> {
    let curve = &attacks.soft;
    let end = attacks.duration_s();
    let usual = 60.0 / straight.bpm;
    let half = BLOCK as f64 / 2.0;
    let last = straight.beat_at(end) - half;
    // blocks are known by their middle, which is between two beats
    let middles = (0..).map(|i| half - 0.5 + 8.0 * i as f64).take_while(|m| *m < last);
    let looks: Vec<(f64, Look)> = middles.map(|m| (m, look(curve, straight.time_of(m), usual))).collect();
    let near = |l: &&(f64, Look)| l.1.off.abs() < 0.02;
    let clearest = |a: &&(f64, Look), b: &&(f64, Look)| {
        let worth = |l: &Look| l.sum * l.clear.min(4.0);
        worth(&a.1).total_cmp(&worth(&b.1))
    };
    let (beat, found) = looks
        .iter()
        .filter(near)
        .max_by(clearest)
        .or_else(|| looks.iter().max_by(clearest))
        .copied()?;
    let start = (beat, straight.time_of(beat) + found.off, usual + found.longer);
    let mut points = vec![start];
    for direction in [1.0, -1.0] {
        let (mut beat, mut time, mut period) = start;
        loop {
            let expected = time + direction * 4.0 * period;
            if expected < half * period || expected > end - half * period {
                break;
            }
            let l = look(curve, expected, period);
            // how far to believe it: not at all in a breakdown without drums
            let trust = ((l.clear - 1.4) / 0.8).clamp(0.0, 1.0);
            beat += direction * 4.0;
            time = expected + 0.7 * trust * l.off;
            period += trust * (0.35 * l.longer + direction * 0.02 * l.off);
            if trust == 0.0 {
                period += 0.05 * (usual - period);
            }
            period = period.clamp(0.94 * usual, 1.06 * usual);
            points.push((beat, time, period));
        }
    }
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (first, last) = (points[0], points[points.len() - 1]);
    let along: Vec<Anchor> = [Anchor(first.0 - 1.0, first.1 - first.2)]
        .into_iter()
        .chain(points.iter().map(|p| Anchor(p.0, p.1)))
        .chain([Anchor(last.0 + 1.0, last.1 + last.2)])
        .collect();
    if along.windows(2).any(|w| w[1].1 <= w[0].1) {
        return None;
    }
    // Kept as the time of every "1", counted from the first one in the track.
    let path = BeatGrid {
        bends: along,
        ..straight.clone()
    };
    let bars = (path.beat_at(0.0) / 4.0).ceil() as i64..=(path.beat_at(end) / 4.0).floor() as i64;
    let first = *bars.start();
    let bends: Vec<Anchor> = bars
        .map(|bar| Anchor((bar - first) as f64 * 4.0, path.time_of(bar as f64 * 4.0)))
        .collect();
    let (a, b) = (bends.first()?, bends.last()?);
    if bends.len() < 2 {
        return None;
    }
    Some(BeatGrid {
        bpm: 60.0 * (b.0 - a.0) / (b.1 - a.1),
        downbeat_s: a.1,
        bends,
    })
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

    /// A burst of noise: a hat, or longer a clap.
    fn noise(out: &mut [f32], at: usize, rate: f64, gain: f32, length_s: f64, seed: usize) {
        let mut x = 0x9E3779B97F4A7C15u64 ^ seed as u64;
        for i in 0..(4.0 * length_s * rate) as usize {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let n = (x >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
            if let Some(o) = out.get_mut(at + i) {
                *o += gain * n * (-(i as f32) / (length_s * rate) as f32).exp();
            }
        }
    }

    /// Four-on-the-floor with its beats at the times `beat(0)`, `beat(1)`...: a clap
    /// on 2 and 4, off-beat hats, and a bass line from beat 32 to 64 and from 96
    /// on, so bars are recognisable.
    pub(crate) fn techno_at(beat: impl Fn(f64) -> f64, secs: f64, rate: u32) -> Mono {
        let r = rate as f64;
        let mut out = vec![0.0f32; (secs * r) as usize];
        for k in 0.. {
            let t = beat(k as f64);
            if t >= secs {
                break;
            }
            let here = (t * r) as usize;
            kick(&mut out, here, r, 0.6);
            noise(&mut out, (beat(k as f64 + 0.5) * r) as usize, r, 0.15, 0.008, k);
            if k % 2 == 1 {
                noise(&mut out, here, r, 0.25, 0.03, k);
            }
            if (32..64).contains(&k) || k >= 96 {
                for i in 0..((beat(k as f64 + 1.0) - t) * r) as usize {
                    if let Some(o) = out.get_mut(here + i) {
                        *o += 0.3 * (2.0 * std::f64::consts::PI * 55.0 * i as f64 / r).sin() as f32;
                    }
                }
            }
        }
        Mono { samples: out, rate }
    }

    pub(crate) fn techno(bpm: f64, start: f64, secs: f64, rate: u32) -> Mono {
        techno_at(|k| start + k * 60.0 / bpm, secs, rate)
    }

    /// The furthest any beat of `grid` is from where it should be.
    fn worst(grid: &BeatGrid, beat: impl Fn(f64) -> f64, beats: usize) -> f64 {
        let first = grid.beat_at(beat(0.0)).round();
        (0..beats)
            .map(|k| (grid.time_of(first + k as f64) - beat(k as f64)).abs())
            .fold(0.0, f64::max)
    }

    #[test]
    fn lands_on_the_kicks_to_a_few_milliseconds() {
        for (bpm, start) in [(124.0, 0.37), (126.5, 0.1), (172.0, 0.2), (98.0, 0.55)] {
            let g = find(&techno(bpm, start, 60.0, 22_050), 85.0, 175.0).unwrap();
            assert!(g.bends.is_empty() && (g.bpm - bpm).abs() < 0.02, "{bpm}: {} BPM", g.bpm);
            let beats = (59.0 * bpm / 60.0) as usize;
            let off = worst(&g, |k| start + k * 60.0 / bpm, beats);
            assert!(off < 0.004, "{bpm}: {:.1} ms off", off * 1000.0);
        }
    }

    #[test]
    fn other_sample_rates_and_the_one() {
        for rate in [22_050, 24_000] {
            let g = find(&techno(125.0, 0.3, 60.0, rate), 85.0, 175.0).unwrap();
            let bar = 4.0 * 0.48;
            let off = (g.downbeat_s - 0.3 + bar / 2.0).rem_euclid(bar) - bar / 2.0;
            assert!(off.abs() < 0.004, "{rate}: the \"1\" is {off:.3} s off");
        }
    }

    #[test]
    fn follows_a_record_that_does_not_run_steadily() {
        // up to 80 ms ahead and behind, like a warped record on a slow motor
        let beat = |k: f64| 0.4 + k * 0.48 + 0.08 * (k / 30.0).sin();
        let g = find(&techno_at(beat, 90.0, 22_050), 85.0, 175.0).unwrap();
        assert!(!g.bends.is_empty());
        let off = worst(&g, beat, 180);
        assert!(off < 0.010, "{:.1} ms off", off * 1000.0);
    }

    #[test]
    fn no_grid_without_a_beat() {
        let rate = 22_050;
        assert_eq!(
            find(
                &Mono {
                    samples: vec![0.0; rate as usize * 20],
                    rate
                },
                85.0,
                175.0
            ),
            None
        );
        // a slow drone
        let drone = (0..rate * 40).map(|i| {
            let t = i as f32 / rate as f32;
            0.2 * (t * 700.0).sin() + 0.2 * (t * 1051.0).sin() * (t * 0.7).sin()
        });
        let drone = Mono {
            samples: drone.collect(),
            rate,
        };
        assert_eq!(find(&drone, 85.0, 175.0), None);
    }

    #[test]
    fn counts_from_the_first_one_in_the_track() {
        let g = from_one(&BeatGrid::straight(120.0, 0.2), 3);
        assert!((g.downbeat_s - 1.7).abs() < 1e-9);
        let bends = vec![Anchor(0.0, 3.0), Anchor(4.0, 5.0), Anchor(8.0, 7.2)];
        let g = from_one(
            &BeatGrid {
                bpm: 115.0,
                downbeat_s: 3.0,
                bends,
            },
            1,
        );
        assert!((g.downbeat_s - 1.5).abs() < 1e-9, "{g:?}");
        assert!((g.time_of(0.0) - 1.5).abs() < 1e-9 && (g.time_of(4.0) - 3.5).abs() < 1e-9);
    }
}
