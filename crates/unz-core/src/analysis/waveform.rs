//! The waveform players draw: 150 slices a second, each with its loudest sample
//! and how much bass, mids and highs it has (CDJs colour these: blue/red-orange/white
//! in the 3-band view).

use crate::decode::Mono;

pub const SLICES_PER_SECOND: f64 = 150.0;

/// One slice, every value 0-255, scaled to the loudest slice of the track.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Slice {
    pub peak: u8,
    pub low: u8,
    pub mid: u8,
    pub high: u8,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Waveform {
    pub slices: Vec<Slice>,
}

/// A two-pole low-pass (two one-pole filters in a row) at `hz`.
fn low_pass(samples: &[f32], rate: f64, hz: f64) -> Vec<f32> {
    let a = (1.0 - (-2.0 * std::f64::consts::PI * hz / rate).exp()) as f32;
    let (mut y1, mut y2) = (0.0f32, 0.0f32);
    samples
        .iter()
        .map(|&x| {
            y1 += a * (x - y1);
            y2 += a * (y1 - y2);
            y2
        })
        .collect()
}

pub fn compute(audio: &Mono) -> Waveform {
    let rate = audio.rate as f64;
    let s = &audio.samples;
    let low = low_pass(s, rate, 200.0);
    let below_high = low_pass(s, rate, 2_500.0);
    let per = (rate / SLICES_PER_SECOND).max(1.0);
    let count = (s.len() as f64 / per) as usize;
    let mut raw: Vec<[f32; 4]> = Vec::with_capacity(count);
    for i in 0..count {
        let (a, b) = (
            (i as f64 * per) as usize,
            (((i + 1) as f64 * per) as usize).min(s.len()),
        );
        let n = (b - a).max(1) as f32;
        let (mut peak, mut l, mut m, mut h) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for j in a..b {
            peak = peak.max(s[j].abs());
            let (lo, hi) = (low[j], s[j] - below_high[j]);
            let mid = below_high[j] - lo;
            l += lo * lo;
            m += mid * mid;
            h += hi * hi;
        }
        raw.push([peak, (l / n).sqrt(), (m / n).sqrt(), (h / n).sqrt()]);
    }
    let top_peak = raw.iter().map(|r| r[0]).fold(1e-9, f32::max);
    let top_band = raw.iter().map(|r| r[1].max(r[2]).max(r[3])).fold(1e-9, f32::max);
    let byte = |x: f32, top: f32| ((x / top).clamp(0.0, 1.0) * 255.0).round() as u8;
    Waveform {
        slices: raw
            .iter()
            .map(|r| Slice {
                peak: byte(r[0], top_peak),
                low: byte(r[1], top_band),
                mid: byte(r[2], top_band),
                high: byte(r[3], top_band),
            })
            .collect(),
    }
}

impl Waveform {
    /// `columns` slices for an overview, each the loudest of the slices it covers.
    pub fn overview(&self, columns: usize) -> Vec<Slice> {
        if self.slices.is_empty() || columns == 0 {
            return Vec::new();
        }
        (0..columns)
            .map(|c| {
                let a = c * self.slices.len() / columns;
                let b = ((c + 1) * self.slices.len() / columns)
                    .max(a + 1)
                    .min(self.slices.len());
                self.slices[a..b].iter().fold(Slice::default(), |acc, s| Slice {
                    peak: acc.peak.max(s.peak),
                    low: acc.low.max(s.low),
                    mid: acc.mid.max(s.mid),
                    high: acc.high.max(s.high),
                })
            })
            .collect()
    }

    /// Stored form: "UW1", then 4 bytes per slice.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(3 + self.slices.len() * 4);
        out.extend(b"UW1");
        for s in &self.slices {
            out.extend([s.peak, s.low, s.mid, s.high]);
        }
        out
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Waveform> {
        let body = bytes.strip_prefix(b"UW1")?;
        Some(Waveform {
            slices: body
                .as_chunks::<4>()
                .0
                .iter()
                .map(|&[peak, low, mid, high]| Slice { peak, low, mid, high })
                .collect(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bass_and_hiss_land_in_their_bands() {
        let rate = 22_050u32;
        let mut samples: Vec<f32> = (0..rate)
            .map(|i| (2.0 * std::f32::consts::PI * 60.0 * i as f32 / rate as f32).sin() * 0.8)
            .collect();
        // second second: a high tone instead
        samples.extend((0..rate).map(|i| (2.0 * std::f32::consts::PI * 6_000.0 * i as f32 / rate as f32).sin() * 0.8));
        let w = compute(&Mono { samples, rate });
        assert_eq!(w.slices.len(), 300);
        let (a, b) = (w.slices[75], w.slices[225]);
        assert!(a.low > 150 && a.high < 20, "{a:?}");
        assert!(b.high > 150 && b.low < 20, "{b:?}");
        assert_eq!(Waveform::from_bytes(&w.to_bytes()), Some(w.clone()));
        assert_eq!(w.overview(10).len(), 10);
    }
}
