//! The beat grid: when every beat of a track is.
//!
//! Most dance music was made on a computer and has one tempo from start to end:
//! a tempo and the first "1" say it all. Vinyl rips and music played by hand
//! speed up and slow down a little, and a straight grid slides off the beat. For
//! those the grid *bends*: it also keeps the time of every bar.

use serde::{Deserialize, Serialize};

/// A beat, counted from the first "1" (which is 0), and its time in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Anchor(pub f64, pub f64);

#[derive(Debug, Clone, PartialEq)]
pub struct BeatGrid {
    /// The tempo; of a bending grid, the average.
    pub bpm: f64,
    /// The first "1" of a bar at or after the start, in seconds.
    pub downbeat_s: f64,
    /// Empty for a straight grid. Else at least two, in order; between them the
    /// tempo is even, and before the first and after the last it goes on.
    pub bends: Vec<Anchor>,
}

impl BeatGrid {
    pub fn straight(bpm: f64, downbeat_s: f64) -> BeatGrid {
        BeatGrid {
            bpm,
            downbeat_s,
            bends: Vec::new(),
        }
    }

    /// From the database: `bends` is the JSON written by `bends_json`.
    pub fn stored(bpm: Option<f64>, downbeat_s: Option<f64>, bends: Option<&str>) -> Option<BeatGrid> {
        let bends: Vec<Anchor> = bends.and_then(|b| serde_json::from_str(b).ok()).unwrap_or_default();
        let in_order = bends.windows(2).all(|w| w[1].0 > w[0].0 && w[1].1 > w[0].1);
        Some(BeatGrid {
            bpm: bpm.filter(|b| *b > 0.0)?,
            downbeat_s: downbeat_s?,
            bends: if bends.len() >= 2 && in_order {
                bends
            } else {
                Vec::new()
            },
        })
    }

    pub fn bends_json(&self) -> Option<String> {
        (!self.bends.is_empty()).then(|| serde_json::to_string(&self.bends).expect("plain numbers"))
    }

    /// The two anchors around a place, found by `before(anchor)`.
    fn around(&self, before: impl Fn(&Anchor) -> bool) -> Option<(Anchor, Anchor)> {
        let last = self.bends.len().checked_sub(2)?;
        let i = self.bends.partition_point(before).saturating_sub(1).min(last);
        Some((self.bends[i], self.bends[i + 1]))
    }

    /// When a beat is (0: the first "1"; 0.5: halfway to the next beat).
    pub fn time_of(&self, beat: f64) -> f64 {
        match self.around(|a| a.0 <= beat) {
            Some((a, b)) => a.1 + (beat - a.0) * (b.1 - a.1) / (b.0 - a.0),
            None => self.downbeat_s + beat * 60.0 / self.bpm,
        }
    }

    /// Which beat is at `time_s`, with the fraction of the way to the next.
    pub fn beat_at(&self, time_s: f64) -> f64 {
        match self.around(|a| a.1 <= time_s) {
            Some((a, b)) => a.0 + (time_s - a.1) * (b.0 - a.0) / (b.1 - a.1),
            None => (time_s - self.downbeat_s) * self.bpm / 60.0,
        }
    }

    /// The tempo at a beat.
    pub fn bpm_at(&self, beat: f64) -> f64 {
        match self.around(|a| a.0 <= beat) {
            Some((a, b)) => 60.0 * (b.0 - a.0) / (b.1 - a.1),
            None => self.bpm,
        }
    }

    /// The same grid, `seconds` later.
    pub fn shifted(&self, seconds: f64) -> BeatGrid {
        BeatGrid {
            bpm: self.bpm,
            downbeat_s: self.downbeat_s + seconds,
            bends: self.bends.iter().map(|a| Anchor(a.0, a.1 + seconds)).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_straight_grid() {
        let g = BeatGrid::straight(120.0, 0.25);
        assert_eq!(g.time_of(4.0), 2.25);
        assert_eq!(g.beat_at(2.25), 4.0);
        assert_eq!(g.bpm_at(100.0), 120.0);
        assert_eq!(
            BeatGrid::stored(Some(120.0), Some(0.25), g.bends_json().as_deref()),
            Some(g)
        );
    }

    #[test]
    fn a_bending_grid() {
        // a bar at 120, a bar at 60
        let g = BeatGrid {
            bpm: 80.0,
            downbeat_s: 1.0,
            bends: vec![Anchor(0.0, 1.0), Anchor(4.0, 3.0), Anchor(8.0, 7.0)],
        };
        assert_eq!((g.time_of(2.0), g.time_of(6.0)), (2.0, 5.0));
        // it goes on at both ends
        assert_eq!((g.time_of(-1.0), g.time_of(9.0)), (0.5, 8.0));
        for beat in [-1.0, 0.0, 2.5, 4.0, 7.0, 11.0] {
            assert!((g.beat_at(g.time_of(beat)) - beat).abs() < 1e-9);
        }
        assert_eq!((g.bpm_at(1.0), g.bpm_at(5.0)), (120.0, 60.0));
        assert_eq!(g.shifted(1.0).time_of(2.0), 3.0);
        let json = g.bends_json();
        assert_eq!(json.as_deref(), Some("[[0.0,1.0],[4.0,3.0],[8.0,7.0]]"));
        assert_eq!(BeatGrid::stored(Some(80.0), Some(1.0), json.as_deref()), Some(g));
        // nonsense in the database: a straight grid
        let odd = BeatGrid::stored(Some(80.0), Some(1.0), Some("[[4.0,1.0],[0.0,3.0]]")).unwrap();
        assert!(odd.bends.is_empty());
    }
}
