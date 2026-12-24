//! "Beat This!" (Foscarin, Schlüter, Widmer: ISMIR 2024, JKU Linz; MIT licence),
//! the small version: a neural network that hears where the beats are and which
//! one is the "1" of the bar. It knows music (that the snare sits on 2 and 4, say),
//! which no rule about loudness does. It says so 50 times a second; the exact
//! place, to the millisecond, comes from the sound itself (see `beats`).
//!
//! It's 10 MB and built into the program. It listens to 30 seconds at a time.

use std::sync::{Arc, LazyLock};

use anyhow::{Context as _, Result};
use realfft::RealFftPlanner;
use tract_onnx::prelude::*;

const MODEL: &[u8] = include_bytes!("model/beat_this_small0.onnx");

/// The model's own sample rate, and samples per frame (20 ms).
pub const RATE: u32 = 22_050;
const HOP: usize = 441;
pub const FPS: f64 = 50.0;
const FRAME: usize = 1024;
const BANDS: usize = 128;
/// Frames the model takes at once; it's unsure about the first and last few.
const INPUT: usize = 1500;
const BORDER: usize = 6;
/// Frames of one excerpt that count.
pub const EXCERPT: usize = INPUT - 2 * BORDER;

/// How likely a beat, and a "1", are in each frame: 0-1.
pub struct Heard {
    pub beat: Vec<f32>,
    pub one: Vec<f32>,
}

type Plan = Arc<TypedSimplePlan>;

static PLAN: LazyLock<Result<Plan, String>> = LazyLock::new(|| load().map_err(|e| format!("{e:#}")));

fn load() -> Result<Plan> {
    tract_onnx::onnx()
        .model_for_read(&mut &MODEL[..])?
        .with_input_fact(0, f32::fact([1, INPUT, BANDS]).into())?
        .into_optimized()?
        .into_runnable()
}

/// Frames in audio of this many samples.
pub fn frames(samples: usize) -> usize {
    samples / HOP + 1
}

/// Listens to the excerpt of `audio` (at `RATE`) that starts at frame `from`.
pub fn hear(audio: &[f32], from: usize) -> Result<Heard> {
    let plan = PLAN.as_ref().map_err(|e| anyhow::anyhow!("the beat model: {e}"))?;
    let input = tract_ndarray::Array3::from_shape_vec((1, INPUT, BANDS), spectrogram(audio, from))?;
    let input: Tensor = input.into();
    let out = plan.run(tvec!(input.into()))?;
    let logits = out[0].to_plain_array_view::<f32>()?;
    let logits = logits.as_slice().context("beats")?;
    let n = EXCERPT.min(frames(audio.len()).saturating_sub(from));
    let part = logits.as_chunks::<2>().0[BORDER..BORDER + n].iter();
    let likely = |x: f32| 1.0 / (1.0 + (-x).exp());
    Ok(Heard {
        beat: part.clone().map(|v| likely(v[0])).collect(),
        one: part.map(|v| likely(v[1])).collect(),
    })
}

/// The mel bands (Slaney's scale, 30 to 11000 Hz): first bin and weights of each.
static BANK: LazyLock<Vec<(usize, Vec<f32>)>> = LazyLock::new(|| {
    use crate::sound::mel::{hz_to_mel, mel_to_hz};
    let (lo, hi) = (hz_to_mel(30.0), hz_to_mel(11_000.0));
    let edge = |i: usize| mel_to_hz(lo + (hi - lo) * i as f64 / (BANDS + 1) as f64);
    (0..BANDS)
        .map(|b| {
            let (l, c, r) = (edge(b), edge(b + 1), edge(b + 2));
            let weight = |k: usize| {
                let f = k as f64 * RATE as f64 / FRAME as f64;
                ((f - l) / (c - l)).min((r - f) / (r - c)).max(0.0) as f32
            };
            let all: Vec<f32> = (0..=FRAME / 2).map(weight).collect();
            let first = all.iter().position(|w| *w > 0.0).unwrap_or(0);
            let last = all.iter().rposition(|w| *w > 0.0).unwrap_or(0);
            (first, all[first..=last].to_vec())
        })
        .collect()
});

/// What the model sees, made as it was for its training: `INPUT` rows of 128
/// bands, from `BORDER` frames before `from`. Rows outside the track are 0.
fn spectrogram(audio: &[f32], from: usize) -> Vec<f32> {
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FRAME);
    let window: Vec<f32> = (0..FRAME)
        .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / FRAME as f64).cos()) as f32)
        .collect();
    let (mut buf, mut spectrum) = (fft.make_input_vec(), fft.make_output_vec());
    let mut out = vec![0f32; INPUT * BANDS];
    let (len, count) = (audio.len() as i64, frames(audio.len()));
    for (row, values) in out.as_chunks_mut::<BANDS>().0.iter_mut().enumerate() {
        let Some(frame) = (from + row).checked_sub(BORDER).filter(|f| *f < count) else {
            continue;
        };
        let start = (frame * HOP) as i64 - (FRAME / 2) as i64;
        for (i, slot) in buf.iter_mut().enumerate() {
            // past the ends the sound is mirrored
            let j = (start + i as i64).abs();
            let j = if j >= len { 2 * (len - 1) - j } else { j };
            *slot = usize::try_from(j).ok().and_then(|j| audio.get(j)).unwrap_or(&0.0) * window[i];
        }
        fft.process(&mut buf, &mut spectrum).expect("FFT sizes match");
        for (value, (first, weights)) in values.iter_mut().zip(BANK.iter()) {
            let level: f32 = weights.iter().zip(&spectrum[*first..]).map(|(w, c)| w * c.norm()).sum();
            *value = (1000.0 * level / (FRAME as f32).sqrt()).ln_1p();
        }
    }
    out
}
