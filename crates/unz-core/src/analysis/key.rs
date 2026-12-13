//! Musical key.
//!
//! Every note is one of 12 pitch classes (C, C#, D ... B) in some octave. We add
//! up how much of each pitch class sounds over the whole track (a "chroma"
//! profile), then compare it with how often each note is used in each of the 24
//! major and minor keys (key profiles). The best-matching key wins.
//!
//! Expect it to be right about half the time, and a neighbour on the Camelot
//! wheel (still mixable) most other times: on 16 tagged tracks, 7 matched and
//! 6 were one step off. Key detection is hard for every program. DJs mostly write keys as Camelot codes ("8A"),
//! where neighbouring numbers mix well.

use realfft::RealFftPlanner;

use crate::config::KeyNotation;
use crate::decode::Mono;

/// A key: pitch class of the tonic (0 = C ... 11 = B) and major or minor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    pub tonic: u8,
    pub minor: bool,
}

const NAMES: [&str; 12] = ["C", "Db", "D", "Eb", "E", "F", "F#", "G", "Ab", "A", "Bb", "B"];

impl Key {
    /// Camelot number 1-12: C major and A minor are 8, each fifth up adds one.
    pub fn camelot_number(self) -> u8 {
        let major_tonic = if self.minor { (self.tonic + 3) % 12 } else { self.tonic };
        ((major_tonic as u32 * 7 % 12 + 7) % 12 + 1) as u8
    }

    /// "8A" (minor) or "8B" (major).
    pub fn camelot(self) -> String {
        format!("{}{}", self.camelot_number(), if self.minor { "A" } else { "B" })
    }

    /// "Am", "C", "F#m".
    pub fn musical(self) -> String {
        format!("{}{}", NAMES[self.tonic as usize], if self.minor { "m" } else { "" })
    }

    /// Open Key: C major is "1d", A minor "1m".
    pub fn open_key(self) -> String {
        let n = (self.camelot_number() as u32 + 12 - 8) % 12 + 1;
        format!("{n}{}", if self.minor { "m" } else { "d" })
    }

    pub fn written(self, notation: KeyNotation) -> String {
        match notation {
            KeyNotation::Camelot => self.camelot(),
            KeyNotation::Musical => self.musical(),
            KeyNotation::OpenKey => self.open_key(),
        }
    }

    /// Reads a key as tags and DJ software write it: "8A", "Am", "A minor",
    /// "F#m", "Gbm", "Abmin", "1d", "C maj".
    pub fn parse(text: &str) -> Option<Key> {
        let t = text.trim();
        let lower = t.to_lowercase();
        // Camelot or Open Key: a number and a letter
        let digits: String = lower.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() {
            let n: u8 = digits.parse().ok().filter(|n| (1..=12).contains(n))?;
            let rest = lower[digits.len()..].trim();
            let (camelot, minor) = match rest {
                "a" => (n, true),
                "b" => (n, false),
                "m" => ((n + 6) % 12 + 1, true),
                "d" => ((n + 6) % 12 + 1, false),
                _ => return None,
            };
            return (0..12u8)
                .map(|tonic| Key { tonic, minor })
                .find(|k| k.camelot_number() == camelot);
        }
        let mut chars = lower.chars();
        let letter = chars.next()?;
        let base: i32 = match letter {
            'c' => 0,
            'd' => 2,
            'e' => 4,
            'f' => 5,
            'g' => 7,
            'a' => 9,
            'b' => 11,
            _ => return None,
        };
        let mut rest: String = chars.collect();
        let mut tonic = base;
        if let Some(r) = rest.strip_prefix('#').or(rest.strip_prefix('♯')) {
            tonic += 1;
            rest = r.to_string();
        } else if let Some(r) = rest.strip_prefix('b').or(rest.strip_prefix('♭')) {
            tonic -= 1;
            rest = r.to_string();
        }
        let rest = rest.trim();
        let minor = match rest {
            "" | "maj" | "major" | "dur" => false,
            "m" | "min" | "minor" | "moll" => true,
            _ => return None,
        };
        Some(Key {
            tonic: tonic.rem_euclid(12) as u8,
            minor,
        })
    }
}

/// How much each pitch class sounds, summed over the track (C first).
pub fn chroma(audio: &Mono) -> [f64; 12] {
    const SIZE: usize = 8192; // ~0.37 s at 22 kHz: 2.7 Hz per bin, enough for bass notes
    let mut total = [0.0f64; 12];
    if audio.samples.len() < SIZE * 2 {
        return total;
    }
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(SIZE);
    let window: Vec<f32> = (0..SIZE)
        .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / SIZE as f64).cos()) as f32)
        .collect();
    let bin_hz = audio.rate as f64 / SIZE as f64;
    // the FFT bins around each note from A1 (55 Hz) to C7 (2.1 kHz): within a
    // quarter tone either side. Each note then counts once, however many bins
    // it spans, so no pitch class gets more weight just from the bin layout.
    let notes: Vec<(usize, std::ops::Range<usize>)> = (40..=96u32)
        .filter_map(|midi| {
            let hz = |m: f64| 440.0 * 2f64.powf((m - 69.0) / 12.0);
            let lo = (hz(midi as f64 - 0.25) / bin_hz).ceil() as usize;
            let hi = (hz(midi as f64 + 0.25) / bin_hz).floor() as usize + 1;
            (hi > lo && hi < SIZE / 2).then_some(((midi % 12) as usize, lo..hi))
        })
        .collect();
    let mut input = fft.make_input_vec();
    let mut output = fft.make_output_vec();
    let mut start = 0;
    while start + SIZE <= audio.samples.len() {
        for ((x, s), w) in input.iter_mut().zip(&audio.samples[start..start + SIZE]).zip(&window) {
            *x = s * w;
        }
        fft.process(&mut input, &mut output).expect("sizes match");
        let mut frame = [0.0f64; 12];
        for (pc, bins) in &notes {
            // how far the note's strongest bin stands out above the bins a semitone
            // around it: a played note is a peak, drums and hiss are flat
            let peak = output[bins.clone()].iter().map(|c| c.norm()).fold(0.0f32, f32::max);
            let width = bins.len().max(2) * 2;
            let around = bins.start.saturating_sub(width)..(bins.end + width).min(output.len());
            let floor = output[around.clone()].iter().map(|c| c.norm()).sum::<f32>() / around.len() as f32;
            // squared: clear notes count much more than faint ones
            let v = (peak - floor).max(0.0) as f64;
            frame[*pc] += v * v;
        }
        // each slice counts the same, whether loud or quiet (silence adds nothing)
        let sum: f64 = frame.iter().sum();
        if sum > 1e-3 {
            for (t, f) in total.iter_mut().zip(frame) {
                *t += f / sum;
            }
        }
        start += SIZE / 2;
    }
    total
}

/// Temperley's key profiles (from the Kostka-Payne textbook corpus): how often
/// each scale degree is used in major and minor keys. On a test set of dance
/// tracks they did better than the older Krumhansl-Kessler listening-test profiles.
const MAJOR: [f64; 12] = [
    0.748, 0.060, 0.488, 0.082, 0.670, 0.460, 0.096, 0.715, 0.104, 0.366, 0.057, 0.400,
];
const MINOR: [f64; 12] = [
    0.712, 0.084, 0.474, 0.618, 0.049, 0.460, 0.105, 0.747, 0.404, 0.067, 0.133, 0.330,
];

fn correlation(a: &[f64; 12], b: &[f64; 12]) -> f64 {
    let (ma, mb) = (a.iter().sum::<f64>() / 12.0, b.iter().sum::<f64>() / 12.0);
    let (mut num, mut da, mut db) = (0.0, 0.0, 0.0);
    for i in 0..12 {
        num += (a[i] - ma) * (b[i] - mb);
        da += (a[i] - ma).powi(2);
        db += (b[i] - mb).powi(2);
    }
    num / (da * db).sqrt().max(1e-12)
}

/// The best-matching key, and how sure (correlation, -1 to 1).
pub fn detect(chroma: &[f64; 12]) -> Option<(Key, f64)> {
    if chroma.iter().sum::<f64>() <= 0.0 {
        return None;
    }
    let mut best: Option<(Key, f64)> = None;
    for tonic in 0..12u8 {
        for minor in [false, true] {
            let profile = if minor { &MINOR } else { &MAJOR };
            // the profile turned so its first entry lands on `tonic`
            let mut turned = [0.0; 12];
            for (i, t) in turned.iter_mut().enumerate() {
                *t = profile[(i + 12 - tonic as usize) % 12];
            }
            // dance music is mostly minor; on a near tie, minor wins
            let r = correlation(chroma, &turned) + if minor { 0.1 } else { 0.0 };
            if best.is_none_or(|(_, b)| r > b) {
                best = Some((Key { tonic, minor }, r));
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chords as MIDI notes, each played for `secs`, with a few overtones.
    pub(crate) fn chords(progression: &[&[u8]], secs: f64, rate: u32) -> Mono {
        let r = rate as f64;
        let mut out = Vec::new();
        for chord in progression {
            for i in 0..(secs * r) as usize {
                let t = i as f64 / r;
                let mut s = 0.0;
                for &note in *chord {
                    let hz = 440.0 * 2f64.powf((note as f64 - 69.0) / 12.0);
                    for h in 1..=4 {
                        s += (2.0 * std::f64::consts::PI * hz * h as f64 * t).sin() / (h * h) as f64;
                    }
                }
                out.push((0.1 * s) as f32);
            }
        }
        Mono { samples: out, rate }
    }

    #[test]
    fn camelot_open_key_and_names() {
        let am = Key { tonic: 9, minor: true };
        assert_eq!(
            (am.camelot(), am.open_key(), am.musical()),
            ("8A".into(), "1m".into(), "Am".into())
        );
        let c = Key { tonic: 0, minor: false };
        assert_eq!((c.camelot(), c.open_key()), ("8B".into(), "1d".into()));
        assert_eq!(Key { tonic: 7, minor: false }.camelot(), "9B"); // G
        assert_eq!(Key { tonic: 5, minor: true }.camelot(), "4A"); // Fm
        assert_eq!(
            Key {
                tonic: 11,
                minor: false
            }
            .camelot(),
            "1B"
        ); // B
        assert_eq!(Key { tonic: 6, minor: true }.camelot(), "11A"); // F#m
    }

    #[test]
    fn parses_keys_as_tags_write_them() {
        let am = Some(Key { tonic: 9, minor: true });
        for text in ["8A", "Am", "A minor", "amin", "1m", " 8a "] {
            assert_eq!(Key::parse(text), am, "{text}");
        }
        assert_eq!(Key::parse("F#m"), Key::parse("Gbm"));
        assert_eq!(Key::parse("Gbm").unwrap().camelot(), "11A");
        assert_eq!(Key::parse("Eb").unwrap().camelot(), "5B");
        assert_eq!(Key::parse("12B").unwrap().musical(), "E");
        assert_eq!(Key::parse("H"), None);
        assert_eq!(Key::parse("13A"), None);
    }

    #[test]
    fn hears_a_minor_and_c_major() {
        // Am - Dm - Em - Am, bass notes included
        let minor = chords(
            &[
                &[45, 57, 60, 64],
                &[50, 62, 65, 69],
                &[52, 64, 67, 71],
                &[45, 57, 60, 64],
            ],
            2.0,
            22_050,
        );
        let (key, _) = detect(&chroma(&minor)).unwrap();
        assert_eq!(key.camelot(), "8A");
        // C - F - G - C
        let major = chords(
            &[
                &[48, 60, 64, 67],
                &[53, 65, 69, 72],
                &[55, 67, 71, 74],
                &[48, 60, 64, 67],
            ],
            2.0,
            22_050,
        );
        assert_eq!(detect(&chroma(&major)).unwrap().0.camelot(), "8B");
    }
}
