//! Automatic cue points and loops.
//!
//! Dance music is built in phrases of 8, 16 or 32 bars, and the big moments
//! (the bass coming in, a breakdown, the drop) happen at phrase starts. We
//! measure each bar's loudness, overall and in the bass, and look at every
//! 8-bar boundary: a big jump up is a drop, a big fall a breakdown.
//!
//! - Memory cues: where the music starts, every drop and breakdown.
//! - Hot cue A: the start (mix in here), with an 8-bar loop memory cue there.
//! - Hot cue B: the first drop.
//! - Hot cue C: the mix-out point, the last breakdown or 32 bars before the end.

use serde::{Deserialize, Serialize};

use crate::decode::Mono;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cue {
    pub time_s: f64,
    /// 0 = A, 1 = B, 2 = C...; `None`: a memory cue.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hot: Option<u8>,
    /// A loop of this length, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_s: Option<f64>,
    pub label: String,
}

impl Cue {
    pub fn hot_letter(&self) -> Option<char> {
        self.hot.map(|h| (b'A' + h) as char)
    }
}

/// Loudness of each bar in dB: (overall, bass).
fn bar_levels(audio: &Mono, first_bar_s: f64, bar_s: f64) -> Vec<(f64, f64)> {
    let rate = audio.rate as f64;
    let a = (1.0 - (-2.0 * std::f64::consts::PI * 150.0 / rate).exp()) as f32;
    let mut y = 0.0f32;
    let low: Vec<f32> = audio
        .samples
        .iter()
        .map(|&x| {
            y += a * (x - y);
            y
        })
        .collect();
    let bars = ((audio.duration_s() - first_bar_s) / bar_s).floor().max(0.0) as usize;
    let level = |sig: &[f32], from: usize, to: usize| {
        let part = &sig[from.min(to)..to];
        10.0 * (part.iter().map(|x| (x * x) as f64).sum::<f64>() / part.len().max(1) as f64 + 1e-12).log10()
    };
    (0..bars)
        .map(|b| {
            let from = ((first_bar_s + b as f64 * bar_s) * rate) as usize;
            let to = (((first_bar_s + (b + 1) as f64 * bar_s) * rate) as usize).min(audio.samples.len());
            (level(&audio.samples, from, to), level(&low, from, to))
        })
        .collect()
}

/// Places cues on the grid given by `bpm` and the first downbeat.
pub fn place(audio: &Mono, bpm: f64, downbeat_s: f64) -> Vec<Cue> {
    let bar_s = 4.0 * 60.0 / bpm;
    // count bars from the first whole bar at or after the start of the file
    let first = downbeat_s.rem_euclid(bar_s);
    let levels = bar_levels(audio, first, bar_s);
    if levels.len() < 8 {
        return Vec::new();
    }
    // milliseconds are as exact as players store cues
    let ms = |t: f64| (t * 1000.0).round() / 1000.0;
    let at = |bar: usize| ms(first + bar as f64 * bar_s);
    let loudest = levels.iter().map(|l| l.0).fold(f64::MIN, f64::max);
    let has_music = |l: &(f64, f64)| l.0 > loudest - 30.0;
    let start = levels.iter().position(has_music).unwrap_or(0);
    let end = levels.iter().rposition(has_music).unwrap_or(levels.len() - 1) + 1;

    // changes at each 8-bar boundary, counted from the start of the music
    let mean = |range: std::ops::Range<usize>, pick: fn(&(f64, f64)) -> f64| {
        let part = &levels[range];
        part.iter().map(pick).sum::<f64>() / part.len().max(1) as f64
    };
    let mut changes: Vec<(usize, f64)> = Vec::new();
    let mut bar = start + 8;
    while bar + 8 <= end {
        let bass = mean(bar..bar + 8, |l| l.1) - mean(bar - 8..bar, |l| l.1);
        let all = mean(bar..bar + 8, |l| l.0) - mean(bar - 8..bar, |l| l.0);
        changes.push((bar, bass + 0.5 * all));
        bar += 8;
    }
    let drops: Vec<usize> = changes.iter().filter(|c| c.1 >= 6.0).map(|c| c.0).collect();
    let breaks: Vec<usize> = changes.iter().filter(|c| c.1 <= -6.0).map(|c| c.0).collect();

    let mut cues = vec![
        Cue {
            time_s: at(start),
            hot: Some(0),
            loop_s: None,
            label: "Start".into(),
        },
        Cue {
            time_s: at(start),
            hot: None,
            loop_s: Some(ms(8.0 * bar_s)),
            label: "Intro loop".into(),
        },
    ];
    if let Some(&drop) = drops.iter().find(|&&b| b >= start + 16).or(drops.first()) {
        cues.push(Cue {
            time_s: at(drop),
            hot: Some(1),
            loop_s: None,
            label: "Drop".into(),
        });
    }
    let late = start + (end - start) * 3 / 5;
    let mix_out = breaks
        .iter()
        .rev()
        .find(|&&b| b >= late)
        .copied()
        .or_else(|| (end >= start + 48).then(|| end - 32));
    if let Some(out) = mix_out {
        cues.push(Cue {
            time_s: at(out),
            hot: Some(2),
            loop_s: None,
            label: "Mix out".into(),
        });
    }
    for (bar, label) in drops
        .iter()
        .map(|&b| (b, "Drop"))
        .chain(breaks.iter().map(|&b| (b, "Breakdown")))
    {
        cues.push(Cue {
            time_s: at(bar),
            hot: None,
            loop_s: None,
            label: label.into(),
        });
    }
    // memory cues in time order, at most 10, after the hot cues
    let (mut hot, mut memory): (Vec<Cue>, Vec<Cue>) = cues.into_iter().partition(|c| c.hot.is_some());
    memory.sort_by(|a, b| a.time_s.total_cmp(&b.time_s));
    memory.truncate(10);
    hot.extend(memory);
    hot
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::tempo::tests::techno;

    #[test]
    fn cues_sit_on_bars_at_the_changes() {
        // techno(): bass from beat 32 (bar 8) to beat 64 (bar 16), again from beat 96 (bar 24)
        let audio = techno(125.0, 0.2, 60.0 * 4.0 * 40.0 / 125.0, 22_050);
        let cues = place(&audio, 125.0, 0.2);
        let bar = 4.0 * 60.0 / 125.0;
        let start = cues.iter().find(|c| c.hot == Some(0)).unwrap();
        assert!((start.time_s - 0.2).abs() < 1e-3);
        // the bass at bar 8 is only 8 bars in: still the intro; the drop is the return at bar 24
        let drop = cues.iter().find(|c| c.hot == Some(1)).unwrap();
        assert!((drop.time_s - (0.2 + 24.0 * bar)).abs() < 1e-3, "{cues:#?}");
        assert!(
            cues.iter()
                .any(|c| c.label == "Drop" && c.hot.is_none() && (c.time_s - (0.2 + 8.0 * bar)).abs() < 1e-3)
        );
        assert!(
            cues.iter()
                .any(|c| c.label == "Breakdown" && (c.time_s - (0.2 + 16.0 * bar)).abs() < 1e-3)
        );
        let json = serde_json::to_string(&cues).unwrap();
        assert_eq!(serde_json::from_str::<Vec<Cue>>(&json).unwrap(), cues);
    }
}
