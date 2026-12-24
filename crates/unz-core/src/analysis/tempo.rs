//! Onsets: how busy the drums are, for the energy rating.
//!
//! The track is cut into short overlapping slices (FFT), and for each we measure how
//! much louder it got than the one before, summed over all frequencies ("spectral
//! flux"). Kicks, claps and hats make sharp peaks. (The beat grid is found in
//! `beats`.)

use realfft::RealFftPlanner;

use crate::decode::Mono;

/// Slice length and step for the onset curve (at about 22 kHz: 46 ms and 5.8 ms).
const FRAME: usize = 1024;
const HOP: usize = 128;

/// The peak curve: one value per `HOP` samples.
pub struct Onsets {
    pub values: Vec<f32>,
    /// Values per second.
    pub fps: f64,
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
    for f in 0..frames {
        let start = f * HOP;
        for ((x, s), w) in input.iter_mut().zip(&audio.samples[start..start + FRAME]).zip(&window) {
            *x = s * w;
        }
        fft.process(&mut input, &mut output).expect("sizes match");
        let mut sum = 0.0f32;
        for (k, c) in output[..top].iter().enumerate() {
            // log compression: quiet details count, loud ones don't swamp everything
            current[k] = (1.0 + 1000.0 * c.norm() / FRAME as f32).ln();
            let rise = (current[k] - previous[k]).max(0.0);
            sum += if k <= kick { 2.0 * rise } else { rise };
        }
        std::mem::swap(&mut previous, &mut current);
        flux.push(if f == 0 { 0.0 } else { sum });
    }
    let fps = audio.rate as f64 / HOP as f64;
    Onsets {
        values: peaks_only(&flux),
        fps,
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
