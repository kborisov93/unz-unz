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
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::Connection;

use crate::analysis::cues::Cue;
use crate::analysis::grid::BeatGrid;
use crate::analysis::key::Key;
use crate::analysis::waveform::{SLICES_PER_SECOND, Slice, Waveform};
use crate::config::Settings;
use crate::library_index;
use crate::own_playlists;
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
    /// In Pioneer's time, like the cues and the waveform (see `lead_s`).
    pub grid: Option<BeatGrid>,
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

    /// Every beat in the track.
    pub fn beats(&self) -> Vec<GridBeat> {
        let Some(grid) = &self.grid else {
            return Vec::new();
        };
        let first = (grid.beat_at(0.0) - 1e-6).ceil() as i64;
        (first..)
            .map(|k| GridBeat {
                time_s: grid.time_of(k as f64).max(0.0),
                number: (k.rem_euclid(4) + 1) as u8,
                bpm: grid.bpm_at(k as f64 + 0.5),
            })
            .take_while(|b| b.time_s < self.duration_s)
            .collect()
    }
}

/// One beat, as players want it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridBeat {
    pub time_s: f64,
    /// In the bar: 1-4.
    pub number: u8,
    /// The tempo from here to the next beat.
    pub bpm: f64,
}

/// How much later the same sound is on Pioneer's clock than on ours, in seconds.
///
/// MP3s made by LAME (most of them) start with a frame that holds no music but
/// facts about the file. We skip it, like most players. Rekordbox and the CDJs play
/// it, as 26 ms of silence: without this, everything we export for such a file
/// would be that much too early. They do know the same frame of other encoders
/// (ffmpeg's "Lavc") and skip it. Measured on 250 files analysed by Rekordbox.
fn lead_s(path: &Path) -> f64 {
    let Ok(mut file) = std::fs::File::open(path) else {
        return 0.0;
    };
    first_frame(&mut file).map_or(0.0, |frame| lame_lead_s(&frame))
}

/// The start of an MP3's first frame, after its ID3 tags.
fn first_frame(file: &mut (impl Read + Seek)) -> Option<Vec<u8>> {
    let mut start = 0u64;
    let mut head = [0u8; 10];
    loop {
        file.seek(SeekFrom::Start(start)).ok()?;
        file.read_exact(&mut head).ok()?;
        if &head[..3] != b"ID3" {
            break;
        }
        let size = head[6..].iter().fold(0u64, |n, b| n << 7 | (b & 0x7f) as u64);
        start += 10 + size;
    }
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut bytes = Vec::new();
    file.take(16 << 10).read_to_end(&mut bytes).ok()?;
    // there may be some padding first
    let is_frame =
        |b: &[u8]| b[0] == 0xff && b[1] & 0xe6 == 0xe2 && !matches!(b[2] >> 4, 0 | 15) && b[2] & 0x0c != 0x0c;
    let at = bytes.windows(3).position(is_frame)?;
    Some(bytes.split_off(at))
}

/// The length of the frame, if it's one of LAME's with facts in it.
fn lame_lead_s(frame: &[u8]) -> f64 {
    let facts = &frame[..frame.len().min(200)];
    let find = |tag: &[u8]| facts.windows(tag.len()).position(|w| w == tag);
    let Some(tag) = find(b"Xing").or_else(|| find(b"Info")).filter(|at| *at < 60) else {
        return 0.0;
    };
    // which facts are there: frames, bytes, a table for seeking, quality; then the encoder
    let flags = frame.get(tag + 7).copied().unwrap_or(0);
    let sizes = [(1, 4), (2, 4), (4, 100), (8, 4)];
    let skip: usize = sizes.iter().filter(|(bit, _)| flags & bit != 0).map(|(_, n)| n).sum();
    if frame.get(tag + 8 + skip..tag + 12 + skip) != Some(&b"LAME"[..]) {
        return 0.0;
    }
    let mpeg1 = frame[1] & 0x18 == 0x18;
    let rate = [44_100.0, 48_000.0, 32_000.0][(frame[2] >> 2 & 3).min(2) as usize];
    match (mpeg1, frame[1] & 0x18) {
        (true, _) => 1152.0 / rate,
        (_, 0x10) => 576.0 / (rate / 2.0),
        _ => 576.0 / (rate / 4.0),
    }
}

/// The waveform with this much silence before it.
fn delayed(mut wave: Waveform, seconds: f64) -> Waveform {
    let slices = (seconds * SLICES_PER_SECOND).round() as usize;
    wave.slices.splice(0..0, std::iter::repeat_n(Slice::default(), slices));
    wave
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
    let lead_s = if info.codec == "mp3" { lead_s(path) } else { 0.0 };
    let cues: Vec<Cue> = analysis
        .as_ref()
        .and_then(|a| a.cues.as_deref())
        .and_then(|c| serde_json::from_str(c).ok())
        .unwrap_or_default();
    let later = |c: Cue| Cue {
        time_s: c.time_s + lead_s,
        ..c
    };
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
        grid: analysis.as_ref().and_then(|a| a.grid()).map(|g| g.shifted(lead_s)),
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
        cues: cues.into_iter().map(later).collect(),
        waveform: analysis
            .as_ref()
            .and_then(|a| a.waveform.as_deref())
            .and_then(Waveform::from_bytes)
            .map(|w| delayed(w, lead_s)),
        sound_tags: sound_tags(conn, track.id),
        date_added: track
            .imported_at
            .map(|t| t.format("%Y-%m-%d").to_string())
            .unwrap_or_else(|| crate::db::now().format("%Y-%m-%d").to_string()),
    })
}

/// The track's sound tags that apply.
fn sound_tags(conn: &Connection, track_id: i64) -> Vec<String> {
    crate::sound::tags::of_track(conn, track_id)
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.applies())
        .map(|t| t.tag)
        .collect()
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

/// What to export: these sources and the user's playlists (by number), each as a
/// playlist. Neither: every track that has a file, and all lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Selection {
    pub sources: Vec<i64>,
    pub playlists: Vec<i64>,
}

impl Selection {
    pub fn is_everything(&self) -> bool {
        self.sources.is_empty() && self.playlists.is_empty()
    }
}

/// The tracks and playlists to export: the user's playlists first, then the sources.
pub fn collect(conn: &Connection, _settings: &Settings, what: &Selection) -> Result<Export> {
    let everything = what.is_everything();
    let all_sources: Vec<(i64, String)> = conn
        .prepare("SELECT id, coalesce(nullif(name, ''), url) FROM sources ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    // (name, track ids) of each list
    let mut lists: Vec<(String, Vec<i64>)> = own_playlists::all(conn)?
        .into_iter()
        .filter(|p| everything || what.playlists.contains(&p.id))
        .map(|p| (p.name, p.tracks))
        .collect();
    for (id, name) in all_sources {
        if !everything && !what.sources.contains(&id) {
            continue;
        }
        let ids = conn
            .prepare(
                "SELECT i.track_id FROM source_items i WHERE i.source_id = ?1 AND i.removed_at IS NULL
                   AND i.track_id IS NOT NULL
                 ORDER BY coalesce(i.position, 1000000), i.id",
            )?
            .query_map([id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        lists.push((name, ids));
    }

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

    if everything {
        let ids: Vec<i64> = conn
            .prepare("SELECT id FROM tracks WHERE local_path IS NOT NULL AND kind != 'file' ORDER BY artist, title")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        for id in ids {
            add(&mut export, id)?;
        }
    }
    for (name, ids) in lists {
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
            grid: Some(BeatGrid::straight(128.0, 1.0)),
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
        // 128 BPM: a beat is 0.46875 s; before the "1" at 1.0 s there's room for two
        let beats = t.beats();
        assert!((beats[0].time_s - (1.0 - 2.0 * 0.46875)).abs() < 1e-9);
        assert_eq!((beats[0].number, beats[0].bpm), (3, 128.0));
        assert_eq!((beats[2].time_s, beats[2].number), (1.0, 1));
        assert_eq!(beats[3].number, 2);
        assert!(beats.last().unwrap().time_s < 30.0);
    }

    #[test]
    fn mp3s_by_lame_are_later_on_pioneer_players() {
        // MPEG-1 layer 3, 128 kbps, 44.1 kHz; 32 bytes of side information, then the facts
        let frame = |encoder: &[u8]| {
            let mut f = vec![0xff, 0xfb, 0x90, 0x00];
            f.resize(36, 0);
            f.extend(b"Info\0\0\0\x0f");
            f.resize(f.len() + 112, 0);
            f.extend(encoder);
            f.resize(417, 0);
            f
        };
        assert!((lame_lead_s(&frame(b"LAME3.100")) - 1152.0 / 44_100.0).abs() < 1e-9);
        assert_eq!(lame_lead_s(&frame(b"Lavc58.35")), 0.0);
        assert_eq!(lame_lead_s(&[0xff, 0xfb, 0x90, 0x00]), 0.0);
        // after a tag of 300 bytes
        let mut file = b"ID3\x04\0\0\0\0\x02\x2c".to_vec();
        file.resize(310, 7);
        file.extend(frame(b"LAME3.99r"));
        let found = first_frame(&mut std::io::Cursor::new(file)).unwrap();
        assert!(lame_lead_s(&found) > 0.026);

        let wave = Waveform {
            slices: vec![Slice {
                peak: 9,
                ..Default::default()
            }],
        };
        assert_eq!(
            delayed(wave, 1152.0 / 44_100.0).slices.iter().position(|s| s.peak == 9),
            Some(4)
        );
    }

    #[test]
    fn own_playlists_are_exported_in_their_order() -> Result<()> {
        use crate::testutil::{flac, rows};
        let dir = tempfile::tempdir()?;
        let conn = crate::db::Database::memory()?;
        let track = |title: &str, file: bool| -> i64 {
            let id = rows::track(&conn, "Kesta", title, None, None);
            if file {
                let path = flac(&dir.path().join(format!("{title}.flac")), &[("title", title)]);
                conn.execute(
                    "UPDATE tracks SET local_path = ?1, status = 'imported' WHERE id = ?2",
                    (path.to_str(), id),
                )
                .unwrap();
            }
            id
        };
        let (a, b, c, wanted) = (track("A", true), track("B", true), track("C", true), track("D", false));
        let source = rows::source(&conn, "Likes");
        rows::item(&conn, source, a, Some(0));
        let list = own_playlists::create(&conn, "Friday")?;
        own_playlists::add(&conn, list, &[c, wanted, a])?;
        let names = |what: &Selection| -> Result<Vec<(String, Vec<String>)>> {
            let e = collect(&conn, &Settings::default(), what)?;
            let titles = |p: &ExportPlaylist| p.tracks.iter().map(|&i| e.tracks[i].title.clone()).collect();
            Ok(e.playlists.iter().map(|p| (p.name.clone(), titles(p))).collect())
        };
        let friday = ("Friday".to_string(), vec!["C".to_string(), "A".to_string()]);
        let only = Selection {
            playlists: vec![list],
            ..Default::default()
        };
        assert_eq!(names(&only)?, std::slice::from_ref(&friday));
        assert_eq!(collect(&conn, &Settings::default(), &only)?.tracks.len(), 2);
        let likes = ("Likes".to_string(), vec!["A".to_string()]);
        assert_eq!(names(&Selection::default())?, [friday, likes]);
        assert_eq!(
            collect(&conn, &Settings::default(), &Selection::default())?
                .tracks
                .len(),
            3
        );
        let _ = b;
        Ok(())
    }
}
