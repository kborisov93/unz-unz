//! Playing a local audio file: decode on one thread, hand samples to the sound
//! system on another.
//!
//! ```text
//!   file ──symphonia──▶ decoder thread ──▶ Queue (≈1 s of samples) ──▶ output callback ──▶ speakers
//! ```
//!
//! The output asks for samples whenever it needs them (a "callback"); the decoder
//! thread keeps the queue topped up. Both lock the same `Queue`. Pausing makes the
//! callback send silence; seeking asks the decoder thread to jump and empties the queue.
//!
//! The output is PulseAudio on Linux (WSL included: WSLg runs a PulseAudio server)
//! through a pure-Rust client, so no system audio libraries are needed to build.
//! Windows and macOS use cpal.

use std::collections::VecDeque;
use std::fs::File;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::thread;

use anyhow::{Context as _, Result, anyhow};
use symphonia::core::audio::SampleBuffer;
use symphonia::core::codecs::{CODEC_TYPE_NULL, DecoderOptions};
use symphonia::core::errors::Error as DecodeError;
use symphonia::core::formats::{FormatOptions, SeekMode, SeekTo};
use symphonia::core::io::MediaSourceStream;
use symphonia::core::meta::MetadataOptions;
use symphonia::core::probe::Hint;
use symphonia::core::units::Time;

/// Always two channels out: mono is doubled, extra channels are dropped.
const CHANNELS: usize = 2;

/// What the decoder and the output share.
#[derive(Default)]
struct Queue {
    /// Interleaved stereo samples waiting to be played.
    samples: VecDeque<f32>,
    /// The output's sample rate (frames per second).
    rate: u32,
    paused: bool,
    /// Frames handed to the output since `base_secs`.
    played_frames: u64,
    /// Where in the track the queue starts (after a seek).
    base_secs: f64,
    /// A seek the decoder hasn't done yet.
    seek_to: Option<f64>,
    /// The decoder reached the end of the file.
    decoded_all: bool,
    /// Stop everything (a new track, or the player closed).
    stop: bool,
    error: Option<String>,
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    /// Wakes the decoder when the output took samples, or on seek/stop.
    wake: Condvar,
}

impl Shared {
    /// Fills `out` (interleaved stereo) from the queue; returns how many frames
    /// were real audio. Silence fills the rest while paused or waiting.
    fn fill(&self, out: &mut [f32]) -> (usize, bool) {
        let mut q = self.queue.lock().unwrap();
        if q.stop {
            return (0, true);
        }
        let mut frames = 0;
        if !q.paused && q.seek_to.is_none() {
            let n = out.len().min(q.samples.len()) / CHANNELS * CHANNELS;
            for (slot, sample) in out.iter_mut().zip(q.samples.drain(..n)) {
                *slot = sample;
            }
            frames = n / CHANNELS;
            q.played_frames += frames as u64;
        }
        out[frames * CHANNELS..].fill(0.0);
        let ended = q.decoded_all && q.samples.is_empty() && q.seek_to.is_none();
        drop(q);
        self.wake.notify_all();
        (frames, ended)
    }
}

/// The track that's loaded.
#[derive(Debug, Clone)]
pub struct Loaded {
    pub label: String,
    pub track_id: i64,
    pub duration_s: Option<f64>,
}

/// Plays one file at a time. Lives on the window's thread.
#[derive(Default)]
pub struct Player {
    shared: Option<Arc<Shared>>,
    output: Option<output::Output>,
    loaded: Option<Loaded>,
}

impl Player {
    /// Starts playing `path` from the beginning, replacing what was playing.
    pub fn play(&mut self, path: &Path, label: String, track_id: i64) -> Result<()> {
        self.stop();
        let decoder = Decoder::open(path)?;
        let duration_s = decoder.duration_s;
        let shared = Arc::new(Shared::default());
        let output = output::Output::start(shared.clone(), decoder.rate)?;
        shared.queue.lock().unwrap().rate = output.rate();
        let for_thread = shared.clone();
        thread::Builder::new()
            .name("audio-decoder".into())
            .spawn(move || decoder.run(&for_thread))?;
        self.shared = Some(shared);
        self.output = Some(output);
        self.loaded = Some(Loaded {
            label,
            track_id,
            duration_s,
        });
        Ok(())
    }

    pub fn stop(&mut self) {
        if let Some(shared) = self.shared.take() {
            shared.queue.lock().unwrap().stop = true;
            shared.wake.notify_all();
        }
        self.output = None; // closes the stream
        self.loaded = None;
    }

    pub fn toggle_pause(&mut self) {
        if let Some(shared) = &self.shared {
            let mut q = shared.queue.lock().unwrap();
            if self::ended(&q) {
                // at the end: play again from the start
                q.seek_to = Some(0.0);
                q.paused = false;
            } else {
                q.paused = !q.paused;
            }
            drop(q);
            shared.wake.notify_all();
        }
    }

    pub fn seek(&mut self, secs: f64) {
        if let Some(shared) = &self.shared {
            shared.queue.lock().unwrap().seek_to = Some(secs.max(0.0));
            shared.wake.notify_all();
        }
    }

    pub fn loaded(&self) -> Option<&Loaded> {
        self.loaded.as_ref()
    }

    pub fn paused(&self) -> bool {
        self.shared.as_ref().is_some_and(|s| {
            let q = s.queue.lock().unwrap();
            q.paused || ended(&q)
        })
    }

    /// Seconds into the track.
    pub fn position(&self) -> f64 {
        self.shared.as_ref().map_or(0.0, |s| {
            let q = s.queue.lock().unwrap();
            match q.seek_to {
                Some(target) => target,
                None if q.rate > 0 => q.base_secs + q.played_frames as f64 / q.rate as f64,
                None => 0.0,
            }
        })
    }

    pub fn error(&self) -> Option<String> {
        self.shared.as_ref().and_then(|s| s.queue.lock().unwrap().error.clone())
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

fn ended(q: &Queue) -> bool {
    q.decoded_all && q.samples.is_empty() && q.seek_to.is_none()
}

// ------------------------------------------------------------------ decoding

struct Decoder {
    format: Box<dyn symphonia::core::formats::FormatReader>,
    decoder: Box<dyn symphonia::core::codecs::Decoder>,
    track_id: u32,
    rate: u32,
    duration_s: Option<f64>,
}

impl Decoder {
    fn open(path: &Path) -> Result<Decoder> {
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let stream = MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        let probed = symphonia::default::get_probe()
            .format(&hint, stream, &FormatOptions::default(), &MetadataOptions::default())
            .with_context(|| format!("{} isn't a file we can play", path.display()))?;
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

    /// Decodes until the end or a stop, keeping about a second queued.
    fn run(mut self, shared: &Shared) {
        let mut resampler: Option<Resampler> = None;
        loop {
            // wait until there's room, or something to do
            let (seek, out_rate) = {
                let mut q = shared.queue.lock().unwrap();
                loop {
                    let room = q.samples.len() < (q.rate.max(1) as usize) * CHANNELS;
                    if q.stop || q.seek_to.is_some() || (room && !q.decoded_all) {
                        break;
                    }
                    q = shared.wake.wait(q).unwrap();
                }
                if q.stop {
                    return;
                }
                (q.seek_to, q.rate)
            };
            if resampler.as_ref().is_none_or(|r| r.out_rate != out_rate) {
                resampler = Some(Resampler::new(self.rate, out_rate));
            }
            let resampler = resampler.as_mut().unwrap();

            if let Some(target) = seek {
                let to = SeekTo::Time {
                    time: Time::new(target as u64, target.fract()),
                    track_id: Some(self.track_id),
                };
                let actual = match self.format.seek(SeekMode::Accurate, to) {
                    Ok(seeked) => {
                        self.decoder.reset();
                        seeked.actual_ts as f64 / self.rate as f64
                    }
                    Err(_) => target, // past the end, or not seekable: just carry on
                };
                resampler.reset();
                let mut q = shared.queue.lock().unwrap();
                q.samples.clear();
                q.base_secs = actual;
                q.played_frames = 0;
                q.decoded_all = false;
                q.seek_to = None;
                continue;
            }

            match self.next_frames() {
                Ok(Some(frames)) => {
                    let out = resampler.process(&frames);
                    shared.queue.lock().unwrap().samples.extend(out);
                }
                Ok(None) => shared.queue.lock().unwrap().decoded_all = true,
                Err(e) => {
                    let mut q = shared.queue.lock().unwrap();
                    q.error = Some(format!("{e:#}"));
                    q.decoded_all = true;
                }
            }
        }
    }

    /// The next packet as interleaved stereo; `None` at the end of the file.
    fn next_frames(&mut self) -> Result<Option<Vec<f32>>> {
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
            let channels = spec.channels.count();
            let mut buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
            buffer.copy_interleaved_ref(decoded);
            let samples = buffer.samples();
            let mut stereo = Vec::with_capacity(samples.len() / channels.max(1) * CHANNELS);
            for frame in samples.chunks(channels.max(1)) {
                let left = frame[0];
                let right = *frame.get(1).unwrap_or(&left);
                stereo.extend([left, right]);
            }
            return Ok(Some(stereo));
        }
    }
}

/// Changes the sample rate by straight-line interpolation between neighbouring
/// frames. Plenty for previewing a track; does nothing when the rates match.
struct Resampler {
    in_rate: u32,
    out_rate: u32,
    /// Position of the next output frame, in input frames, relative to `prev`.
    pos: f64,
    /// The last input frame of the previous chunk.
    prev: Option<[f32; 2]>,
}

impl Resampler {
    fn new(in_rate: u32, out_rate: u32) -> Resampler {
        Resampler {
            in_rate,
            out_rate,
            pos: 0.0,
            prev: None,
        }
    }

    fn reset(&mut self) {
        self.pos = 0.0;
        self.prev = None;
    }

    fn process(&mut self, stereo: &[f32]) -> Vec<f32> {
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

// -------------------------------------------------------------------- output

#[cfg(target_os = "linux")]
mod output {
    use std::sync::Arc;

    use anyhow::{Context as _, Result};
    use pulseaudio::{AsPlaybackSource as _, Client, PlaybackStream, protocol};

    use super::{CHANNELS, Shared};

    /// A PulseAudio playback stream; closing it stops the sound.
    pub struct Output {
        stream: Option<PlaybackStream>,
        _client: Client,
        rate: u32,
    }

    impl Output {
        /// Plays at the file's own rate: the server converts if it needs to.
        pub fn start(shared: Arc<Shared>, rate: u32) -> Result<Output> {
            let socket = pulseaudio::socket_path_from_env().context("no sound server (PulseAudio) found")?;
            let socket = std::os::unix::net::UnixStream::connect(&socket)
                .with_context(|| format!("can't reach the sound server at {}", socket.display()))?;
            // The handshake always carries a 256-byte cookie. Servers that allow anyone on
            // this computer (WSLg's) ignore its value but drop clients that send none.
            let cookie = pulseaudio::cookie_path_from_env()
                .and_then(|p| std::fs::read(p).ok())
                .unwrap_or_else(|| vec![0; 256]);
            let client = Client::new_unix(c"unz-unz", socket, Some(cookie)).context("the sound server refused us")?;
            let params = protocol::PlaybackStreamParams {
                sample_spec: protocol::SampleSpec {
                    format: protocol::SampleFormat::Float32Le,
                    channels: CHANNELS as u8,
                    sample_rate: rate,
                },
                channel_map: protocol::ChannelMap::stereo(),
                cvolume: Some(protocol::ChannelVolume::norm(CHANNELS as u8)),
                sink_name: Some(protocol::DEFAULT_SINK.to_owned()),
                // ask for about 150 ms of total latency instead of the default ~2 s, so
                // pausing, seeking and the position shown follow what you hear
                buffer_attr: protocol::stream::BufferAttr {
                    max_length: u32::MAX,
                    target_length: rate * (CHANNELS as u32) * 4 * 150 / 1000,
                    pre_buffering: u32::MAX,
                    minimum_request_length: u32::MAX,
                    fragment_size: u32::MAX,
                },
                flags: protocol::stream::StreamFlags {
                    adjust_latency: true,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut samples = Vec::new();
            // called by the client's own thread whenever the server wants more bytes
            let callback = move |bytes: &mut [u8]| -> usize {
                let frame_bytes = CHANNELS * 4;
                let frames = bytes.len() / frame_bytes;
                samples.resize(frames * CHANNELS, 0.0f32);
                let (real, ended) = shared.fill(&mut samples);
                if ended && real == 0 {
                    // keep the stream open with silence so "play again" works; 0 would end it
                    if shared.queue.lock().unwrap().stop {
                        return 0;
                    }
                }
                for (chunk, sample) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&samples) {
                    chunk.copy_from_slice(&sample.to_le_bytes());
                }
                frames * frame_bytes
            };
            let stream =
                futures::executor::block_on(client.create_playback_stream(params, callback.as_playback_source()))
                    .context("could not open a sound stream")?;
            Ok(Output {
                stream: Some(stream),
                _client: client,
                rate,
            })
        }

        pub fn rate(&self) -> u32 {
            self.rate
        }
    }

    impl Drop for Output {
        fn drop(&mut self) {
            if let Some(stream) = self.stream.take() {
                let _ = futures::executor::block_on(stream.delete());
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod output {
    use std::sync::Arc;

    use anyhow::{Context as _, Result, anyhow};
    use cpal::traits::{DeviceTrait as _, HostTrait as _, StreamTrait as _};

    use super::{CHANNELS, Shared};

    /// A cpal output stream on the default device; dropping it stops the sound.
    pub struct Output {
        _stream: cpal::Stream,
        rate: u32,
    }

    impl Output {
        /// Plays at the device's rate; the decoder converts to it.
        pub fn start(shared: Arc<Shared>, _file_rate: u32) -> Result<Output> {
            let device = cpal::default_host()
                .default_output_device()
                .ok_or_else(|| anyhow!("no sound output device"))?;
            let supported = device
                .default_output_config()
                .context("reading the sound device's settings")?;
            let config: cpal::StreamConfig = supported.config();
            let device_channels = config.channels as usize;
            let rate = config.sample_rate;
            let mut stereo = Vec::new();
            let stream = device
                .build_output_stream(
                    config,
                    move |out: &mut [f32], _| {
                        let frames = out.len() / device_channels.max(1);
                        stereo.resize(frames * CHANNELS, 0.0f32);
                        shared.fill(&mut stereo);
                        for (frame, pair) in out.chunks_mut(device_channels.max(1)).zip(stereo.chunks(CHANNELS)) {
                            for (i, slot) in frame.iter_mut().enumerate() {
                                *slot = if i < CHANNELS { pair[i] } else { 0.0 };
                            }
                        }
                    },
                    |e| log::warn!("sound output: {e}"),
                    None,
                )
                .context("could not open a sound stream")?;
            stream.play().context("could not start the sound")?;
            Ok(Output { _stream: stream, rate })
        }

        pub fn rate(&self) -> u32 {
            self.rate
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_the_length_and_the_shape() {
        let mut r = Resampler::new(48_000, 24_000);
        // a ramp, in two chunks: the output must continue smoothly across them
        let input: Vec<f32> = (0..1000).flat_map(|i| [i as f32, -(i as f32)]).collect();
        let mut out = r.process(&input[..1000]);
        out.extend(r.process(&input[1000..]));
        assert!((out.len() as i64 / 2 - 500).abs() <= 1, "{} frames", out.len() / 2);
        for pair in out.chunks(2).collect::<Vec<_>>().windows(2) {
            assert!((pair[1][0] - pair[0][0] - 2.0).abs() < 1e-3); // every 2nd input frame
        }
        let mut same = Resampler::new(44_100, 44_100);
        assert_eq!(same.process(&[0.5, -0.5]), [0.5, -0.5]);
    }

    /// A WAV file of silence: 16-bit stereo.
    fn silent_wav(path: &Path, rate: u32, frames: u32) {
        let data_len = frames * 4;
        let mut bytes = Vec::new();
        bytes.extend(b"RIFF");
        bytes.extend((36 + data_len).to_le_bytes());
        bytes.extend(b"WAVEfmt ");
        bytes.extend(16u32.to_le_bytes());
        bytes.extend(1u16.to_le_bytes()); // PCM
        bytes.extend(2u16.to_le_bytes()); // channels
        bytes.extend(rate.to_le_bytes());
        bytes.extend((rate * 4).to_le_bytes());
        bytes.extend(4u16.to_le_bytes());
        bytes.extend(16u16.to_le_bytes());
        bytes.extend(b"data");
        bytes.extend(data_len.to_le_bytes());
        bytes.resize(bytes.len() + data_len as usize, 0);
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn decodes_and_seeks_a_wav() {
        let dir = std::env::temp_dir().join(format!("unz-audio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("silence.wav");
        silent_wav(&path, 8000, 16_000);
        let mut d = Decoder::open(&path).unwrap();
        assert_eq!((d.rate, d.duration_s), (8000, Some(2.0)));
        let mut frames = 0;
        while let Some(chunk) = d.next_frames().unwrap() {
            frames += chunk.len() / 2;
        }
        assert_eq!(frames, 16_000);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Plays half a second of silence through the real sound server.
    #[test]
    #[ignore = "needs a sound server; run with --ignored"]
    fn plays_to_the_end_on_the_sound_server() {
        let dir = std::env::temp_dir().join(format!("unz-audio-play-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("silence.wav");
        silent_wav(&path, 44_100, 22_050);
        let mut player = Player::default();
        player.play(&path, "silence".into(), 1).unwrap();
        let started = std::time::Instant::now();
        while !player.paused() {
            assert!(started.elapsed().as_secs() < 5, "stuck at {:.2}s", player.position());
            thread::sleep(std::time::Duration::from_millis(50));
        }
        assert!(player.error().is_none());
        assert!((player.position() - 0.5).abs() < 0.05, "ended at {}", player.position());
        player.stop();
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_queue_feeds_silence_while_paused() {
        let shared = Shared::default();
        {
            let mut q = shared.queue.lock().unwrap();
            q.samples.extend([0.1, 0.2, 0.3, 0.4]);
            q.rate = 2;
            q.paused = true;
        }
        let mut out = [9.0; 4];
        assert_eq!(shared.fill(&mut out), (0, false));
        assert_eq!(out, [0.0; 4]);
        shared.queue.lock().unwrap().paused = false;
        let mut out = [9.0; 6];
        assert_eq!(shared.fill(&mut out).0, 2);
        assert_eq!(out, [0.1, 0.2, 0.3, 0.4, 0.0, 0.0]);
        shared.queue.lock().unwrap().decoded_all = true;
        assert_eq!(shared.fill(&mut out), (0, true));
    }
}
