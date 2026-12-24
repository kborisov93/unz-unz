//! What the model listens to: a mel spectrogram, made exactly the way Essentia
//! makes it for its TensorFlow music models (`TensorflowInputMusiCNN`), since
//! that's what the model learned from.
//!
//! - audio at 16 kHz, mono (resampled by straight-line interpolation, like
//!   Essentia's `MonoLoader(resampleQuality=4)` used with these models);
//! - frames of 512 samples every 256 (16 ms), the first centred on sample 0;
//! - a Hann window, then the power spectrum (|X|²);
//! - 96 mel bands from 0 to 8000 Hz (Slaney's scale, each triangle scaled to
//!   the same area);
//! - `log10(1 + 10000·energy)`, which squeezes loud and quiet together like ears do.
//!
//! The model takes 128 frames (about 2 s) at a time: a "patch".

use std::f32::consts::PI;

use crate::decode::Mono;

pub const RATE: u32 = 16_000;
pub const BANDS: usize = 96;
const FRAME: usize = 512;
const HOP: usize = 256;
/// Frames in a patch, and frames between patches (Essentia's defaults).
pub const PATCH: usize = 128;
pub const PATCH_HOP: usize = 62;
/// Seconds between patches.
pub const PATCH_HOP_S: f64 = (PATCH_HOP * HOP) as f64 / RATE as f64;

/// To 16 kHz.
pub fn to_16k(audio: &Mono) -> Vec<f32> {
    resampled(audio, RATE)
}

/// To another sample rate by straight-line interpolation between neighbouring samples.
pub(crate) fn resampled(audio: &Mono, rate: u32) -> Vec<f32> {
    if audio.rate == rate {
        return audio.samples.clone();
    }
    let step = audio.rate as f64 / rate as f64;
    let n = (audio.samples.len() as f64 / step) as usize;
    let s = &audio.samples;
    (0..n)
        .map(|i| {
            let pos = i as f64 * step;
            let j = pos as usize;
            let t = (pos - j as f64) as f32;
            let a = s[j];
            let b = *s.get(j + 1).unwrap_or(&a);
            a + (b - a) * t
        })
        .collect()
}

pub(crate) fn hz_to_mel(f: f64) -> f64 {
    let (f_sp, min_log_hz) = (200.0 / 3.0, 1000.0);
    let logstep = 6.4f64.ln() / 27.0;
    if f < min_log_hz {
        f / f_sp
    } else {
        min_log_hz / f_sp + (f / min_log_hz).ln() / logstep
    }
}

pub(crate) fn mel_to_hz(m: f64) -> f64 {
    let (f_sp, min_log_hz) = (200.0 / 3.0, 1000.0);
    let min_log_mel = min_log_hz / f_sp;
    let logstep = 6.4f64.ln() / 27.0;
    if m < min_log_mel {
        m * f_sp
    } else {
        min_log_hz * (logstep * (m - min_log_mel)).exp()
    }
}

/// One mel band: the first spectrum bin it covers and its weights from there.
struct Band {
    first: usize,
    weights: Vec<f32>,
}

/// 96 triangles over the 257 bins of a 512-sample spectrum. Each covers only a
/// few bins, so only those are kept.
fn filterbank() -> Vec<Band> {
    let (lo, hi) = (hz_to_mel(0.0), hz_to_mel(8000.0));
    let edges: Vec<f64> = (0..BANDS + 2)
        .map(|i| mel_to_hz(lo + (hi - lo) * i as f64 / (BANDS + 1) as f64))
        .collect();
    let bins = FRAME / 2 + 1;
    (0..BANDS)
        .map(|b| {
            let (l, c, r) = (edges[b], edges[b + 1], edges[b + 2]);
            let all: Vec<f32> = (0..bins)
                .map(|k| {
                    let f = k as f64 * RATE as f64 / FRAME as f64;
                    let w = if f > l && f <= c {
                        (f - l) / (c - l)
                    } else if f > c && f < r {
                        (r - f) / (r - c)
                    } else {
                        0.0
                    };
                    (w * 2.0 / (r - l)) as f32
                })
                .collect();
            let first = all.iter().position(|w| *w != 0.0).unwrap_or(0);
            let last = all.iter().rposition(|w| *w != 0.0).unwrap_or(0);
            Band {
                first,
                weights: all[first..=last.max(first)].to_vec(),
            }
        })
        .collect()
}

/// The mel spectrogram: one row of 96 bands every 16 ms.
pub fn spectrogram(audio16k: &[f32]) -> Vec<[f32; BANDS]> {
    let bank = filterbank();
    let window: Vec<f32> = (0..FRAME)
        .map(|i| 0.5 - 0.5 * (2.0 * PI * i as f32 / (FRAME - 1) as f32).cos())
        .collect();
    let mut planner = realfft::RealFftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(FRAME);
    let (mut buf, mut spectrum) = (fft.make_input_vec(), fft.make_output_vec());
    let mut power = vec![0f32; FRAME / 2 + 1];
    let mut rows = Vec::with_capacity(audio16k.len() / HOP + 1);
    // the first frame is centred on the first sample (half of it is silence)
    let mut start = -((FRAME / 2) as i64);
    while start < audio16k.len() as i64 {
        for (i, slot) in buf.iter_mut().enumerate() {
            let j = start + i as i64;
            let x = if j >= 0 {
                audio16k.get(j as usize).copied().unwrap_or(0.0)
            } else {
                0.0
            };
            *slot = x * window[i];
        }
        fft.process(&mut buf, &mut spectrum).expect("FFT sizes match");
        for (p, c) in power.iter_mut().zip(&spectrum) {
            *p = c.norm_sqr();
        }
        let mut row = [0f32; BANDS];
        for (value, band) in row.iter_mut().zip(&bank) {
            let energy: f32 = band.weights.iter().zip(&power[band.first..]).map(|(w, p)| w * p).sum();
            *value = (1.0 + 10_000.0 * energy).log10();
        }
        rows.push(row);
        start += HOP as i64;
    }
    rows
}

/// Patches of 128 rows, every `PATCH_HOP` rows (`every`: only every n-th
/// patch, to save time on long tracks), flattened for the model. Returns the
/// data and the number of patches; a last, shorter patch is left out.
pub fn patches(rows: &[[f32; BANDS]], every: usize) -> (Vec<f32>, usize) {
    if rows.len() < PATCH {
        return (Vec::new(), 0);
    }
    let all = (rows.len() - PATCH) / PATCH_HOP + 1;
    let chosen: Vec<usize> = (0..all).step_by(every.max(1)).collect();
    let mut data = Vec::with_capacity(chosen.len() * PATCH * BANDS);
    for p in &chosen {
        for row in &rows[p * PATCH_HOP..p * PATCH_HOP + PATCH] {
            data.extend_from_slice(row);
        }
    }
    (data, chosen.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tone_lights_up_its_own_band() {
        // 1 kHz for a second at 16 kHz
        let tone: Vec<f32> = (0..16_000)
            .map(|i| (2.0 * PI * 1000.0 * i as f32 / 16_000.0).sin() * 0.5)
            .collect();
        let rows = spectrogram(&tone);
        // frames start every 256 samples from -256 while they start inside the audio
        assert_eq!(rows.len(), 64);
        let middle = rows[30];
        let loudest = (0..BANDS).max_by(|&a, &b| middle[a].total_cmp(&middle[b])).unwrap();
        // 1 kHz sits at mel 15, so in band 15 of 0..96 on Slaney's scale
        let centre_hz = mel_to_hz(hz_to_mel(8000.0) * (loudest + 1) as f64 / (BANDS + 1) as f64);
        assert!(
            (centre_hz - 1000.0).abs() < 120.0,
            "loudest band centred at {centre_hz} Hz"
        );
    }

    #[test]
    fn resampling_keeps_the_length_in_seconds() {
        let audio = Mono {
            samples: vec![0.25; 44_100 * 3],
            rate: 44_100,
        };
        let out = to_16k(&audio);
        assert_eq!(out.len(), 48_000);
        assert!(out.iter().all(|s| (*s - 0.25).abs() < 1e-6));
    }

    #[test]
    fn patches_overlap_and_drop_the_short_end() {
        let rows = vec![[0f32; BANDS]; PATCH + PATCH_HOP * 3 + 10];
        assert_eq!(patches(&rows, 1).1, 4);
        assert_eq!(patches(&rows, 3).1, 2);
        assert_eq!(patches(&rows[..PATCH - 1], 1).1, 0);
    }
}
