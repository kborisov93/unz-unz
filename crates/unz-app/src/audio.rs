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
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Instant;

use anyhow::Result;
use unz_core::decode::{Decoder, Resampler};

/// Always two channels out: mono is doubled, extra channels are dropped.
const CHANNELS: usize = 2;
/// How long a change of the volume takes: a sudden one clicks.
const FADE_SECS: f32 = 0.02;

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
    /// Seconds between handing audio to the output and hearing it (the sound
    /// server's buffer and the sound card), measured while playing.
    delay_secs: f64,
    /// When `delay_secs` was right, if it's measured for every chunk: it gets
    /// shorter from then on, as the chunk is played.
    delay_at: Option<Instant>,
    /// A seek the decoder hasn't done yet.
    seek_to: Option<f64>,
    /// The decoder reached the end of the file.
    decoded_all: bool,
    /// Stop everything (a new track, or the player closed).
    stop: bool,
    error: Option<String>,
    /// What samples are multiplied with right now, on its way to `Shared::gain`;
    /// not set before the first sample.
    gain: Option<f32>,
}

/// The gain samples are multiplied with, as the bits of an `f32`. The volume control
/// sets it, every track's output reads it.
#[derive(Clone)]
struct Gain(Arc<AtomicU32>);

impl Default for Gain {
    fn default() -> Self {
        Gain(Arc::new(AtomicU32::new(1.0f32.to_bits())))
    }
}

#[derive(Default)]
struct Shared {
    gain: Gain,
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
            let target = f32::from_bits(self.gain.0.load(Ordering::Relaxed));
            let mut gain = q.gain.unwrap_or(target);
            let step = 1.0 / (q.rate.max(1) as f32 * FADE_SECS).max(1.0);
            for frame in out[..n].as_chunks_mut::<CHANNELS>().0 {
                gain += (target - gain).clamp(-step, step);
                frame.iter_mut().for_each(|s| *s *= gain);
            }
            q.gain = Some(gain);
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
    gain: Gain,
}

impl Player {
    /// 0 (silent) to 1 (as the file is). Also for the tracks played next.
    pub fn set_volume(&mut self, volume: f32) {
        // squared: half the way of the control sounds about half as loud
        let gain = volume.clamp(0.0, 1.0).powi(2);
        self.gain.0.store(gain.to_bits(), Ordering::Relaxed);
    }

    /// Starts playing `path` from the beginning, replacing what was playing.
    pub fn play(&mut self, path: &Path, label: String, track_id: i64) -> Result<()> {
        self.stop();
        let decoder = Decoder::open(path)?;
        let duration_s = decoder.duration_s;
        let shared = Arc::new(Shared {
            gain: self.gain.clone(),
            ..Default::default()
        });
        let output = output::Output::start(shared.clone(), decoder.rate)?;
        shared.queue.lock().unwrap().rate = output.rate();
        let for_thread = shared.clone();
        thread::Builder::new()
            .name("audio-decoder".into())
            .spawn(move || run(decoder, &for_thread))?;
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
                None if q.rate > 0 => {
                    let handed = q.played_frames as f64 / q.rate as f64;
                    // what's been heard lags what's been handed over; when paused,
                    // what was handed over plays out, so no lag to take off
                    let since = q.delay_at.map_or(0.0, |at| at.elapsed().as_secs_f64());
                    let delay = if q.paused {
                        0.0
                    } else {
                        (q.delay_secs - since).clamp(0.0, handed)
                    };
                    q.base_secs + handed - delay
                }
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

/// Decodes until the end or a stop, keeping about a second queued.
fn run(mut decoder: Decoder, shared: &Shared) {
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
            resampler = Some(Resampler::new(decoder.rate, out_rate));
        }
        let resampler = resampler.as_mut().unwrap();

        if let Some(target) = seek {
            let actual = decoder.seek(target);
            resampler.reset();
            let mut q = shared.queue.lock().unwrap();
            q.samples.clear();
            q.base_secs = actual;
            q.played_frames = 0;
            q.decoded_all = false;
            q.seek_to = None;
            continue;
        }

        match decoder.next_frames() {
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
        _client: Option<Client>,
        rate: u32,
    }

    impl Output {
        /// Plays at the file's own rate: the server converts if it needs to.
        pub fn start(shared: Arc<Shared>, rate: u32) -> Result<Output> {
            // (tests are silent too, except the ones that are about the sound server)
            let wish = std::env::var("UNZ_AUDIO").unwrap_or_default();
            if wish == "silent" || (cfg!(test) && wish != "real") {
                return Ok(Output::silent(shared, rate));
            }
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
            let shared_for_delay = shared.clone();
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
            measure_delay(stream.clone(), shared_for_delay, rate);
            Ok(Output {
                stream: Some(stream),
                _client: Some(client),
                rate,
            })
        }

        /// Plays at the right speed but makes no sound (`UNZ_AUDIO=silent`):
        /// for trying the player on a computer without speakers.
        fn silent(shared: Arc<Shared>, rate: u32) -> Output {
            let tick = std::time::Duration::from_millis(20);
            let mut samples = vec![0.0f32; (rate as usize / 50).max(1) * CHANNELS];
            std::thread::spawn(move || {
                loop {
                    std::thread::sleep(tick);
                    shared.fill(&mut samples);
                    if shared.queue.lock().unwrap().stop {
                        break;
                    }
                }
            });
            Output {
                stream: None,
                _client: None,
                rate,
            }
        }

        pub fn rate(&self) -> u32 {
            self.rate
        }
    }

    /// Asks the sound server twice a second how far behind the sound is: what
    /// sits in its buffer plus the sound card's own latency. The playhead takes
    /// it off, so the grid passes the playhead when you hear the beat. Ends when
    /// the stream closes or the track stops.
    fn measure_delay(stream: PlaybackStream, shared: Arc<Shared>, rate: u32) {
        std::thread::spawn(move || {
            let bytes_per_second = (rate as usize * CHANNELS * 4) as f64;
            loop {
                std::thread::sleep(std::time::Duration::from_millis(500));
                let Ok(t) = futures::executor::block_on(stream.timing_info()) else {
                    break;
                };
                let buffered = (t.write_offset - t.read_offset).max(0) as f64 / bytes_per_second;
                let delay = (buffered + t.sink_usec as f64 / 1e6).min(1.0);
                let mut q = shared.queue.lock().unwrap();
                if q.stop {
                    break;
                }
                q.delay_secs = delay;
            }
        });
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
    use std::time::Instant;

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
                    move |out: &mut [f32], info| {
                        let frames = out.len() / device_channels.max(1);
                        stereo.resize(frames * CHANNELS, 0.0f32);
                        // how long until this chunk's first sample is heard, and its last
                        let time = info.timestamp();
                        let first = time.playback.saturating_duration_since(time.callback).as_secs_f64();
                        shared.fill(&mut stereo);
                        {
                            let mut q = shared.queue.lock().unwrap();
                            q.delay_secs = first.min(1.0) + frames as f64 / rate.max(1) as f64;
                            q.delay_at = Some(Instant::now());
                        }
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
    #[ignore = "needs a sound server; run with UNZ_AUDIO=real and --ignored"]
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
    fn the_position_runs_on_between_two_chunks() {
        let shared = Arc::new(Shared::default());
        {
            let mut q = shared.queue.lock().unwrap();
            q.rate = 1000;
            q.samples.extend(std::iter::repeat_n(0.0f32, 4000));
        }
        let mut player = Player::default();
        player.shared = Some(shared.clone());
        shared.fill(&mut [0.0; 2000]); // a second is handed over...
        {
            let mut q = shared.queue.lock().unwrap();
            q.delay_secs = 0.6;
            q.delay_at = Some(Instant::now() - std::time::Duration::from_millis(200));
        }
        // ...and 0.2 s ago, its end was 0.6 s away
        assert!((player.position() - 0.6).abs() < 0.05, "at {}", player.position());
        let long_ago = Instant::now().checked_sub(std::time::Duration::from_secs(5));
        shared.queue.lock().unwrap().delay_at = long_ago;
        assert_eq!(player.position(), 1.0, "not past what was handed over");
    }

    #[test]
    fn the_volume_fades_to_its_new_value() {
        let mut player = Player::default();
        player.set_volume(0.5);
        let shared = Shared {
            gain: player.gain.clone(),
            ..Default::default()
        };
        {
            let mut q = shared.queue.lock().unwrap();
            q.rate = 1000; // 20 frames to fade over the whole range
            q.samples.extend(std::iter::repeat_n(1.0f32, 200));
        }
        let mut out = [0.0; 40];
        shared.fill(&mut out);
        assert_eq!(out, [0.25; 40]); // a track starts at the volume that's set
        player.set_volume(1.0);
        shared.fill(&mut out);
        assert!((out[0] - 0.3).abs() < 1e-6 && out[0] == out[1], "no jump: {}", out[0]);
        assert_eq!(out[39], 1.0);
        player.set_volume(0.0);
        shared.fill(&mut out);
        shared.fill(&mut out);
        assert_eq!(out, [0.0; 40]);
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

#[cfg(all(test, target_os = "linux"))]
mod delay_probe {
    use super::*;

    #[test]
    #[ignore = "needs a sound server; run with UNZ_AUDIO=real and --ignored; plays silence"]
    fn delay_on_this_machine() {
        let shared = Arc::new(Shared::default());
        {
            let mut q = shared.queue.lock().unwrap();
            q.rate = 44_100;
            q.samples.extend(std::iter::repeat_n(0.0f32, 44_100 * CHANNELS * 4));
        }
        let _out = output::Output::start(shared.clone(), 44_100).unwrap();
        for _ in 0..6 {
            std::thread::sleep(std::time::Duration::from_millis(500));
            let q = shared.queue.lock().unwrap();
            println!(
                "handed {:.3}s  delay {:.3}s",
                q.played_frames as f64 / 44_100.0,
                q.delay_secs
            );
        }
        shared.queue.lock().unwrap().stop = true;
    }
}
