//! Loudness and an "energy" rating from 1 (calm) to 10 (peak time).
//!
//! Energy is a rule of thumb, not a measurement: louder, busier (more drum hits
//! per second) and brighter (more highs) tracks rate higher. It helps sort a
//! crate; trust your ears over it.

use super::tempo::Onsets;
use super::waveform::Waveform;
use crate::decode::Mono;

/// Average loudness in dB below full scale, over 400 ms blocks, ignoring
/// silence and quiet parts (much like the LUFS measure streaming services use,
/// without its frequency weighting).
pub fn loudness_db(audio: &Mono) -> f64 {
    let block = (audio.rate as f64 * 0.4) as usize;
    if block == 0 || audio.samples.len() < block {
        return -70.0;
    }
    let powers: Vec<f64> = audio
        .samples
        .chunks(block)
        .filter(|c| c.len() == block)
        .map(|c| c.iter().map(|x| (x * x) as f64).sum::<f64>() / block as f64)
        .collect();
    let db = |p: f64| 10.0 * (p + 1e-12).log10();
    let mean = |ps: &mut dyn Iterator<Item = f64>| {
        let (sum, n) = ps.fold((0.0, 0usize), |(s, n), p| (s + p, n + 1));
        if n == 0 { 1e-12 } else { sum / n as f64 }
    };
    let loud_enough = mean(&mut powers.iter().copied().filter(|&p| db(p) > -70.0));
    let gate = db(loud_enough) - 10.0;
    db(mean(&mut powers.iter().copied().filter(|&p| db(p) > gate)))
}

/// Drum hits per second: peaks of the onset curve that stand out.
fn hits_per_second(onsets: &Onsets) -> f64 {
    let v = &onsets.values;
    if v.len() < 3 {
        return 0.0;
    }
    let mean = v.iter().map(|&x| x as f64).sum::<f64>() / v.len() as f64;
    let sd = (v.iter().map(|&x| (x as f64 - mean).powi(2)).sum::<f64>() / v.len() as f64).sqrt();
    let threshold = (mean + sd) as f32;
    let hits = v
        .windows(3)
        .filter(|w| w[1] > threshold && w[1] >= w[0] && w[1] > w[2])
        .count();
    hits as f64 / (v.len() as f64 / onsets.fps)
}

/// 1-10.
pub fn rating(loudness_db: f64, onsets: &Onsets, waveform: &Waveform) -> u8 {
    let loud = ((loudness_db + 20.0) / 14.0).clamp(0.0, 1.0); // -20 dB → 0, -6 dB → 1
    let busy = ((hits_per_second(onsets) - 1.0) / 7.0).clamp(0.0, 1.0);
    let (mut high, mut all) = (0.0f64, 0.0f64);
    for s in &waveform.slices {
        high += s.high as f64;
        all += (s.low as u32 + s.mid as u32 + s.high as u32) as f64;
    }
    let bright = if all > 0.0 {
        ((high / all - 0.05) / 0.3).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (1.0 + 9.0 * (0.5 * loud + 0.3 * busy + 0.2 * bright)).round() as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_scale_sine_is_about_minus_3_db() {
        let rate = 22_050;
        let samples: Vec<f32> = (0..rate * 3)
            .map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / rate as f32).sin())
            .collect();
        let db = loudness_db(&Mono { samples, rate });
        assert!((db + 3.01).abs() < 0.1, "{db}");
    }

    #[test]
    fn louder_busier_music_rates_higher() {
        let quiet = super::super::tempo::tests::techno(122.0, 0.0, 30.0, 22_050);
        let loud = Mono {
            samples: quiet.samples.iter().map(|x| (x * 3.0).clamp(-1.0, 1.0)).collect(),
            rate: quiet.rate,
        };
        let rate = |a: &Mono| {
            let o = super::super::tempo::onsets(a);
            rating(loudness_db(a), &o, &super::super::waveform::compute(a))
        };
        assert!(rate(&loud) > rate(&quiet), "{} vs {}", rate(&loud), rate(&quiet));
    }
}
