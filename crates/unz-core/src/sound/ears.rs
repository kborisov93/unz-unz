//! Small "ears" on top of the big model: which sounds are in a track (a 303, a
//! hoover, singing, sampled breaks...), and how much energy it has.
//!
//! The big model turns every 2 seconds of audio into 1280 numbers. An ear is one
//! weight for each of them: multiply, add up, and the result says how much those 2
//! seconds sound like, say, a hoover. That's all there is at run time; the work was
//! in finding the weights (outside the app, see learning note 21):
//!
//! - synthesizers made 303s, hoovers, reeses and supersaws, and sample packs gave
//!   real ones, pianos, voices and breaks. They were mixed into real tracks at many
//!   levels, with ordinary basses and synths as decoys;
//! - real tracks taught them too, and served as the test: on artists they had never
//!   heard, `Vocal` told tracks with and without apart 98% of the time, `Breaks` 92%,
//!   `Acid` 89%. The rarer sounds could only be tested on mixes.

use std::sync::LazyLock;

use serde::{Deserialize, Serialize};

use super::model::EMBEDDING;
use crate::analysis::energy::tempo_for_energy;

/// The sounds, in the order of the weights, and from which score one counts.
const SOUNDS: [(&str, f32); 10] = [
    ("Acid", 1.5),
    ("Breaks", 4.3),
    (VOCAL, 0.6),
    ("Robot voice", 0.1),
    ("Hoover", 1.0),
    ("Reese bass", 0.6),
    ("Supersaw", 0.6),
    ("Piano", 0.1),
    ("Strings", -0.2),
    ("Siren", -0.3),
];

pub const VOCAL: &str = "Vocal";

/// Loudness (dB), drum hits per second and tempo in the energy, after the 1280.
const ENERGY_FACTS: [f64; 3] = [0.162_451, 0.269_978, 0.037_533];

/// One row per sound and one for the energy: 1280 weights and what to add.
static WEIGHTS: LazyLock<Vec<f32>> = LazyLock::new(|| super::from_blob(include_bytes!("ears.bin")));

/// The names of the sounds the app can hear by itself.
pub fn names() -> impl Iterator<Item = &'static str> {
    SOUNDS.iter().map(|(name, _)| *name)
}

/// A sound heard in a track.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeardSound {
    pub name: String,
    /// How sure, 0.5 (just enough) to 1.
    pub sure: f32,
    /// Where it's clearest, in seconds.
    pub at_s: Option<f64>,
}

fn weigh(row: usize, embedding: &[f32]) -> f32 {
    let row = &WEIGHTS[row * (EMBEDDING + 1)..][..EMBEDDING + 1];
    row.iter().zip(embedding).map(|(w, x)| w * x).sum::<f32>() + row[EMBEDDING]
}

/// The average of the best 7% of a track's snippets (3 at least): a sound needn't
/// play all the time, but one odd moment isn't enough.
fn best(scores: &[f32]) -> f32 {
    let mut sorted = scores.to_vec();
    sorted.sort_by(|a, b| b.total_cmp(a));
    let n = ((scores.len() as f32 * 0.07).round() as usize).clamp(3, scores.len().max(3));
    let top = &sorted[..n.min(sorted.len())];
    top.iter().sum::<f32>() / top.len().max(1) as f32
}

/// The sounds in a track. `embeddings`: 1280 numbers for each snippet, one after the
/// other; `step_s`: from the start of one snippet to the next.
pub fn sounds(embeddings: &[f32], step_s: f64) -> Vec<HeardSound> {
    let (snippets, _) = embeddings.as_chunks::<EMBEDDING>();
    if snippets.is_empty() {
        return Vec::new();
    }
    SOUNDS
        .iter()
        .enumerate()
        .filter_map(|(row, (name, from))| {
            let scores: Vec<f32> = snippets.iter().map(|e| weigh(row, e)).collect();
            let over = best(&scores) - from;
            let clearest = (0..scores.len()).max_by(|&a, &b| scores[a].total_cmp(&scores[b]))?;
            (over >= 0.0).then(|| HeardSound {
                name: (*name).to_string(),
                sure: 1.0 / (1.0 + (-over).exp()),
                at_s: Some(clearest as f64 * step_s),
            })
        })
        .collect()
}

/// The energy, 1-10, from the average of a track's snippets and what the analysis
/// measured. The scale is spread so that a library of club music fills it: half
/// of the tracks are above 5.5.
pub fn energy(embedding: &[f32], loudness_db: f64, hits_per_second: f64, bpm: Option<f64>) -> u8 {
    let facts = [loudness_db, hits_per_second, tempo_for_energy(bpm)];
    let heard = weigh(SOUNDS.len(), embedding) as f64;
    let sum = heard + facts.iter().zip(ENERGY_FACTS).map(|(x, w)| x * w).sum::<f64>();
    sum.round().clamp(1.0, 10.0) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_weights_fit_the_model() {
        assert_eq!(WEIGHTS.len(), (SOUNDS.len() + 1) * (EMBEDDING + 1));
        assert!(WEIGHTS.iter().all(|w| w.is_finite()));
    }

    /// A snippet that sounds as much like `row` as its weights allow.
    fn typical(row: usize, strength: f32) -> Vec<f32> {
        let w = &WEIGHTS[row * (EMBEDDING + 1)..][..EMBEDDING];
        let size: f32 = w.iter().map(|x| x * x).sum();
        w.iter().map(|x| x / size * strength).collect()
    }

    #[test]
    fn a_sound_in_a_part_of_the_track_is_found_with_its_place() {
        let hoover = names().position(|n| n == "Hoover").unwrap();
        let mut track = vec![0.0; 60 * EMBEDDING];
        for snippet in 40..46 {
            let strength = if snippet == 43 { 60.0 } else { 40.0 };
            track[snippet * EMBEDDING..][..EMBEDDING].copy_from_slice(&typical(hoover, strength));
        }
        let heard = sounds(&track, 5.0);
        let found = heard.iter().find(|s| s.name == "Hoover").expect("no hoover");
        assert_eq!(found.at_s, Some(215.0));
        assert!(found.sure > 0.9);
        // one moment alone doesn't count
        let mut once = vec![0.0; 60 * EMBEDDING];
        once[..EMBEDDING].copy_from_slice(&typical(hoover, 2.0));
        assert!(!sounds(&once, 5.0).iter().any(|s| s.name == "Hoover"));
        assert!(sounds(&[], 5.0).is_empty());
    }

    #[test]
    fn energy_rises_with_the_drums_and_stays_on_the_scale() {
        let e = vec![0.0; EMBEDDING];
        assert!(energy(&e, -8.0, 9.0, Some(140.0)) > energy(&e, -14.0, 3.0, Some(110.0)));
        assert_eq!(energy(&typical(SOUNDS.len(), 100.0), -8.0, 9.0, None), 10);
        assert_eq!(energy(&typical(SOUNDS.len(), -100.0), -8.0, 9.0, None), 1);
    }
}
