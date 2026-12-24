//! Reading audio files into samples, with symphonia (pure Rust: FLAC, MP3, AAC/M4A,
//! ALAC, WAV, AIFF, Ogg Vorbis). The app's player streams with [`Decoder`]; the
//! quality check and the analysis read a whole track with [`decode_mono`].

use std::fs::File;
use std::path::Path;

use anyhow::{Context as _, Result, anyhow, bail};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

/// An open audio file, read one packet at a time.
pub struct Decoder {
    format: Box<dyn symphonia::core::formats::FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::Decoder>,
    track_id: u32,
    /// Frames per second in the file.
    pub rate: u32,
    /// From the file's header; `None` when it doesn't say (some MP3s).
    pub duration_s: Option<f64>,
}

impl Decoder {
    pub fn open(path: &Path) -> Result<Decoder> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let stream = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let probed = symphonia::default::get_probe()
            .format(&hint, stream, &FormatOptions::default(), &MetadataOptions::default())
            .with_context(|| format!("{} isn't an audio file we can read", path.display()))?;
        let format = probed.format;
        let track = format
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec != CODEC_TYPE_NULL)
            .ok_or_else(|| anyhow!("no audio in {}", path.display()))?;
        let params = &track.codec_params;
        let rate = params.sample_rate.ok_or_else(|| anyhow!("unknown sample rate"))?;
        let duration_s = params.n_frames.map(|n| n as f64 / rate as f64);
        let decoder = symphonia::default::get_codecs()
            .make(params, &DecoderOptions::default())
            .context("no decoder for this format")?;
        Ok(Decoder {
            track_id: track.id,
            format,
            decoder,
            rate,
            duration_s,
        })
    }

    /// Jumps to `secs`; returns where it actually landed (`secs` itself when the
    /// file can't seek there, for example past the end).
    pub fn seek(&mut self, secs: f64) -> f64 {
        let to = SeekTo::Time {
            time: Time::new(secs as u64, secs.fract()),
            track_id: Some(self.track_id),
        };
        match self.format.seek(SeekMode::Accurate, to) {
            Ok(seeked) => {
                self.decoder.reset();
                seeked.actual_ts as f64 / self.rate as f64
            }
            Err(_) => secs,
        }
    }

    /// The next packet as interleaved stereo (mono doubled, extra channels
    /// dropped); `None` at the end of the file.
    pub fn next_frames(&mut self) -> Result<Option<Vec<f32>>> {
        loop {
            let packet = match self.format.next_packet() {
                Ok(p) => p,
                Err(DecodeError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
                Err(e) => return Err(e.into()),
            };
            if packet.track_id() != self.track_id {
                continue;
            }
            let decoded = match self.decoder.decode(&packet) {
                Ok(d) => d,
                Err(DecodeError::DecodeError(_)) => continue, // a damaged packet: skip it
                Err(e) => return Err(e.into()),
            };
            let spec = *decoded.spec();
            let channels = spec.channels.count().max(1);
            let mut buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
            buffer.copy_interleaved_ref(decoded);
            let samples = buffer.samples();
            let mut stereo = Vec::with_capacity(samples.len() / channels * 2);
            for frame in samples.chunks(channels) {
                let left = frame[0];
                let right = *frame.get(1).unwrap_or(&left);
                stereo.extend([left, right]);
            }
            return Ok(Some(stereo));
        }
    }
}

/// A whole track (or part of one) as one channel.
#[derive(Debug, Clone)]
pub struct Mono {
    pub samples: Vec<f32>,
    /// Frames per second.
    pub rate: u32,
}

impl Mono {
    pub fn duration_s(&self) -> f64 {
        self.samples.len() as f64 / self.rate.max(1) as f64
    }
}

/// Room reserved up front at most: 25 minutes at 44.1 kHz (256 MB).
const RESERVE_SAMPLES: usize = 1 << 26;
/// Longer than any set (over six hours at 44.1 kHz, 4 GB in memory): a few bytes
/// of a compressed file can stand for a lot of silence.
const MAX_SAMPLES: usize = 1 << 30;

/// Reads `path` as mono (left and right averaged) at the file's own rate.
/// `limit_s` stops early, for checks that only need part of a track.
pub fn decode_mono(path: &Path, limit_s: Option<f64>) -> Result<Mono> {
    let mut decoder = Decoder::open(path)?;
    let rate = decoder.rate;
    let max = limit_s.map(|s| (s * rate as f64) as usize);
    // The length comes from the file's header, and a damaged one can claim years:
    // reserve room for it only up to a point, the list grows by itself after that.
    let claimed = decoder.duration_s.map_or(0, |d| (d * rate as f64) as usize + 1);
    let mut samples = Vec::with_capacity(claimed.min(RESERVE_SAMPLES));
    while let Some(frames) = decoder.next_frames()? {
        if samples.len() > MAX_SAMPLES {
            bail!("{} is too long to analyse", path.display());
        }
        samples.extend(frames.as_chunks::<2>().0.iter().map(|[l, r]| (l + r) * 0.5));
        if max.is_some_and(|m| samples.len() >= m) {
            samples.truncate(max.unwrap());
            break;
        }
    }
    Ok(Mono { samples, rate })
}

/// Lowers the sample rate by a whole `factor`, filtering out what the lower rate
/// can't hold first (otherwise high sounds fold back down as noise: "aliasing").
pub fn downsample(audio: &Mono, factor: usize) -> Mono {
    if factor <= 1 {
        return audio.clone();
    }
    // windowed-sinc low-pass at 90% of the new Nyquist frequency
    let taps = 16 * factor + 1;
    let cutoff = 0.9 / (2.0 * factor as f64);
    let mid = (taps / 2) as f64;
    let mut kernel: Vec<f32> = (0..taps)
        .map(|i| {
            let x = i as f64 - mid;
            let sinc = if x == 0.0 {
                2.0 * cutoff
            } else {
                (2.0 * std::f64::consts::PI * cutoff * x).sin() / (std::f64::consts::PI * x)
            };
            let window = 0.5 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (taps - 1) as f64).cos();
            (sinc * window) as f32
        })
        .collect();
    let sum: f32 = kernel.iter().sum();
    kernel.iter_mut().for_each(|k| *k /= sum);
    let half = taps / 2;
    let input = &audio.samples;
    let samples = (0..input.len() / factor)
        .map(|n| {
            let centre = n * factor;
            let mut acc = 0.0;
            for (k, w) in kernel.iter().enumerate() {
                if let Some(x) = (centre + k).checked_sub(half).and_then(|i| input.get(i)) {
                    acc += x * w;
                }
            }
            acc
        })
        .collect();
    Mono {
        samples,
        rate: audio.rate / factor as u32,
    }
}

/// Changes the sample rate of interleaved stereo by straight-line interpolation
/// between neighbouring frames. Plenty for previewing a track; does nothing when
/// the rates match.
pub struct Resampler {
    in_rate: u32,
    pub out_rate: u32,
    /// Position of the next output frame, in input frames, relative to `prev`.
    pos: f64,
    /// The last input frame of the previous chunk.
    prev: Option<[f32; 2]>,
}

impl Resampler {
    pub fn new(in_rate: u32, out_rate: u32) -> Resampler {
        Resampler {
            in_rate,
            out_rate,
            pos: 0.0,
            prev: None,
        }
    }

    pub fn reset(&mut self) {
        self.pos = 0.0;
        self.prev = None;
    }

    pub fn process(&mut self, stereo: &[f32]) -> Vec<f32> {
        if self.in_rate == self.out_rate || self.out_rate == 0 {
            return stereo.to_vec();
        }
        // frames: the carried-over frame (if any), then this chunk
        let mut frames: Vec<[f32; 2]> = self.prev.into_iter().collect();
        frames.extend(stereo.as_chunks::<2>().0.iter().copied());
        let step = self.in_rate as f64 / self.out_rate as f64;
        let mut out = Vec::with_capacity((frames.len() as f64 / step) as usize * 2 + 2);
        while self.pos + 1.0 < frames.len() as f64 {
            let i = self.pos as usize;
            let t = (self.pos - i as f64) as f32;
            let (a, b) = (frames[i], frames[i + 1]);
            out.extend([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            self.pos += step;
        }
        // keep the last frame; positions continue from it
        self.pos -= (frames.len() - 1) as f64;
        self.prev = frames.last().copied();
        out
    }
}

/// Writes 16-bit mono PCM as a WAV file (used by tests to make audio to analyze).
pub fn write_wav(path: &Path, rate: u32, samples: &[f32]) -> Result<()> {
    let data: Vec<u8> = samples
        .iter()
        .flat_map(|s| ((s.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes())
        .collect();
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend(b"RIFF");
    out.extend((36 + data.len() as u32).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(1u16.to_le_bytes()); // PCM
    out.extend(1u16.to_le_bytes()); // mono
    out.extend(rate.to_le_bytes());
    out.extend((rate * 2).to_le_bytes());
    out.extend(2u16.to_le_bytes());
    out.extend(16u16.to_le_bytes());
    out.extend(b"data");
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    std::fs::write(path, out)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_wav_back_as_mono() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("tone.wav");
        let tone: Vec<f32> = (0..44_100).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        write_wav(&path, 44_100, &tone)?;
        let mono = decode_mono(&path, None)?;
        assert_eq!(mono.rate, 44_100);
        assert_eq!(mono.samples.len(), 44_100);
        assert!((mono.samples[100] - tone[100]).abs() < 1e-3);
        let part = decode_mono(&path, Some(0.25))?;
        assert_eq!(part.samples.len(), 11_025);
        Ok(())
    }

    #[test]
    fn downsampling_keeps_low_sounds_and_drops_high_ones() {
        let rate = 44_100;
        let tone = |hz: f32| Mono {
            samples: (0..rate)
                .map(|i| (2.0 * std::f32::consts::PI * hz * i as f32 / rate as f32).sin())
                .collect(),
            rate: rate as u32,
        };
        let rms = |m: &Mono| (m.samples[200..].iter().map(|x| x * x).sum::<f32>() / m.samples.len() as f32).sqrt();
        let low = downsample(&tone(440.0), 2);
        assert_eq!(low.rate, 22_050);
        assert!(rms(&low) > 0.65, "440 Hz should pass: {}", rms(&low));
        let high = downsample(&tone(15_000.0), 2);
        assert!(rms(&high) < 0.02, "15 kHz should be gone: {}", rms(&high));
    }

    #[test]
    fn a_length_the_header_makes_up_reserves_no_memory() -> Result<()> {
        // an MP3 of one second whose Xing header claims 4 billion frames (3.5 years)
        let mut mp3 = crate::testutil::minimal_mp3();
        mp3[36..40].copy_from_slice(b"Xing");
        mp3[40..44].copy_from_slice(&1u32.to_be_bytes()); // "the number of frames follows"
        mp3[44..48].copy_from_slice(&u32::MAX.to_be_bytes());
        let dir = tempfile::tempdir()?;
        let path = crate::testutil::write(&dir.path().join("x.mp3"), &mp3);
        assert!(
            Decoder::open(&path)?.duration_s.unwrap() > 1e8,
            "the header is believed"
        );
        let audio = decode_mono(&path, None)?;
        assert!(audio.duration_s() < 2.0);
        assert!(audio.samples.capacity() <= RESERVE_SAMPLES);
        Ok(())
    }
}
