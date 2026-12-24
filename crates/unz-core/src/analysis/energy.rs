//! Loudness and an "energy" rating from 1 (calm) to 10 (peak time).
//!
//! This is the first, rough rating, from what can be measured: how loud the track is,
//! how many drum hits a second it has, and how fast it is. Club music is all loud and
//! busy, so that alone can't tell a deep track from a hard one. Once the sound model
//! has heard the track, `sound::ears::energy` rates it again and that one counts.

use super::tempo::Onsets;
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
pub fn hits_per_second(onsets: &Onsets) -> f64 {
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

/// 1-10, without the sound model. The weights are fitted to tracks known to be calm or
/// hard, and spread so that half of a library of club music is above 5.5.
pub fn rating(loudness_db: f64, hits_per_second: f64, bpm: Option<f64>) -> u8 {
    let sum = 0.3392 * loudness_db + 0.5906 * hits_per_second + 0.1039 * tempo_for_energy(bpm) - 7.4016;
    sum.round().clamp(1.0, 10.0) as u8
}

/// The tempo as the energy ratings take it: beatless counts as slow, and beyond 160
/// faster isn't more (drum & bass is often felt at half its tempo).
pub fn tempo_for_energy(bpm: Option<f64>) -> f64 {
    bpm.unwrap_or(100.0).clamp(85.0, 160.0)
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
        let quiet = super::super::beats::tests::techno(122.0, 0.0, 30.0, 22_050);
        let loud = Mono {
            samples: quiet.samples.iter().map(|x| (x * 3.0).clamp(-1.0, 1.0)).collect(),
            rate: quiet.rate,
        };
        let rate = |a: &Mono| {
            let hits = hits_per_second(&super::super::tempo::onsets(a));
            rating(loudness_db(a), hits, Some(122.0))
        };
        assert!(rate(&loud) > rate(&quiet), "{} vs {}", rate(&loud), rate(&quiet));
    }

    #[test]
    fn loud_club_tracks_do_not_all_rate_the_same() {
        // about the calmest, the middle and the hardest tenth of a real library
        let levels = [(-13.0, 4.0, 118.0), (-10.5, 5.5, 130.0), (-8.5, 6.5, 145.0)]
            .map(|(db, hits, bpm)| rating(db, hits, Some(bpm)));
        assert!(levels[0] + 2 <= levels[1] && levels[1] + 2 <= levels[2], "{levels:?}");
        assert_eq!(rating(-40.0, 0.0, None), 1);
    }
}
