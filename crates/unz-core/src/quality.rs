//! Is a file really what it says it is? Lossy encoders (MP3, AAC) throw away the
//! highest frequencies: a 128 kbps MP3 has nothing above about 16 kHz, a 320 kbps
//! one nothing above about 20 kHz, and the cut is a cliff. Turning such a file
//! into FLAC doesn't bring the sound back, so the cliff stays visible. Real
//! lossless audio either goes on to about 22 kHz or fades out gently.
//!
//! We average the spectrum of a few hundred short slices of the track (FFT), find
//! the highest frequency that still has sound, and look at how steeply it falls
//! off there.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use realfft::RealFftPlanner;
use rusqlite::{Connection, params};

use crate::db::{format_time, now};
use crate::decode::{Mono, decode_mono};
use crate::library_index::{AudioInfo, read_audio};

/// Samples per FFT slice: about 93 ms at 44.1 kHz, 10.8 Hz per frequency bin.
const FFT_SIZE: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Ok,
    /// Probably fine, but worth a look (e.g. a FLAC that stops at 20 kHz).
    Suspect,
    /// Not what it claims: a lossless file (or 320 kbps MP3) made from a worse file.
    Fake,
}

impl Verdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Verdict::Ok => "ok",
            Verdict::Suspect => "suspect",
            Verdict::Fake => "fake",
        }
    }

    pub fn parse(text: &str) -> Option<Verdict> {
        match text {
            "ok" => Some(Verdict::Ok),
            "suspect" => Some(Verdict::Suspect),
            "fake" => Some(Verdict::Fake),
            _ => None,
        }
    }
}

/// How a file sounds, as far as its spectrum tells. Worst first, so `>` means better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Grade {
    /// The sound stops low enough to hear on a big system: a 192 kbps MP3 or
    /// worse, whatever the file claims to be.
    Audible,
    /// Not what it claims (a FLAC made from a 320 kbps MP3), but it sounds fine.
    Transparent,
    Good,
}

impl Grade {
    pub fn as_str(self) -> &'static str {
        match self {
            Grade::Audible => "audible",
            Grade::Transparent => "transparent",
            Grade::Good => "good",
        }
    }

    pub fn parse(text: &str) -> Option<Grade> {
        match text {
            "audible" => Some(Grade::Audible),
            "transparent" => Some(Grade::Transparent),
            "good" => Some(Grade::Good),
            _ => None,
        }
    }
}

/// Grades a verdict: a cliff below `audible_khz` can be heard; a fake above it can't.
pub fn grade(verdict: Verdict, cutoff_hz: f64, steep: bool, audible_khz: f64) -> Grade {
    if steep && cutoff_hz < audible_khz * 1000.0 {
        Grade::Audible
    } else if verdict == Verdict::Fake || (verdict == Verdict::Suspect && cutoff_hz < 21_000.0) {
        Grade::Transparent
    } else {
        Grade::Good
    }
}

impl Report {
    pub fn grade(&self, audible_khz: f64) -> Grade {
        grade(self.verdict, self.cutoff_hz, self.steep, audible_khz)
    }
}

/// Is `new` worth swapping in for `old`? A better grade, or the same grade with
/// clearly more sound on top (half a kHz, more than the measuring wobbles).
pub fn better(new: (Grade, f64), old: (Grade, f64)) -> bool {
    new.0 > old.0 || (new.0 == old.0 && new.1 > old.1 + 500.0)
}

#[derive(Debug, Clone)]
pub struct Report {
    pub verdict: Verdict,
    /// Highest frequency with sound; the file's Nyquist frequency (half the sample rate) if it goes all the way.
    pub cutoff_hz: f64,
    /// The level falls off a cliff at the cutoff (an encoder's low-pass filter).
    pub steep: bool,
    /// One line for people, e.g. "cut at 16.0 kHz: looks like a 128 kbps MP3".
    pub note: String,
    pub duration_s: f64,
}

/// The average spectrum of a track in dB, one value per FFT bin.
pub struct Spectrum {
    pub db: Vec<f64>,
    pub bin_hz: f64,
}

impl Spectrum {
    fn bin(&self, hz: f64) -> usize {
        ((hz / self.bin_hz).round() as usize).min(self.db.len() - 1)
    }

    fn mean(&self, from_hz: f64, to_hz: f64) -> f64 {
        let (a, b) = (self.bin(from_hz), self.bin(to_hz).max(self.bin(from_hz) + 1));
        let part = &self.db[a..b.min(self.db.len())];
        part.iter().sum::<f64>() / part.len().max(1) as f64
    }
}

/// Hann window: fades each slice in and out so its edges don't smear the spectrum.
fn hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / n as f64).cos()) as f32)
        .collect()
}

/// Power spectrum (linear) of the slice starting at `start`.
fn slice_power(samples: &[f32], start: usize, window: &[f32], fft: &dyn realfft::RealToComplex<f32>) -> Vec<f64> {
    let mut input: Vec<f32> = samples[start..start + FFT_SIZE]
        .iter()
        .zip(window)
        .map(|(s, w)| s * w)
        .collect();
    let mut output = fft.make_output_vec();
    fft.process(&mut input, &mut output)
        .expect("buffer sizes match the plan");
    output.iter().map(|c| c.norm_sqr() as f64).collect()
}

/// Averages the spectrum over up to 300 slices from the middle 80% of the track.
pub fn spectrum(audio: &Mono) -> Option<Spectrum> {
    let n = audio.samples.len();
    if n < FFT_SIZE * 4 {
        return None;
    }
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
    let window = hann(FFT_SIZE);
    let (first, last) = (n / 10, n * 9 / 10 - FFT_SIZE);
    let slices = 300.min((last - first) / (FFT_SIZE / 2)).max(1);
    let mut total = vec![0.0f64; FFT_SIZE / 2 + 1];
    for i in 0..slices {
        let start = first + (last - first) * i / slices;
        for (t, p) in total
            .iter_mut()
            .zip(slice_power(&audio.samples, start, &window, fft.as_ref()))
        {
            *t += p;
        }
    }
    // smooth over about 150 Hz so single tones don't look like edges, then to dB
    let bin_hz = audio.rate as f64 / FFT_SIZE as f64;
    let half = ((75.0 / bin_hz) as usize).max(1);
    let smooth = (0..total.len())
        .map(|k| {
            let part = &total[k.saturating_sub(half)..(k + half + 1).min(total.len())];
            let power = part.iter().sum::<f64>() / part.len() as f64 / slices as f64;
            10.0 * (power + 1e-20).log10()
        })
        .collect();
    Some(Spectrum { db: smooth, bin_hz })
}

/// Where the sound stops, and whether it stops like an encoder's filter.
pub fn find_cutoff(spec: &Spectrum) -> (f64, bool) {
    let nyquist = spec.bin_hz * (spec.db.len() - 1) as f64;
    let top = nyquist * 0.98;
    let low = 12_000.0f64.min(nyquist * 0.5);
    // the level of the top kilohertz: near-silence if something was cut away,
    // the music itself if not (the middle value, so single dips don't count)
    let mut top_band: Vec<f64> = spec.db[spec.bin(top - 1_000.0)..spec.bin(top)].to_vec();
    top_band.sort_by(f64::total_cmp);
    let floor = top_band[top_band.len() / 2];
    // the highest frequency clearly above that floor
    let Some(k0) = (spec.bin(low)..spec.bin(top))
        .rev()
        .find(|&k| spec.db[k] > floor + 15.0)
    else {
        return (nyquist, false);
    };
    let edge = k0 as f64 * spec.bin_hz;
    if edge >= top - 2.0 * spec.bin_hz {
        return (nyquist, false); // sound right up to the end
    }
    // a cliff: 30 dB or more between the kilohertz below the edge and just above it
    let below = spec.mean(edge - 1_500.0, edge - 500.0);
    let above = spec.mean(edge + 200.0, (edge + 700.0).min(nyquist));
    if below - above < 30.0 {
        return (edge, false);
    }
    // the top of the cliff: where the level is still within 10 dB of the sound below it
    let knee = (spec.bin(low)..=k0)
        .rev()
        .find(|&k| spec.db[k] >= below - 10.0)
        .unwrap_or(k0);
    (knee as f64 * spec.bin_hz, true)
}

/// Which lossy file usually stops at this frequency.
fn looks_like(cutoff_hz: f64) -> &'static str {
    match cutoff_hz {
        f if f < 15_000.0 => "an MP3 of 96 kbps or less",
        f if f < 17_500.0 => "a 128 kbps MP3",
        f if f < 18_700.0 => "a 160 kbps MP3",
        f if f < 19_300.0 => "a 192 kbps (or V2) MP3",
        f if f < 19_900.0 => "a 256 kbps (or V0) MP3 or AAC",
        _ => "a 320 kbps MP3",
    }
}

fn is_lossless(codec: &str) -> bool {
    matches!(codec, "flac" | "wav" | "aiff" | "aif" | "alac" | "wv" | "ape")
}

/// Judges a decoded track. `codec` and `bitrate` (kbps) are what the file claims to be.
pub fn judge(audio: &Mono, codec: &str, bitrate: Option<i64>) -> Report {
    let duration_s = audio.duration_s();
    let Some(spec) = spectrum(audio) else {
        return Report {
            verdict: Verdict::Ok,
            cutoff_hz: audio.rate as f64 / 2.0,
            steep: false,
            note: "too short to judge".into(),
            duration_s,
        };
    };
    let (cutoff_hz, steep) = find_cutoff(&spec);
    let khz = cutoff_hz / 1000.0;
    let (verdict, note) = if is_lossless(codec) {
        if steep && cutoff_hz < 19_900.0 {
            (
                Verdict::Fake,
                format!(
                    "cut at {khz:.1} kHz: looks like {} saved as {codec}",
                    looks_like(cutoff_hz)
                ),
            )
        } else if steep && cutoff_hz < 20_900.0 {
            (
                Verdict::Suspect,
                format!("cut at {khz:.1} kHz: may be made from {}", looks_like(cutoff_hz)),
            )
        } else if steep && audio.rate > 48_000 && cutoff_hz < 24_500.0 {
            (
                Verdict::Suspect,
                format!("nothing above {khz:.1} kHz: high-resolution file made from CD quality"),
            )
        } else {
            (Verdict::Ok, format!("sound up to {khz:.1} kHz"))
        }
    } else if bitrate.is_some_and(|b| b >= 256) && steep && cutoff_hz < 17_500.0 {
        (
            Verdict::Fake,
            format!(
                "cut at {khz:.1} kHz: a {} kbps file that sounds like {}",
                bitrate.unwrap_or_default(),
                looks_like(cutoff_hz)
            ),
        )
    } else if bitrate.is_some_and(|b| b >= 256) && steep && cutoff_hz < 19_300.0 {
        (
            Verdict::Suspect,
            format!("cut at {khz:.1} kHz: may be made from {}", looks_like(cutoff_hz)),
        )
    } else {
        (Verdict::Ok, format!("sound up to {khz:.1} kHz"))
    };
    Report {
        verdict,
        cutoff_hz,
        steep,
        note,
        duration_s,
    }
}

/// Reads and judges a file.
pub fn check_file(path: &Path) -> Result<(Report, Mono)> {
    let info: Option<AudioInfo> = read_audio(path);
    let codec = info.as_ref().map_or_else(
        || {
            path.extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_lowercase()
        },
        |i| i.codec.clone(),
    );
    let audio = decode_mono(path, None).with_context(|| format!("reading {}", path.display()))?;
    let report = judge(&audio, &codec, info.and_then(|i| i.bitrate));
    Ok((report, audio))
}

// ---------------------------------------------------------------- spectrogram

/// Where the spectrogram picture of `path` is kept.
pub fn spectrogram_path(data_dir: &Path, path: &Path) -> PathBuf {
    // FNV-1a: a small, stable hash of the file's full path
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let hash = full
        .to_string_lossy()
        .bytes()
        .fold(0xcbf29ce484222325u64, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3));
    data_dir
        .join("cache")
        .join("spectrograms")
        .join(format!("{hash:016x}.png"))
}

/// Dark purple → red → yellow → white, like most spectrum viewers.
fn heat(t: f64) -> [u8; 3] {
    const STOPS: [[f64; 3]; 6] = [
        [0.0, 0.0, 4.0],
        [40.0, 11.0, 84.0],
        [136.0, 34.0, 106.0],
        [220.0, 69.0, 54.0],
        [250.0, 165.0, 10.0],
        [252.0, 255.0, 164.0],
    ];
    let t = t.clamp(0.0, 1.0) * (STOPS.len() - 1) as f64;
    let i = (t as usize).min(STOPS.len() - 2);
    let f = t - i as f64;
    let (a, b) = (STOPS[i], STOPS[i + 1]);
    [0, 1, 2].map(|c| (a[c] + (b[c] - a[c]) * f) as u8)
}

/// Draws time (left to right) against frequency (bottom to top, 0 to half the
/// sample rate) and saves it as a PNG.
pub fn save_spectrogram(audio: &Mono, out: &Path) -> Result<()> {
    const WIDTH: u32 = 900;
    const HEIGHT: u32 = 280;
    let n = audio.samples.len();
    if n < FFT_SIZE {
        anyhow::bail!("too short for a spectrogram");
    }
    let fft = RealFftPlanner::<f32>::new().plan_fft_forward(FFT_SIZE);
    let window = hann(FFT_SIZE);
    let bins = FFT_SIZE / 2 + 1;
    let columns: Vec<Vec<f64>> = (0..WIDTH as usize)
        .map(|x| {
            let start = (n - FFT_SIZE) * x / (WIDTH as usize - 1);
            slice_power(&audio.samples, start, &window, fft.as_ref())
                .iter()
                .map(|p| 10.0 * (p + 1e-20).log10())
                .collect()
        })
        .collect();
    let loudest = columns.iter().flatten().copied().fold(f64::NEG_INFINITY, f64::max);
    let mut img = image::RgbImage::new(WIDTH, HEIGHT);
    for (x, column) in columns.iter().enumerate() {
        for y in 0..HEIGHT {
            // rows cover equal frequency ranges; take the loudest bin in each
            let hi = bins - (y as usize * bins / HEIGHT as usize);
            let lo = bins - ((y as usize + 1) * bins / HEIGHT as usize);
            let db = column[lo..hi.max(lo + 1)]
                .iter()
                .copied()
                .fold(f64::NEG_INFINITY, f64::max);
            // 0 dB = the loudest point, -110 dB = black
            img.put_pixel(x as u32, y, image::Rgb(heat((db - loudest + 110.0) / 110.0)));
        }
    }
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir)?;
    }
    img.save(out).with_context(|| format!("saving {}", out.display()))?;
    Ok(())
}

// --------------------------------------------------------------------- store

/// Records the verdict for a library file. Other analysis of the same file is
/// kept, unless the file changed since.
pub fn store(conn: &Connection, path: &Path, report: &Report) -> Result<()> {
    // the same spelling as the library index (`library_files.path`)
    let path = &std::fs::canonicalize(path)?;
    let meta = std::fs::metadata(path)?;
    conn.execute(
        "INSERT INTO file_analysis (path, size, mtime, version, analyzed_at, duration_s, cutoff_hz, quality,
             quality_note, steep)
         VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(path) DO UPDATE SET
             version = CASE WHEN size = excluded.size AND mtime = excluded.mtime THEN version ELSE 0 END,
             size = excluded.size, mtime = excluded.mtime, analyzed_at = excluded.analyzed_at,
             duration_s = excluded.duration_s, cutoff_hz = excluded.cutoff_hz, quality = excluded.quality,
             quality_note = excluded.quality_note, steep = excluded.steep",
        params![
            path.to_string_lossy(),
            meta.len() as i64,
            crate::library_index::mtime(&meta),
            format_time(now()),
            report.duration_s,
            report.cutoff_hz,
            report.verdict.as_str(),
            report.note,
            report.steep,
        ],
    )?;
    Ok(())
}

/// Checks one library file, stores the verdict and draws its spectrogram. A file
/// that can't be read is stored as "error", so it isn't tried again until it changes.
pub fn check_and_store(conn: &Connection, path: &Path, data_dir: &Path) -> Result<Option<Report>> {
    match check_file(path) {
        Ok((report, audio)) => {
            store(conn, path, &report)?;
            if let Err(e) = save_spectrogram(&audio, &spectrogram_path(data_dir, path)) {
                log::debug!("spectrogram of {}: {e:#}", path.display());
            }
            Ok(Some(report))
        }
        Err(e) => {
            let path = &std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            let meta = std::fs::metadata(path);
            conn.execute(
                "INSERT INTO file_analysis (path, size, mtime, version, analyzed_at, quality, quality_note, error)
                 VALUES (?1, ?2, ?3, 0, ?4, 'error', ?5, ?5)
                 ON CONFLICT(path) DO UPDATE SET size = excluded.size, mtime = excluded.mtime,
                     analyzed_at = excluded.analyzed_at, quality = 'error', quality_note = excluded.quality_note,
                     error = excluded.error",
                params![
                    path.to_string_lossy(),
                    meta.as_ref().map_or(0, |m| m.len() as i64),
                    meta.as_ref().map_or(0.0, crate::library_index::mtime),
                    format_time(now()),
                    format!("{e:#}"),
                ],
            )?;
            Ok(None)
        }
    }
}

/// The stored verdict and note for a file, if it was checked.
pub fn stored(conn: &Connection, path: &str) -> Result<Option<(Verdict, String, f64)>> {
    use rusqlite::OptionalExtension as _;
    let canonical = std::fs::canonicalize(path).map(|p| p.to_string_lossy().into_owned());
    let path = canonical.as_deref().unwrap_or(path);
    let row: Option<(Option<String>, Option<String>, Option<f64>)> = conn
        .query_row(
            "SELECT quality, quality_note, cutoff_hz FROM file_analysis WHERE path = ?1",
            [path],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(row.and_then(|(q, note, cutoff)| {
        Some((
            Verdict::parse(q.as_deref()?)?,
            note.unwrap_or_default(),
            cutoff.unwrap_or_default(),
        ))
    }))
}

/// The grade and cutoff of a checked file (`None`: not checked, or checked before
/// grades existed).
pub fn stored_grade(conn: &Connection, path: &Path, audible_khz: f64) -> Result<Option<(Grade, f64)>> {
    use rusqlite::OptionalExtension as _;
    let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let row: Option<(Option<String>, Option<f64>, Option<bool>)> = conn
        .query_row(
            "SELECT quality, cutoff_hz, steep FROM file_analysis WHERE path = ?1",
            [path.to_string_lossy()],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    Ok(row.and_then(|(q, cutoff, steep)| {
        let verdict = Verdict::parse(q.as_deref()?)?;
        let cutoff = cutoff?;
        Some((grade(verdict, cutoff, steep?, audible_khz), cutoff))
    }))
}

/// A library file that hasn't been checked yet (or changed since), if any.
pub fn next_unchecked(conn: &Connection) -> Result<Option<PathBuf>> {
    use rusqlite::OptionalExtension as _;
    let path: Option<String> = conn
        .query_row(
            "SELECT l.path FROM library_files l LEFT JOIN file_analysis a ON a.path = l.path
             WHERE a.path IS NULL OR a.quality IS NULL OR a.steep IS NULL OR a.size != l.size OR a.mtime != l.mtime
             ORDER BY l.id DESC LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    Ok(path.map(PathBuf::from))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::write_wav;
    use crate::testutil::{brickwall, noise};

    /// A gentle one-pole low-pass: highs fade out slowly, as in real recordings.
    fn gentle(input: &[f32]) -> Vec<f32> {
        let mut y = 0.0f32;
        input
            .iter()
            .map(|x| {
                y += 0.5 * (x - y);
                y
            })
            .collect()
    }

    fn mono(samples: Vec<f32>) -> Mono {
        Mono { samples, rate: 44_100 }
    }

    #[test]
    fn a_flac_made_from_a_128k_mp3_is_fake() {
        let audio = mono(brickwall(&noise(44_100 * 4), 44_100.0, 16_000.0));

        let report = judge(&audio, "flac", Some(900));
        assert_eq!(report.verdict, Verdict::Fake, "{report:?}");
        assert!((report.cutoff_hz - 16_000.0).abs() < 400.0, "{report:?}");
        assert!(report.note.contains("128 kbps"), "{}", report.note);
    }

    #[test]
    fn a_flac_cut_at_20k_is_only_suspect() {
        let audio = mono(brickwall(&noise(44_100 * 4), 44_100.0, 20_300.0));
        assert_eq!(judge(&audio, "flac", None).verdict, Verdict::Suspect);
    }

    #[test]
    fn full_band_and_gently_falling_sound_is_ok() {
        let full = judge(&mono(noise(44_100 * 4)), "flac", None);
        assert_eq!(full.verdict, Verdict::Ok, "{full:?}");
        assert!(full.cutoff_hz > 21_000.0);
        let soft = judge(&mono(gentle(&noise(44_100 * 4))), "wav", None);
        assert_eq!(soft.verdict, Verdict::Ok, "{soft:?}");
    }

    #[test]
    fn a_320_mp3_that_stops_at_16k_is_fake_but_a_128_is_not() {
        let audio = mono(brickwall(&noise(44_100 * 4), 44_100.0, 16_000.0));
        assert_eq!(judge(&audio, "mp3", Some(320)).verdict, Verdict::Fake);
        assert_eq!(judge(&audio, "mp3", Some(128)).verdict, Verdict::Ok);
    }

    #[test]
    fn checks_a_file_and_draws_its_spectrogram() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("fake.wav");
        let quiet: Vec<f32> = noise(44_100 * 3).iter().map(|x| x * 0.3).collect();
        write_wav(&path, 44_100, &brickwall(&quiet, 44_100.0, 16_000.0))?;
        let (report, audio) = check_file(&path)?;
        assert_eq!(report.verdict, Verdict::Fake);
        let png = spectrogram_path(dir.path(), &path);
        save_spectrogram(&audio, &png)?;
        let img = image::open(&png)?.to_rgb8();
        assert_eq!((img.width(), img.height()), (900, 280));
        // top rows (above 16 kHz) dark, bottom rows bright
        let brightness = |y: u32| {
            (0..900)
                .map(|x| img.get_pixel(x, y).0.iter().map(|&c| c as u32).sum::<u32>())
                .sum::<u32>()
        };
        assert!(
            brightness(5) * 4 < brightness(270),
            "{} vs {}",
            brightness(5),
            brightness(270)
        );
        Ok(())
    }
}
