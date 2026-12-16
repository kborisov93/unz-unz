//! What a track sounds like, heard by a model instead of read from tags:
//!
//! - its **style**, one of 400 Discogs styles ("Dub Techno", "Acid House",
//!   "Broken Beat"...), which replaces the uploader's genre;
//! - whether it has **vocals**;
//! - an **embedding**: 1280 numbers describing the sound. Tracks that sound
//!   alike have similar numbers, which powers "more like this" and the user's
//!   own tags, taught by example (see `tags`).
//!
//! The worker does one file per tick, after the analysis.

pub mod mel;
pub mod model;
pub mod tags;

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context as _, Result};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::config::Settings;
use crate::decode::{Mono, decode_mono};
use crate::tagging::{self, Changes, Field};

/// Bump when the results would differ, so files are heard again.
pub const VERSION: i64 = 1;

/// At most this many patches per track (about 2 s each, spread over the
/// whole track): plenty for the average, and quick.
const MAX_PATCHES: usize = 64;

/// The 400 style names, as the model has them ("Electronic---Dub Techno").
pub static STYLE_NAMES: LazyLock<Vec<&'static str>> =
    LazyLock::new(|| include_str!("styles.txt").lines().filter(|l| !l.is_empty()).collect());

/// "Electronic---Dub Techno" -> "Dub Techno".
pub fn clean_style(name: &str) -> &str {
    name.rsplit("---").next().unwrap_or(name)
}

/// Above this, a track counts as having vocals.
pub const VOCAL_AT: f32 = 0.6;

/// What the models heard, as stored.
#[derive(Debug, Clone, Default)]
pub struct Sound {
    /// The best-fitting styles, best first, clean names, 0-1.
    pub styles: Vec<(String, f32)>,
    pub voice: Option<f32>,
}

impl Sound {
    /// The style to call the track by.
    pub fn style(&self) -> Option<&str> {
        self.styles.first().map(|(s, _)| s.as_str())
    }

    pub fn vocal(&self) -> bool {
        self.voice.is_some_and(|v| v >= VOCAL_AT)
    }
}

/// Hears a decoded track.
pub fn hear(models: &model::Models, audio: &Mono) -> Result<model::Heard> {
    let audio16k = mel::to_16k(audio);
    let rows = mel::spectrogram(&audio16k);
    let all = if rows.len() < mel::PATCH {
        0
    } else {
        (rows.len() - mel::PATCH) / mel::PATCH_HOP + 1
    };
    let every = all.div_ceil(MAX_PATCHES).max(1);
    let (patches, n) = mel::patches(&rows, every);
    models.hear(&patches, n)
}

/// The next analyzed file the models haven't heard. Files of tracks first.
pub fn next_unheard(conn: &Connection) -> Result<Option<PathBuf>> {
    let skip = crate::analysis::claimed_files() as i64; // being worked on by other threads
    let mut stmt = conn.prepare(
        "SELECT path FROM file_analysis
         WHERE error IS NULL AND version > 0 AND (sound_version IS NULL OR sound_version < ?1)
         ORDER BY analyzed_at DESC LIMIT ?2",
    )?;
    let paths = stmt.query_map(rusqlite::params![VERSION, skip + 1], |r| r.get::<_, String>(0))?;
    crate::analysis::first_unclaimed(paths)
}

fn to_blob(values: &[f32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

pub fn from_blob(bytes: &[u8]) -> Vec<f32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|b| f32::from_le_bytes(*b))
        .collect()
}

/// Keeps what was heard: the 10 best styles, the voice and the embedding.
fn store(conn: &Connection, path: &str, heard: &model::Heard) -> Result<()> {
    let mut order: Vec<usize> = (0..heard.styles.len()).collect();
    order.sort_by(|&a, &b| heard.styles[b].total_cmp(&heard.styles[a]));
    let top: Vec<(&str, f32)> = order
        .iter()
        .take(10)
        .map(|&i| {
            (
                STYLE_NAMES.get(i).copied().unwrap_or("?"),
                (heard.styles[i] * 1000.0).round() / 1000.0,
            )
        })
        .collect();
    conn.execute(
        "UPDATE file_analysis SET sound_version = ?1, styles = ?2, voice = ?3, embedding = ?4 WHERE path = ?5",
        params![
            VERSION,
            serde_json::to_string(&top)?,
            heard.voice as f64,
            to_blob(&heard.embedding),
            path
        ],
    )?;
    Ok(())
}

/// Reads what was heard in a file.
pub fn stored(conn: &Connection, path: &str) -> Result<Option<Sound>> {
    let canonical = dunce::canonicalize(path).map(|p| p.to_string_lossy().into_owned());
    let path = canonical.as_deref().unwrap_or(path);
    let row: Option<(Option<String>, Option<f64>)> = conn
        .query_row(
            "SELECT styles, voice FROM file_analysis WHERE path = ?1 AND sound_version IS NOT NULL",
            [path],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.map(|(styles, voice)| parse(styles.as_deref(), voice)))
}

/// From the stored columns.
pub fn parse(styles: Option<&str>, voice: Option<f64>) -> Sound {
    let styles: Vec<(String, f32)> = styles
        .and_then(|s| serde_json::from_str::<Vec<(String, f32)>>(s).ok())
        .unwrap_or_default()
        .into_iter()
        .map(|(name, score)| (clean_style(&name).to_string(), score))
        .collect();
    Sound {
        styles,
        voice: voice.map(|v| v as f32),
    }
}

/// Marks a file the model couldn't hear (or crashed on), so it isn't tried again.
pub fn mark_unheard(conn: &Connection, path: &Path) -> Result<()> {
    conn.execute(
        "UPDATE file_analysis SET sound_version = ?1, styles = NULL, voice = NULL, embedding = NULL WHERE path = ?2",
        params![VERSION, path.to_string_lossy()],
    )?;
    Ok(())
}

/// Hears one file and keeps the result; then the old genre seeds the user's
/// tags, the style replaces the genre (when allowed), and the tags are
/// suggested for its track. A file that can't be read is marked, not retried.
pub fn process(conn: &Connection, settings: &Settings, path: &Path) -> Result<Option<Sound>> {
    let key = path.to_string_lossy().into_owned();
    let models = model::shared(settings).context("loading the sound models")?;
    let heard = match decode_mono(path, None)
        .with_context(|| format!("reading {}", path.display()))
        .and_then(|audio| hear(&models, &audio))
    {
        Ok(h) => h,
        Err(e) => {
            log::info!("could not hear {}: {e:#}", path.display());
            conn.execute(
                "UPDATE file_analysis SET sound_version = ?1, styles = NULL, voice = NULL, embedding = NULL
                 WHERE path = ?2",
                params![VERSION, key],
            )?;
            return Ok(None);
        }
    };
    store(conn, &key, &heard)?;
    let sound = stored(conn, &key)?.unwrap_or_default();

    let track = tags::track_of_file(conn, path)?;
    if let Some(track_id) = track {
        // new examples from the old genre: the tag learns again
        for tag in tags::seed_from_genre(conn, track_id, path)? {
            tags::train(conn, tag)?;
        }
    }
    if settings.sound.write_genre
        && let Some(style) = sound.style()
        && tagging::writable(settings, path)
    {
        let changes = Changes {
            fields: vec![(Field::Genre, style.to_string())],
            cover: None,
        };
        match tagging::write(path, &changes, true) {
            Ok(w) if !w.fields.is_empty() => tagging::refresh(conn, path)?,
            Ok(_) => {}
            Err(e) => log::warn!("could not write the genre into {}: {e:#}", path.display()),
        }
    }
    if let Some(track_id) = track {
        tags::score_track(conn, track_id)?;
    }
    Ok(Some(sound))
}
