//! Helpers for tests: tiny but valid audio files, built byte by byte, so the tests
//! need no sample files and no ffmpeg.

use std::path::{Path, PathBuf};

/// "fLaC" plus a STREAMINFO block: 44.1 kHz, stereo, 16 bit, no audio frames.
/// Enough for tag reading and writing.
pub fn minimal_flac() -> Vec<u8> {
    let mut info = Vec::new();
    info.extend(4096u16.to_be_bytes()); // min block size
    info.extend(4096u16.to_be_bytes()); // max block size
    info.extend([0; 6]); // min and max frame size: unknown
    // sample rate (20 bits), channels - 1 (3 bits), bits per sample - 1 (5 bits), total samples (36 bits)
    let packed: u64 = (44100 << 44) | (1 << 41) | (15 << 36);
    info.extend(packed.to_be_bytes());
    info.extend([0; 16]); // MD5 of the audio: unknown
    let mut out = b"fLaC".to_vec();
    out.extend([0x80, 0, 0, info.len() as u8]); // last metadata block, type 0 (STREAMINFO)
    out.extend(info);
    out
}

/// A RIFF/WAVE file with 0.1 s of 16-bit stereo silence.
pub fn minimal_wav() -> Vec<u8> {
    let data = vec![0u8; 4410 * 4];
    let mut fmt = Vec::new();
    fmt.extend(1u16.to_le_bytes()); // PCM
    fmt.extend(2u16.to_le_bytes()); // channels
    fmt.extend(44100u32.to_le_bytes());
    fmt.extend((44100u32 * 4).to_le_bytes()); // bytes per second
    fmt.extend(4u16.to_le_bytes()); // bytes per frame
    fmt.extend(16u16.to_le_bytes()); // bits per sample
    let mut body = b"WAVE".to_vec();
    body.extend(b"fmt ");
    body.extend((fmt.len() as u32).to_le_bytes());
    body.extend(fmt);
    body.extend(b"data");
    body.extend((data.len() as u32).to_le_bytes());
    body.extend(data);
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

/// An AIFF file with 0.1 s of 16-bit stereo silence.
pub fn minimal_aiff() -> Vec<u8> {
    let frames = 4410u32;
    let mut comm = Vec::new();
    comm.extend(2u16.to_be_bytes()); // channels
    comm.extend(frames.to_be_bytes());
    comm.extend(16u16.to_be_bytes()); // bits per sample
    comm.extend([0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]); // 44100 as an 80-bit float
    let mut ssnd = vec![0u8; 8]; // offset and block size
    ssnd.extend(vec![0u8; frames as usize * 4]);
    let mut body = b"AIFF".to_vec();
    for (id, chunk) in [(b"COMM", comm), (b"SSND", ssnd)] {
        body.extend(id);
        body.extend((chunk.len() as u32).to_be_bytes());
        body.extend(chunk);
    }
    let mut out = b"FORM".to_vec();
    out.extend((body.len() as u32).to_be_bytes());
    out.extend(body);
    out
}

/// 40 silent MPEG-1 Layer III frames: 128 kbps, 44.1 kHz, about one second.
pub fn minimal_mp3() -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..40 {
        let mut frame = vec![0u8; 417]; // 144 * 128000 / 44100 bytes
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
        out.extend(frame);
    }
    out
}

/// Writes `bytes` to `path`, creating its folder.
pub fn write(path: &Path, bytes: &[u8]) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, bytes).unwrap();
    path.to_path_buf()
}

/// A minimal FLAC at `path` with the given Vorbis comments.
pub fn flac(path: &Path, tags: &[(&str, &str)]) -> PathBuf {
    use lofty::config::{ParseOptions, WriteOptions};
    use lofty::file::AudioFile;
    use lofty::flac::FlacFile;
    write(path, &minimal_flac());
    if !tags.is_empty() {
        let mut file = FlacFile::read_from(&mut std::fs::File::open(path).unwrap(), ParseOptions::new()).unwrap();
        let mut comments = lofty::ogg::tag::VorbisComments::default();
        for (k, v) in tags {
            comments.insert(k.to_uppercase(), v.to_string());
        }
        file.set_vorbis_comments(comments);
        file.save_to_path(path, WriteOptions::default()).unwrap();
    }
    path.to_path_buf()
}

/// Rows for tests, with the columns the Python version filled in by itself.
pub mod rows {
    use rusqlite::{Connection, params};

    use crate::db::{format_time, now};
    use crate::normalize::track_key;

    pub fn source(conn: &Connection, name: &str) -> i64 {
        conn.execute(
            "INSERT INTO sources (kind, url, name, enabled, created_at) VALUES ('soundcloud', ?1, ?2, 1, ?3)",
            params![format!("https://example.com/{name}"), name, format_time(now())],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    /// A new track; change other columns with plain UPDATEs.
    pub fn track(conn: &Connection, artist: &str, title: &str, mix: Option<&str>, duration_s: Option<f64>) -> i64 {
        let t = format_time(now());
        conn.execute(
            "INSERT INTO tracks (key, artist, title, mix, duration_s, kind, status, attempts, force_download,
                                 created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'track', 'new', 0, 0, ?6, ?6)",
            params![track_key(artist, title, mix), artist, title, mix, duration_s, t],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    pub fn item(conn: &Connection, source_id: i64, track_id: i64, position: Option<i64>) -> i64 {
        conn.execute(
            "INSERT INTO source_items (source_id, track_id, external_id, source_url, position, added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                source_id,
                track_id,
                format!("ext-{track_id}"),
                format!("https://example.com/t/{track_id}"),
                position,
                format_time(now())
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    }
}

// ------------------------------------------------------------- test audio

/// Deterministic white noise.
pub fn noise(len: usize) -> Vec<f32> {
    let mut x = 0x2545F4914F6CDD1Du64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
        })
        .collect()
}

/// A sharp low-pass at `hz`, like an MP3 encoder's: nothing left above it.
pub fn brickwall(input: &[f32], rate: f64, hz: f64) -> Vec<f32> {
    fir(&fir(input, rate, hz), rate, hz)
}

/// Windowed-sinc (Blackman) low-pass, 401 taps.
fn fir(input: &[f32], rate: f64, hz: f64) -> Vec<f32> {
    let taps = 401;
    let fc = hz / rate;
    let mid = (taps / 2) as f64;
    let kernel: Vec<f64> = (0..taps)
        .map(|i| {
            let x = i as f64 - mid;
            let sinc = if x == 0.0 {
                2.0 * fc
            } else {
                (2.0 * std::f64::consts::PI * fc * x).sin() / (std::f64::consts::PI * x)
            };
            sinc * (0.42 - 0.5 * (2.0 * std::f64::consts::PI * i as f64 / (taps - 1) as f64).cos()
                + 0.08 * (4.0 * std::f64::consts::PI * i as f64 / (taps - 1) as f64).cos())
        })
        .collect();
    (0..input.len())
        .map(|n| {
            kernel
                .iter()
                .enumerate()
                .filter_map(|(k, w)| Some(*input.get((n + k).checked_sub(taps / 2)?)? as f64 * w))
                .sum::<f64>() as f32
        })
        .collect()
}

/// A 4×4 PNG, for cover art.
pub fn tiny_png() -> Vec<u8> {
    let image = image::RgbImage::from_pixel(4, 4, image::Rgb([200, 40, 40]));
    let mut out = std::io::Cursor::new(Vec::new());
    image.write_to(&mut out, image::ImageFormat::Png).unwrap();
    out.into_inner()
}
