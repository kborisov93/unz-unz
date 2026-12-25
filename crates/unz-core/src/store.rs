//! Reading and changing rows: the queries the app's screens need.

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row};

use crate::analysis::grid::BeatGrid;
use crate::db::{now, parse_time};
use crate::models::{Source, SourceKind, Track, TrackStatus};

/// SQL for `Track::flagged`: sounds bad, no better version found (yet).
pub const FLAGGED: &str = "quality_grade = 'audible' AND coalesce(quality_search, '') NOT IN ('upgrading', 'recheck')";

/// A track as the track list shows it: the row plus the names of the sources it's in.
#[derive(Debug, Clone)]
pub struct TrackRow {
    pub track: Track,
    pub sources: Vec<String>,
    /// What the checks and the analysis found in the imported file.
    pub file: FileFacts,
    /// The sound tags that apply: the user's, and what was heard in the file.
    pub tags: Vec<String>,
}

/// From `file_analysis`, for the file at the track's `local_path`.
#[derive(Debug, Clone, Default)]
pub struct FileFacts {
    /// When the file was last analysed; `None` until then.
    pub analyzed_at: Option<String>,
    /// "ok", "suspect", "fake" or "error"; `None` until checked.
    pub quality: Option<String>,
    pub quality_note: Option<String>,
    /// The versions of the analysis and the sound model that ran on it (0: neither).
    pub version: i64,
    pub sound_version: i64,
    /// Why the file couldn't be read.
    pub error: Option<String>,
    pub bpm: Option<f64>,
    /// Camelot ("8A"); shown in the chosen notation.
    pub key: Option<String>,
    /// 1 to 10.
    pub energy: Option<i64>,
    /// What the sound model heard (empty until it has).
    pub sound: crate::sound::Sound,
}

/// Everything stored about one file in `file_analysis`.
#[derive(Debug, Clone, Default)]
pub struct FileAnalysis {
    pub path: String,
    /// The analysis version that filled bpm/key/... (0: only the spectrum check so far).
    pub version: i64,
    pub error: Option<String>,
    pub duration_s: Option<f64>,
    pub cutoff_hz: Option<f64>,
    pub quality: Option<String>,
    pub quality_note: Option<String>,
    pub bpm: Option<f64>,
    /// Seconds from the start of the file to the first downbeat.
    pub grid_offset_s: Option<f64>,
    /// JSON, when the grid isn't straight; read it all with `grid`.
    pub grid_bends: Option<String>,
    pub key: Option<String>,
    pub energy: Option<i64>,
    pub loudness: Option<f64>,
    pub waveform: Option<Vec<u8>>,
    /// JSON list of cue points and loops.
    pub cues: Option<String>,
}

impl FileAnalysis {
    pub fn grid(&self) -> Option<BeatGrid> {
        BeatGrid::stored(self.bpm, self.grid_offset_s, self.grid_bends.as_deref())
    }
}

/// What `file_analysis` has for `path`.
pub fn file_analysis(conn: &Connection, path: &str) -> Result<Option<FileAnalysis>> {
    use rusqlite::OptionalExtension as _;
    // stored under the canonical path, like the library index
    let canonical = dunce::canonicalize(path).map(|p| p.to_string_lossy().into_owned());
    let path = canonical.as_deref().unwrap_or(path);
    Ok(conn
        .query_row("SELECT * FROM file_analysis WHERE path = ?1", [path], |r| {
            Ok(FileAnalysis {
                path: r.get("path")?,
                version: r.get("version")?,
                error: r.get("error")?,
                duration_s: r.get("duration_s")?,
                cutoff_hz: r.get("cutoff_hz")?,
                quality: r.get("quality")?,
                quality_note: r.get("quality_note")?,
                bpm: r.get("bpm")?,
                grid_offset_s: r.get("grid_offset_s")?,
                grid_bends: r.get("grid_bends")?,
                key: r.get("key")?,
                energy: r.get("energy")?,
                loudness: r.get("loudness")?,
                waveform: r.get("waveform")?,
                cues: r.get("cues")?,
            })
        })
        .optional()?)
}

impl FileFacts {
    fn from_row(row: &Row) -> rusqlite::Result<FileFacts> {
        Ok(FileFacts {
            analyzed_at: row.get("fa_analyzed_at")?,
            quality: row.get("fa_quality")?,
            quality_note: row.get("fa_quality_note")?,
            version: row.get::<_, Option<i64>>("fa_version")?.unwrap_or(0),
            sound_version: row.get::<_, Option<i64>>("fa_sound_version")?.unwrap_or(0),
            error: row.get("fa_error")?,
            bpm: row.get("fa_bpm")?,
            key: row.get("fa_key")?,
            energy: row.get("fa_energy")?,
            sound: crate::sound::parse(
                row.get::<_, Option<String>>("fa_styles")?.as_deref(),
                row.get::<_, Option<String>>("fa_sounds")?.as_deref(),
                row.get("fa_voice")?,
            ),
        })
    }
}

/// A source with how many of its tracks are wanted and how many we have.
#[derive(Debug, Clone)]
pub struct SourceRow {
    pub source: Source,
    pub tracks: i64,
    pub have: i64,
}

fn time(row: &Row, column: &str) -> rusqlite::Result<Option<chrono::NaiveDateTime>> {
    Ok(row.get::<_, Option<String>>(column)?.as_deref().and_then(parse_time))
}

/// Reads a `tracks` row. Unknown status text (from a newer version) reads as `New`.
pub(crate) fn track_from_row(row: &Row) -> rusqlite::Result<Track> {
    let status: String = row.get("status")?;
    Ok(Track {
        id: row.get("id")?,
        key: row.get("key")?,
        artist: row.get("artist")?,
        title: row.get("title")?,
        mix: row.get("mix")?,
        duration_s: row.get("duration_s")?,
        artwork_url: row.get("artwork_url")?,
        kind: row.get("kind")?,
        status: TrackStatus::parse(&status).unwrap_or(TrackStatus::New),
        search_override: row.get("search_override")?,
        local_path: row.get("local_path")?,
        force_download: row.get::<_, Option<bool>>("force_download")?.unwrap_or(false),
        error: row.get("error")?,
        file_format: row.get("file_format")?,
        file_bitrate: row.get("file_bitrate")?,
        file_bit_depth: row.get("file_bit_depth")?,
        file_sample_rate: row.get("file_sample_rate")?,
        file_size: row.get("file_size")?,
        file_duration_s: row.get("file_duration_s")?,
        soulseek_user: row.get("soulseek_user")?,
        soulseek_path: row.get("soulseek_path")?,
        imported_at: time(row, "imported_at")?,
        quality_grade: row.get("quality_grade")?,
        quality_search: row.get("quality_search")?,
        quality_accepted: row.get::<_, Option<bool>>("quality_accepted")?.unwrap_or(false),
        attempts: row.get("attempts")?,
        next_attempt_at: time(row, "next_attempt_at")?,
        created_at: time(row, "created_at")?.unwrap_or_default(),
        updated_at: time(row, "updated_at")?.unwrap_or_default(),
    })
}

fn source_from_row(row: &Row) -> rusqlite::Result<Source> {
    let kind: String = row.get("kind")?;
    Ok(Source {
        id: row.get("id")?,
        kind: SourceKind::parse(&kind).unwrap_or(SourceKind::Youtube),
        url: row.get("url")?,
        name: row.get("name")?,
        enabled: row.get("enabled")?,
        folder: row.get("folder")?,
        last_synced_at: time(row, "last_synced_at")?,
        created_at: time(row, "created_at")?.unwrap_or_default(),
    })
}

/// The columns `FileFacts::from_row` reads, of `file_analysis a`.
const FACTS: &str = "a.analyzed_at AS fa_analyzed_at, a.quality AS fa_quality, a.quality_note AS fa_quality_note,
     a.version AS fa_version, a.sound_version AS fa_sound_version, a.error AS fa_error, a.bpm AS fa_bpm,
     a.key AS fa_key, a.energy AS fa_energy, a.styles AS fa_styles, a.sounds AS fa_sounds, a.voice AS fa_voice";

/// One track, if it exists.
pub fn track(conn: &Connection, id: i64) -> Result<Option<Track>> {
    Ok(conn
        .query_row("SELECT * FROM tracks WHERE id = ?1", [id], track_from_row)
        .optional()?)
}

/// Every track, newest first, with the names of the sources it's in.
pub fn tracks(conn: &Connection) -> Result<Vec<TrackRow>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT t.*, (
             SELECT group_concat(coalesce(s.name, s.url), char(31))
             FROM source_items i JOIN sources s ON s.id = i.source_id
             WHERE i.track_id = t.id AND i.removed_at IS NULL
         ) AS source_names, (
             SELECT group_concat(g.tag, char(31)) FROM track_sound_tags g
             WHERE g.track_id = t.id AND g.origin IN ('user', 'genre')
         ) AS sound_tags, (
             SELECT group_concat(g.tag, char(31)) FROM track_sound_tags g
             WHERE g.track_id = t.id AND g.origin = 'no'
         ) AS not_tags,
         {FACTS}
         FROM tracks t LEFT JOIN file_analysis a ON a.path IN (t.local_path, ?1 || t.local_path)
         ORDER BY t.created_at DESC, t.id DESC",
    ))?;
    // local_path may be relative to the working folder; file_analysis has absolute paths
    let cwd = std::env::current_dir()
        .and_then(dunce::canonicalize)
        .map(|d| format!("{}{}", d.display(), std::path::MAIN_SEPARATOR))
        .unwrap_or_default();
    let rows = stmt.query_map([cwd], |row| {
        let names: Option<String> = row.get("source_names")?;
        let split = |list: Option<String>| -> Vec<String> {
            list.map(|n| n.split('\u{1f}').map(String::from).collect())
                .unwrap_or_default()
        };
        let mut tags = split(row.get("sound_tags")?);
        let not = split(row.get("not_tags")?);
        let file = FileFacts::from_row(row)?;
        // what was heard in the file, unless the user said it isn't there
        for sound in &file.sound.sounds {
            if !tags.iter().chain(&not).any(|t| t.eq_ignore_ascii_case(&sound.name)) {
                tags.push(sound.name.clone());
            }
        }
        Ok(TrackRow {
            track: track_from_row(row)?,
            // char(31), the "unit separator", can't appear in a name, unlike a comma
            sources: split(names),
            file,
            tags,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The files of the library that aren't the file of any of `tracks`, as rows of the
/// same kind, by artist and title. They aren't tracks (yet): their id is the file's
/// number, negative. `as_tracks` makes them tracks.
pub fn other_files(conn: &Connection, tracks: &[TrackRow]) -> Result<Vec<TrackRow>> {
    let known: std::collections::HashSet<&str> = tracks.iter().filter_map(|r| r.track.local_path.as_deref()).collect();
    let mut stmt = conn.prepare(&format!(
        "SELECT l.*, {FACTS} FROM library_files l LEFT JOIN file_analysis a ON a.path = l.path
         ORDER BY lower(l.artist), lower(l.title)"
    ))?;
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let path: String = row.get("path")?;
        if known.contains(path.as_str()) {
            continue;
        }
        let file = FileFacts::from_row(row)?;
        let since = time(row, "scanned_at")?.unwrap_or_else(now);
        out.push(TrackRow {
            track: Track {
                id: -row.get::<_, i64>("id")?,
                key: row.get("key")?,
                artist: row.get::<_, Option<String>>("artist")?.unwrap_or_default(),
                title: row.get::<_, Option<String>>("title")?.unwrap_or_default(),
                mix: row.get("mix")?,
                duration_s: row.get("duration_s")?,
                artwork_url: None,
                kind: FILE_KIND.into(),
                status: TrackStatus::InLibrary,
                search_override: None,
                local_path: Some(path),
                force_download: false,
                error: None,
                file_format: row.get("ext")?,
                file_bitrate: row.get("bitrate")?,
                file_bit_depth: row.get("bit_depth")?,
                file_sample_rate: row.get("sample_rate")?,
                file_size: row.get("size")?,
                file_duration_s: row.get("duration_s")?,
                soulseek_user: None,
                soulseek_path: None,
                imported_at: None,
                quality_grade: None,
                quality_search: None,
                quality_accepted: false,
                attempts: 0,
                next_attempt_at: None,
                created_at: since,
                updated_at: since,
            },
            sources: Vec::new(),
            tags: file.sound.sounds.iter().map(|s| s.name.clone()).collect(),
            file,
        });
    }
    Ok(out)
}

/// The kind of a track that isn't from any source: a file of the library that was
/// opened or put into a playlist. Lists of what's wanted leave these out.
pub const FILE_KIND: &str = "file";

/// The tracks behind row ids of `tracks` and `other_files`: a file that isn't a track
/// becomes one (so it can be in a playlist and have a page). Nothing is searched or
/// downloaded for it, and it goes on sticks however it sounds: it was picked by hand.
pub fn as_tracks(conn: &Connection, ids: &[i64]) -> Result<Vec<i64>> {
    let mut out = Vec::with_capacity(ids.len());
    for &id in ids {
        if id >= 0 {
            out.push(id);
            continue;
        }
        type Row = (String, String, String, String, Option<String>, Option<f64>);
        let file: Option<Row> = conn
            .query_row(
                "SELECT path, key, coalesce(artist, ''), coalesce(title, ''), mix, duration_s
                 FROM library_files WHERE id = ?1",
                [-id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
            )
            .optional()?;
        let Some((path, key, artist, title, mix, duration_s)) = file else {
            continue; // gone since the list was read
        };
        let known: Option<i64> = conn
            .query_row("SELECT id FROM tracks WHERE local_path = ?1", [&path], |r| r.get(0))
            .optional()?;
        if let Some(known) = known {
            out.push(known);
            continue;
        }
        // the same music can be there already: another file, or wanted from a source
        let taken = conn.prepare("SELECT 1 FROM tracks WHERE key = ?1")?.exists([&key])?;
        let key = if taken { format!("{key}|file {}", -id) } else { key };
        let t = crate::db::format_time(now());
        conn.execute(
            "INSERT INTO tracks (key, artist, title, mix, duration_s, kind, status, attempts, force_download,
                                 local_path, file_format, file_bitrate, file_bit_depth, file_sample_rate, file_size,
                                 file_duration_s, quality_accepted, created_at, updated_at)
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, 'in_library', 0, 0, path, ext, bitrate, bit_depth, sample_rate, size,
                    duration_s, 1, ?7, ?7 FROM library_files WHERE id = ?8",
            rusqlite::params![key, artist, title, mix, duration_s, FILE_KIND, t, -id],
        )?;
        out.push(conn.last_insert_rowid());
    }
    Ok(out)
}

/// How many tracks have each status, in the order of [`TrackStatus::ALL`] (files that
/// aren't from a source aren't counted).
pub fn status_counts(conn: &Connection) -> Result<Vec<(TrackStatus, i64)>> {
    let mut stmt = conn.prepare("SELECT status, count(*) FROM tracks WHERE kind != 'file' GROUP BY status")?;
    let counted: Vec<(String, i64)> = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(TrackStatus::ALL
        .iter()
        .map(|s| {
            (
                *s,
                counted
                    .iter()
                    .find(|(text, _)| text == s.as_str())
                    .map_or(0, |(_, n)| *n),
            )
        })
        .collect())
}

pub fn sources(conn: &Connection) -> Result<Vec<SourceRow>> {
    let mut stmt = conn.prepare(
        "SELECT s.*,
            (SELECT count(*) FROM source_items i WHERE i.source_id = s.id AND i.removed_at IS NULL) AS n_tracks,
            (SELECT count(*) FROM source_items i JOIN tracks t ON t.id = i.track_id
             WHERE i.source_id = s.id AND i.removed_at IS NULL AND t.status IN ('imported', 'in_library')) AS n_have
         FROM sources s ORDER BY s.id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(SourceRow {
            source: source_from_row(row)?,
            tracks: row.get("n_tracks")?,
            have: row.get("n_have")?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Sets a track's status by hand (e.g. ignore it, or search again).
pub fn set_status(conn: &Connection, track_id: i64, status: TrackStatus) -> Result<()> {
    conn.execute(
        "UPDATE tracks SET status = ?1, updated_at = ?2 WHERE id = ?3",
        (status.as_str(), crate::db::format_time(now()), track_id),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;

    fn seed(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO sources (id, kind, url, name, enabled, created_at)
                 VALUES (1, 'youtube', 'https://example.com/a', 'Warm-up picks', 1, '2026-12-01 10:00:00.000000'),
                        (2, 'soundcloud', 'https://example.com/b', NULL, 1, '2026-12-01 10:00:00.000000');
             INSERT INTO tracks (id, key, artist, title, mix, kind, status, attempts, created_at, updated_at, file_format, file_bit_depth, file_sample_rate)
                 VALUES (1, 'a|b|', 'Nova Drift', 'Glass Harbour', NULL, 'track', 'imported', 0, '2026-12-01 10:00:00.000000', '2026-12-01 10:00:00.000000', 'flac', 16, 44100),
                        (2, 'c|d|', 'Kettle & Pine', 'Low Orbit', 'Dub', 'track', 'not_found', 2, '2026-12-02 10:00:00.000000', '2026-12-02 10:00:00.000000', NULL, NULL, NULL);
             INSERT INTO source_items (source_id, track_id, external_id, added_at) VALUES
                 (1, 1, 'x1', '2026-12-01 10:00:00.000000'), (2, 1, 'y1', '2026-12-01 10:00:00.000000'),
                 (2, 2, 'y2', '2026-12-01 10:00:00.000000');",
        )
        .unwrap();
    }

    #[test]
    fn lists_tracks_with_their_sources() -> Result<()> {
        let conn = Database::memory()?;
        seed(&conn);
        let rows = tracks(&conn)?;
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].track.full_title(), "Low Orbit (Dub)"); // newest first
        assert_eq!(rows[1].sources, ["Warm-up picks", "https://example.com/b"]);
        assert_eq!(rows[1].track.quality(), "FLAC 16/44.1");
        Ok(())
    }

    #[test]
    fn counts_and_sources() -> Result<()> {
        let conn = Database::memory()?;
        seed(&conn);
        let counts = status_counts(&conn)?;
        assert_eq!(counts.iter().find(|(s, _)| *s == TrackStatus::Imported).unwrap().1, 1);
        assert_eq!(counts.len(), TrackStatus::ALL.len());
        let srcs = sources(&conn)?;
        assert_eq!((srcs[1].tracks, srcs[1].have), (2, 1));
        set_status(&conn, 2, TrackStatus::Ignored)?;
        assert_eq!(tracks(&conn)?[0].track.status, TrackStatus::Ignored);
        Ok(())
    }

    #[test]
    fn files_of_the_library_become_tracks_when_needed() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let conn = Database::memory()?;
        for (name, artist, title) in [
            ("a", "Nova Drift", "Glass Harbour"),
            ("b", "Nova Drift", "Glass Harbour"),
            ("c", "Orrin Vale", "Tidewater"),
        ] {
            let path = crate::testutil::flac(
                &dir.path().join(format!("{name}.flac")),
                &[("artist", artist), ("title", title)],
            );
            crate::library_index::add_file(&conn, &path)?;
        }
        let files = other_files(&conn, &tracks(&conn)?)?;
        assert_eq!(files.len(), 3);
        assert!(files.iter().all(|f| f.track.id < 0 && f.track.local_path.is_some()));
        let ids: Vec<i64> = files.iter().map(|f| f.track.id).collect();

        // two files of the same music, each its own track
        let made = as_tracks(&conn, &ids)?;
        assert_eq!(made.len(), 3);
        assert!(made.iter().all(|id| *id > 0));
        assert_eq!(as_tracks(&conn, &ids)?, made); // again: the same ones
        assert_eq!(as_tracks(&conn, &[made[1], -999])?, [made[1]]);
        let rows = tracks(&conn)?;
        assert_eq!(rows[0].track.status, TrackStatus::InLibrary);
        assert!(other_files(&conn, &rows)?.is_empty());
        // they aren't among the wanted ones
        assert!(status_counts(&conn)?.iter().all(|(_, n)| *n == 0));
        Ok(())
    }
}
