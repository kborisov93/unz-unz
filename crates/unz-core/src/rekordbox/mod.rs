//! Getting the library into Rekordbox and onto Pioneer players.
//!
//! - `xml.rs`: a `rekordbox.xml` for Rekordbox's "Imported Library": tracks with
//!   beat grid, key and cue points, and one playlist per source. Rekordbox then
//!   exports to any player the usual way.
//! - `usb.rs`: straight onto a USB stick, as both Rekordbox databases: the
//!   Device Library (`export.pdb`, every CDJ/XDJ since the CDJ-2000) and
//!   OneLibrary (`exportLibrary.db`, CDJ-3000X, XDJ-AZ, OPUS-QUAD, OMNIS-DUO),
//!   with analysis files (`anlz.rs`) holding the beat grid, cues and waveforms.
//!
//! The Pioneer formats are written with rbox (GPL-3.0), whose authors worked out
//! the file layouts; this module decides what goes into them.

pub mod anlz;
pub mod usb;
pub mod xml;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::Connection;

use crate::analysis::cues::Cue;
use crate::analysis::key::Key;
use crate::analysis::waveform::Waveform;
use crate::config::Settings;
use crate::library_index;
use crate::store;
use crate::tagging::{self, Field};

/// Everything an export needs about one track.
#[derive(Debug, Clone)]
pub struct ExportTrack {
    pub track_id: i64,
    /// The audio file on this computer.
    pub path: PathBuf,
    pub artist: String,
    /// With the mix: "Title (Someone Remix)".
    pub title: String,
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub label: Option<String>,
    pub genre: Option<String>,
    pub year: Option<i32>,
    pub isrc: Option<String>,
    pub key: Option<Key>,
    pub bpm: Option<f64>,
    /// The first downbeat, in seconds.
    pub first_beat_s: Option<f64>,
    pub energy: Option<u8>,
    pub duration_s: f64,
    /// "flac", "mp3", "wav", "aiff", "m4a".
    pub codec: String,
    pub bitrate: Option<i64>,
    pub sample_rate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub size: u64,
    pub cues: Vec<Cue>,
    pub waveform: Option<Waveform>,
    /// Sound tags ("Hypnotic", "Vocal"), written into the comment as #hashtags.
    pub sound_tags: Vec<String>,
    /// "2026-12-13"
    pub date_added: String,
}

impl ExportTrack {
    pub fn extension(&self) -> String {
        self.path
            .extension()
            .map(|e| e.to_string_lossy().to_lowercase())
            .unwrap_or_default()
    }

    /// The front cover embedded in the file.
    pub fn cover(&self) -> Option<Vec<u8>> {
        tagging::read_cover(&self.path)
    }

    /// The first beat at or after the start, its number in the bar (1-4), and
    /// the length of a beat — or `None` without a tempo.
    pub fn grid(&self) -> Option<(f64, u8, f64)> {
        let bpm = self.bpm.filter(|b| *b > 0.0)?;
        let beat = 60.0 / bpm;
        let downbeat = self.first_beat_s.unwrap_or(0.0);
        // step back from the downbeat to the earliest beat inside the track
        let back = (downbeat / beat).floor();
        let first = downbeat - back * beat;
        let number = ((-(back as i64)).rem_euclid(4) + 1) as u8;
        Some((first, number, beat))
    }

    /// Every beat: (time in seconds, number in the bar).
    pub fn beats(&self) -> Vec<(f64, u8)> {
        let Some((first, number, beat)) = self.grid() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut t = first;
        let mut n = number;
        while t < self.duration_s {
            out.push((t, n));
            t += beat;
            n = n % 4 + 1;
        }
        out
    }
}

/// A playlist: a name and its tracks (indexes into `Export::tracks`), in order.
#[derive(Debug, Clone)]
pub struct ExportPlaylist {
    pub name: String,
    pub tracks: Vec<usize>,
}

#[derive(Debug, Clone, Default)]
pub struct Export {
    pub tracks: Vec<ExportTrack>,
    pub playlists: Vec<ExportPlaylist>,
    /// Tracks left out because they sound bad (and weren't accepted).
    pub held_back: usize,
}

fn non_empty(text: Option<String>) -> Option<String> {
    text.map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// One track's export facts: the file's tags first (they are what the DJ sees
/// everywhere else), the track's names when the file has none, and our analysis.
fn export_track(conn: &Connection, track: &crate::models::Track, path: &Path) -> Option<ExportTrack> {
    let info = library_index::read_audio(path)?;
    let tags = tagging::read_fields(path).unwrap_or_default();
    let tag = |f: Field| non_empty(tags.iter().find(|(k, _)| *k == f).map(|(_, v)| v.clone()));
    let analysis = store::file_analysis(conn, &path.to_string_lossy()).ok().flatten();
    let analysis = analysis.filter(|a| a.version > 0);
    let full_title = match track.mix.as_deref().filter(|m| !m.is_empty()) {
        Some(mix) => format!("{} ({mix})", track.title),
        None => track.title.clone(),
    };
    let key = analysis
        .as_ref()
        .and_then(|a| a.key.as_deref())
        .or(tags.iter().find(|(k, _)| *k == Field::Key).map(|(_, v)| v.as_str()))
        .and_then(Key::parse);
    let bpm = analysis
        .as_ref()
        .and_then(|a| a.bpm)
        .or_else(|| tag(Field::Bpm).and_then(|b| b.parse().ok()));
    Some(ExportTrack {
        track_id: track.id,
        path: path.to_path_buf(),
        artist: tag(Field::Artist).unwrap_or_else(|| track.artist.clone()),
        title: tag(Field::Title).unwrap_or(full_title),
        album: tag(Field::Album),
        album_artist: tag(Field::AlbumArtist),
        label: tag(Field::Label),
        genre: tag(Field::Genre),
        year: tag(Field::Year).and_then(|y| y.get(..4).and_then(|y| y.parse().ok())),
        isrc: tag(Field::Isrc),
        key,
        bpm,
        first_beat_s: analysis.as_ref().and_then(|a| a.grid_offset_s),
        energy: analysis.as_ref().and_then(|a| a.energy).map(|e| e as u8),
        duration_s: info
            .duration_s
            .or(analysis.as_ref().and_then(|a| a.duration_s))
            .unwrap_or(0.0),
        codec: info.codec.clone(),
        bitrate: info.bitrate,
        sample_rate: info.sample_rate,
        bit_depth: info.bit_depth,
        size: info.size,
        cues: analysis
            .as_ref()
            .and_then(|a| a.cues.as_deref())
            .and_then(|c| serde_json::from_str(c).ok())
            .unwrap_or_default(),
        waveform: analysis
            .as_ref()
            .and_then(|a| a.waveform.as_deref())
            .and_then(Waveform::from_bytes),
        sound_tags: sound_tags(conn, track.id, path),
        date_added: track
            .imported_at
            .map(|t| t.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| crate::db::now().format("%Y-%m-%d").to_string()),
    })
}

/// The track's sound tags that apply, and "Vocal" when the model heard singing.
fn sound_tags(conn: &Connection, track_id: i64, path: &Path) -> Vec<String> {
    let mut tags: Vec<String> = crate::sound::tags::of_track(conn, track_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.applies())
        .map(|t| t.tag)
        .collect();
    let heard = crate::sound::stored(conn, &path.to_string_lossy()).ok().flatten();
    if heard.is_some_and(|h| h.vocal()) {
        tags.push("Vocal".into());
    }
    tags
}

/// The comment players show and search: "Energy 7 #hypnotic #peak-time".
pub fn comment(t: &ExportTrack) -> String {
    let energy = t.energy.map(|e| format!("Energy {e}"));
    let tags = t
        .sound_tags
        .iter()
        .map(|tag| format!("#{}", tag.trim().to_lowercase().replace(char::is_whitespace, "-")));
    energy.into_iter().chain(tags).collect::<Vec<_>>().join(" ")
}

/// The tracks and playlists to export. `sources` empty: every track that has
/// a file, and every source as a playlist; otherwise only those sources.
pub fn collect(conn: &Connection, _settings: &Settings, sources: &[i64]) -> Result<Export> {
    let all_sources: Vec<(i64, String)> = conn
        .prepare("SELECT id, coalesce(nullif(name, ''), url) FROM sources ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let chosen: Vec<(i64, String)> = if sources.is_empty() {
        all_sources
    } else {
        all_sources.into_iter().filter(|(id, _)| sources.contains(id)).collect()
    };

    let mut export = Export::default();
    let mut index: HashMap<i64, Option<usize>> = HashMap::new();
    let mut add = |export: &mut Export, track_id: i64| -> Result<Option<usize>> {
        if let Some(i) = index.get(&track_id) {
            return Ok(*i);
        }
        let i = match store::track(conn, track_id)? {
            Some(t) if t.held_back() => {
                export.held_back += 1;
                None
            }
            Some(t) => match t.local_path.as_deref().map(PathBuf::from).filter(|p| p.is_file()) {
                Some(path) => export_track(conn, &t, &path).map(|e| {
                    export.tracks.push(e);
                    export.tracks.len() - 1
                }),
                None => None,
            },
            None => None,
        };
        index.insert(track_id, i);
        Ok(i)
    };

    if sources.is_empty() {
        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM tracks WHERE local_path IS NOT NULL ORDER BY artist, title")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in ids {
            add(&mut export, id)?;
        }
    }
    for (source_id, name) in chosen {
        let ids: Vec<i64> = conn
            .prepare(
                "SELECT i.track_id FROM source_items i WHERE i.source_id = ?1 AND i.removed_at IS NULL
                   AND i.track_id IS NOT NULL
                 ORDER BY coalesce(i.position, 1000000), i.id",
            )?
            .query_map([source_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        let mut tracks = Vec::new();
        for id in ids {
            if let Some(i) = add(&mut export, id)?
                && !tracks.contains(&i)
            {
                tracks.push(i);
            }
        }
        if !tracks.is_empty() {
            export.playlists.push(ExportPlaylist { name, tracks });
        }
    }
    Ok(export)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn track(path: &Path, title: &str) -> ExportTrack {
        ExportTrack {
            track_id: 1,
            path: path.to_path_buf(),
            artist: "Kesta".into(),
            title: title.into(),
            album: Some("Lowfield EP".into()),
            album_artist: None,
            label: Some("Fenland Records".into()),
            genre: Some("Techno".into()),
            year: Some(2018),
            isrc: None,
            key: Key::parse("8A"),
            bpm: Some(128.0),
            first_beat_s: Some(1.0),
            energy: Some(7),
            duration_s: 30.0,
            codec: "flac".into(),
            bitrate: Some(900),
            sample_rate: Some(44100),
            bit_depth: Some(16),
            size: 1000,
            cues: vec![
                Cue {
                    time_s: 1.0,
                    hot: Some(0),
                    loop_s: None,
                    label: "Start".into(),
                },
                Cue {
                    time_s: 1.0,
                    hot: None,
                    loop_s: Some(15.0),
                    label: "Intro loop".into(),
                },
                Cue {
                    time_s: 16.0,
                    hot: Some(1),
                    loop_s: None,
                    label: "Drop".into(),
                },
                Cue {
                    time_s: 16.0,
                    hot: None,
                    loop_s: None,
                    label: "Drop".into(),
                },
            ],
            waveform: None,
            sound_tags: vec!["Peak Time".into()],
            date_added: "2026-12-13".into(),
        }
    }

    #[test]
    fn the_grid_starts_at_the_first_beat_in_the_track() {
        let t = track(Path::new("x.flac"), "Lowfield");
        // 128 BPM: a beat is 0.46875 s; the downbeat at 1.0 s is beat 3 of the 1st bar's predecessor
        let (first, number, beat) = t.grid().unwrap();
        assert!((beat - 0.46875).abs() < 1e-9);
        assert!((first - (1.0 - 2.0 * 0.46875)).abs() < 1e-9);
        assert_eq!(number, 3);
        let beats = t.beats();
        assert_eq!(beats[2], (1.0, 1));
        assert_eq!(beats[3].1, 2);
        assert!(beats.last().unwrap().0 < 30.0);
    }
}
