//! What the screens read beyond the track list, and the changes you make by hand:
//! a track's details, what's going on right now, and track and source actions.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use chrono::NaiveDateTime;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Map, Value};

use crate::config::{self, KeyNotation, Settings};
use crate::db::{format_time, now, parse_time};
use crate::models::{Track, TrackStatus};
use crate::sources::detect_kind;
use crate::store::{self, track_from_row};

fn time(row: &Row, column: &str) -> rusqlite::Result<Option<NaiveDateTime>> {
    Ok(row.get::<_, Option<String>>(column)?.as_deref().and_then(parse_time))
}

/// A JSON object stored as text; anything else reads as empty.
fn json_object(text: Option<String>) -> Map<String, Value> {
    match text.as_deref().map(serde_json::from_str::<Value>) {
        Some(Ok(Value::Object(map))) => map,
        _ => Map::new(),
    }
}

// ------------------------------------------------------------------ reading

/// A file found on Soulseek for a track, with its score.
#[derive(Debug, Clone)]
pub struct CandidateRow {
    pub id: i64,
    pub username: String,
    /// The peer's full path; see [`CandidateRow::file_name`] and [`CandidateRow::folder`].
    pub filename: String,
    pub size: i64,
    pub ext: String,
    pub bitrate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub sample_rate: Option<i64>,
    pub length_s: Option<f64>,
    pub peer_free_slot: bool,
    pub peer_queue: i64,
    /// Bytes per second.
    pub peer_speed: i64,
    pub score: f64,
    /// The parts of the score: title, artist, mix, length, format, peer, length_diff_s...
    pub detail: Map<String, Value>,
    pub reject_reason: Option<String>,
    pub failed: bool,
    pub fail_reason: Option<String>,
}

impl CandidateRow {
    /// "track.flac" from "Music\\Artist\\Album\\track.flac".
    pub fn file_name(&self) -> &str {
        self.filename.rsplit(['/', '\\']).next().unwrap_or(&self.filename)
    }

    /// The folder the file is in ("Album" above).
    pub fn folder(&self) -> &str {
        let mut parts = self.filename.rsplit(['/', '\\']);
        parts.next();
        parts.next().unwrap_or("")
    }

    /// "flac 24/96k", "mp3 320k".
    pub fn quality(&self) -> String {
        match (self.bitrate, self.bit_depth) {
            (Some(kbps), _) => format!("{} {kbps}k", self.ext),
            (None, Some(depth)) => {
                let khz = self.sample_rate.unwrap_or(0) as f64 / 1000.0;
                format!("{} {depth}/{}k", self.ext, trim_float(khz))
            }
            _ => self.ext.clone(),
        }
    }
}

/// 44.1 -> "44.1", 48.0 -> "48".
fn trim_float(x: f64) -> String {
    let text = format!("{x:.1}");
    text.strip_suffix(".0").map(String::from).unwrap_or(text)
}

#[derive(Debug, Clone)]
pub struct DownloadRow {
    pub started_at: Option<NaiveDateTime>,
    pub file_name: String,
    pub username: String,
    pub state: String,
    pub slskd_state: Option<String>,
    pub progress: f64,
    pub error: Option<String>,
}

/// Where a track was listed, and what that site says about it.
#[derive(Debug, Clone)]
pub struct ItemRow {
    pub source_name: String,
    pub source_kind: crate::models::SourceKind,
    pub url: Option<String>,
    pub raw_title: String,
    pub position: Option<i64>,
    pub added_at: Option<NaiveDateTime>,
    pub removed: bool,
    pub meta: Map<String, Value>,
}

/// What the library index knows about a file.
#[derive(Debug, Clone)]
pub struct LibraryFileRow {
    pub ext: Option<String>,
    pub duration_s: Option<f64>,
    pub bitrate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub sample_rate: Option<i64>,
    pub size: Option<i64>,
    pub tags: Map<String, Value>,
}

/// Everything the track page shows.
#[derive(Debug, Clone)]
pub struct TrackDetail {
    pub track: Track,
    /// Acceptable files, best first.
    pub good: Vec<CandidateRow>,
    /// Files whose download failed.
    pub failed: Vec<CandidateRow>,
    /// Files the matcher rejected, with the reason.
    pub misses: Vec<CandidateRow>,
    pub downloads: Vec<DownloadRow>,
    pub items: Vec<ItemRow>,
    /// The tags read from our copy (imported file, or the library index for one we had).
    pub file_tags: Map<String, Value>,
    pub library_file: Option<LibraryFileRow>,
    /// The spectrum check and analysis of our copy.
    pub analysis: Option<store::FileAnalysis>,
}

pub fn track_detail(conn: &Connection, track_id: i64) -> Result<Option<TrackDetail>> {
    let found = conn
        .query_row("SELECT * FROM tracks WHERE id = ?1", [track_id], |r| {
            Ok((track_from_row(r)?, r.get::<_, Option<String>>("file_tags")?))
        })
        .optional()?;
    let Some((track, file_tags)) = found else {
        return Ok(None);
    };

    let candidates: Vec<CandidateRow> = conn
        .prepare("SELECT * FROM candidates WHERE track_id = ?1 ORDER BY score DESC, id")?
        .query_map([track_id], |r| {
            Ok(CandidateRow {
                id: r.get("id")?,
                username: r.get("username")?,
                filename: r.get("filename")?,
                size: r.get("size")?,
                ext: r.get("ext")?,
                bitrate: r.get("bitrate")?,
                bit_depth: r.get("bit_depth")?,
                sample_rate: r.get("sample_rate")?,
                length_s: r.get("length_s")?,
                peer_free_slot: r.get::<_, Option<bool>>("peer_free_slot")?.unwrap_or(false),
                peer_queue: r.get::<_, Option<i64>>("peer_queue")?.unwrap_or(0),
                peer_speed: r.get::<_, Option<i64>>("peer_speed")?.unwrap_or(0),
                score: r.get("score")?,
                detail: json_object(r.get("score_detail")?),
                reject_reason: r.get("reject_reason")?,
                failed: r.get::<_, Option<bool>>("failed")?.unwrap_or(false),
                fail_reason: r.get("fail_reason")?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let (mut good, mut failed, mut misses) = (Vec::new(), Vec::new(), Vec::new());
    for c in candidates {
        if c.failed {
            failed.push(c);
        } else if c.reject_reason.is_some() {
            misses.push(c);
        } else {
            good.push(c);
        }
    }

    let downloads = conn
        .prepare(
            "SELECT d.*, c.filename, c.username FROM downloads d JOIN candidates c ON c.id = d.candidate_id
             WHERE d.track_id = ?1 ORDER BY d.started_at DESC",
        )?
        .query_map([track_id], |r| {
            let filename: String = r.get("filename")?;
            Ok(DownloadRow {
                started_at: time(r, "started_at")?,
                file_name: filename.rsplit(['/', '\\']).next().unwrap_or("").to_string(),
                username: r.get("username")?,
                state: r.get("state")?,
                slskd_state: r.get("slskd_state")?,
                progress: r.get::<_, Option<f64>>("progress")?.unwrap_or(0.0),
                error: r.get("error")?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let items = conn
        .prepare(
            "SELECT i.*, coalesce(nullif(s.name, ''), s.url) AS source_name, s.kind AS source_kind
             FROM source_items i JOIN sources s ON s.id = i.source_id WHERE i.track_id = ?1 ORDER BY i.id",
        )?
        .query_map([track_id], |r| {
            let kind: String = r.get("source_kind")?;
            Ok(ItemRow {
                source_name: r.get("source_name")?,
                source_kind: crate::models::SourceKind::parse(&kind).unwrap_or(crate::models::SourceKind::Youtube),
                url: r.get("source_url")?,
                raw_title: r.get::<_, Option<String>>("raw_title")?.unwrap_or_default(),
                position: r.get("position")?,
                added_at: time(r, "added_at")?,
                removed: r.get::<_, Option<String>>("removed_at")?.is_some(),
                meta: json_object(r.get("meta")?),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;

    let library_file = match &track.local_path {
        None => None,
        Some(path) => conn
            .query_row(
                "SELECT ext, duration_s, bitrate, bit_depth, sample_rate, size, tags FROM library_files WHERE path = ?1",
                [path],
                |r| {
                    Ok(LibraryFileRow {
                        ext: r.get(0)?,
                        duration_s: r.get(1)?,
                        bitrate: r.get(2)?,
                        bit_depth: r.get(3)?,
                        sample_rate: r.get(4)?,
                        size: r.get(5)?,
                        tags: json_object(r.get(6)?),
                    })
                },
            )
            .optional()?,
    };
    let mut file_tags = json_object(file_tags);
    if file_tags.is_empty()
        && let Some(lf) = &library_file
    {
        file_tags = lf.tags.clone();
    }
    let analysis = match &track.local_path {
        Some(path) => store::file_analysis(conn, path)?,
        None => None,
    };
    Ok(Some(TrackDetail {
        analysis,
        track,
        good,
        failed,
        misses,
        downloads,
        items,
        file_tags,
        library_file,
    }))
}

/// A download that's queued or running, for the "Now" panel.
#[derive(Debug, Clone)]
pub struct ActiveDownload {
    pub track_id: i64,
    pub label: String,
    pub slskd_state: Option<String>,
    pub ext: String,
    pub username: String,
    /// 0-100.
    pub progress: f64,
}

/// What's happening right now: tracks being searched and downloads in flight.
#[derive(Debug, Clone, Default)]
pub struct Now {
    pub searching: Vec<(i64, String)>,
    pub downloads: Vec<ActiveDownload>,
}

fn label(artist: &str, title: &str, mix: Option<&str>) -> String {
    match mix {
        Some(mix) if !mix.is_empty() => format!("{artist} – {title} ({mix})"),
        _ => format!("{artist} – {title}"),
    }
}

pub fn now_playing(conn: &Connection) -> Result<Now> {
    let searching = conn
        .prepare("SELECT id, artist, title, mix FROM tracks WHERE status = 'searching' ORDER BY updated_at")?
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                label(
                    &r.get::<_, String>(1)?,
                    &r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?.as_deref(),
                ),
            ))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let downloads = conn
        .prepare(
            "SELECT t.id, t.artist, t.title, t.mix, d.slskd_state, c.ext, c.username, d.progress
             FROM downloads d JOIN candidates c ON c.id = d.candidate_id JOIN tracks t ON t.id = d.track_id
             WHERE d.state IN ('queued', 'in_progress') ORDER BY d.started_at",
        )?
        .query_map([], |r| {
            Ok(ActiveDownload {
                track_id: r.get(0)?,
                label: label(
                    &r.get::<_, String>(1)?,
                    &r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?.as_deref(),
                ),
                slskd_state: r.get(4)?,
                ext: r.get(5)?,
                username: r.get(6)?,
                progress: r.get::<_, Option<f64>>(7)?.unwrap_or(0.0),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Now { searching, downloads })
}

/// How many files the library index holds, and how many of each type (most first).
pub fn library_stats(conn: &Connection) -> Result<(i64, Vec<(String, i64)>)> {
    let by_ext: Vec<(String, i64)> = conn
        .prepare("SELECT coalesce(ext, '?'), count(*) AS n FROM library_files GROUP BY ext ORDER BY n DESC, ext")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    Ok((by_ext.iter().map(|(_, n)| n).sum(), by_ext))
}

// ------------------------------------------------------------ track actions

/// Gives up the track's running download, before something else is done with the
/// track. The file counts as failed, so the next search picks another one. The
/// worker tells slskd (`Pipeline::poll_downloads`): `finished_at` is empty till then.
fn stop_downloads(conn: &Connection, track_id: i64) -> Result<()> {
    const RUNNING: &str = "track_id = ?1 AND state IN ('queued', 'in_progress')";
    let tx = conn.unchecked_transaction()?;
    tx.execute(
        &format!(
            "UPDATE candidates SET failed = 1, fail_reason = 'you stopped this download'
             WHERE id IN (SELECT candidate_id FROM downloads WHERE {RUNNING})"
        ),
        [track_id],
    )?;
    tx.execute(
        &format!(
            "UPDATE downloads SET state = 'cancelled', finished_at = NULL, error = 'stopped by you' WHERE {RUNNING}"
        ),
        [track_id],
    )?;
    tx.commit()?;
    Ok(())
}

/// Search and download it even though a copy is already in the library.
pub fn download_anyway(conn: &Connection, track_id: i64) -> Result<()> {
    stop_downloads(conn, track_id)?;
    conn.execute(
        "UPDATE tracks SET force_download = 1, status = 'new', next_attempt_at = NULL, error = NULL, attempts = 0,
             local_path = NULL, quality_grade = NULL, quality_search = NULL, updated_at = ?1 WHERE id = ?2",
        params![format_time(now()), track_id],
    )?;
    Ok(())
}

/// Looks again for better versions of these tracks: a fresh search first, then
/// the new files one by one. Returns how many tracks will be searched.
pub fn look_for_better(conn: &Connection, track_ids: &[i64]) -> Result<usize> {
    let mut n = 0;
    for id in track_ids {
        n += conn.execute(
            "UPDATE tracks SET quality_search = 'recheck', updated_at = ?1
             WHERE id = ?2 AND local_path IS NOT NULL",
            params![format_time(now()), id],
        )?;
    }
    Ok(n)
}

/// Tracks whose file sounds bad, with no better version found (accepted or not).
pub fn flagged_tracks(conn: &Connection) -> Result<Vec<i64>> {
    Ok(conn
        .prepare(&format!(
            "SELECT id FROM tracks WHERE {} ORDER BY artist, title",
            store::FLAGGED
        ))?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// "Put it on sticks anyway" for a flagged track (the flag stays), or take that back.
pub fn accept_quality(conn: &Connection, track_id: i64, accepted: bool) -> Result<()> {
    conn.execute(
        "UPDATE tracks SET quality_accepted = ?1, updated_at = ?2 WHERE id = ?3",
        params![accepted, format_time(now()), track_id],
    )?;
    Ok(())
}

pub fn ignore(conn: &Connection, track_id: i64) -> Result<()> {
    stop_downloads(conn, track_id)?;
    crate::store::set_status(conn, track_id, TrackStatus::Ignored)
}

/// Search again now, ahead of the queue. `query`: `None` keeps the search words as
/// they are, `Some("")` goes back to the automatic ones, other text replaces them.
/// A download that's running is given up for it.
pub fn search_again(conn: &Connection, track_id: i64, query: Option<&str>) -> Result<()> {
    stop_downloads(conn, track_id)?;
    conn.execute(
        "UPDATE tracks SET status = 'new', next_attempt_at = NULL, error = NULL, attempts = 0, updated_at = ?1
         WHERE id = ?2",
        params![format_time(now()), track_id],
    )?;
    if let Some(query) = query {
        let query = Some(query.trim()).filter(|q| !q.is_empty());
        conn.execute(
            "UPDATE tracks SET search_override = ?1 WHERE id = ?2",
            params![query, track_id],
        )?;
    }
    Ok(())
}

/// Fixes a badly parsed title; the track is searched again.
pub fn edit_track(conn: &Connection, track_id: i64, artist: &str, title: &str, mix: &str) -> Result<()> {
    let (artist, title) = (artist.trim(), title.trim());
    if artist.is_empty() || title.is_empty() {
        bail!("the artist and the title can't be empty");
    }
    let mix = Some(mix.trim()).filter(|m| !m.is_empty());
    stop_downloads(conn, track_id)?; // it was found under the wrong name
    conn.execute(
        "UPDATE tracks SET artist = ?1, title = ?2, mix = ?3, status = 'new', next_attempt_at = NULL, error = NULL,
             kind = 'track', updated_at = ?4 WHERE id = ?5",
        params![artist, title, mix, format_time(now()), track_id],
    )?;
    Ok(())
}

// ----------------------------------------------------------- source actions

/// Adds a list to follow; returns its id (the existing one if it's already there).
pub fn add_source(conn: &Connection, url: &str) -> Result<i64> {
    let url = url.trim();
    let kind = detect_kind(url)?;
    if let Some(id) = conn
        .query_row("SELECT id FROM sources WHERE url = ?1", [url], |r| r.get(0))
        .optional()?
    {
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO sources (kind, url, enabled, created_at) VALUES (?1, ?2, 1, ?3)",
        params![kind.as_str(), url, format_time(now())],
    )?;
    Ok(conn.last_insert_rowid())
}

/// Pauses or resumes syncing one source.
pub fn toggle_source(conn: &Connection, source_id: i64) -> Result<()> {
    conn.execute("UPDATE sources SET enabled = NOT enabled WHERE id = ?1", [source_id])?;
    Ok(())
}

/// Where this source's downloads go: a subfolder of the library, an absolute path,
/// or "" for the library itself.
pub fn set_source_folder(conn: &Connection, source_id: i64, folder: &str) -> Result<()> {
    let folder = Some(folder.trim()).filter(|f| !f.is_empty());
    conn.execute(
        "UPDATE sources SET folder = ?1 WHERE id = ?2",
        params![folder, source_id],
    )?;
    Ok(())
}

/// Removes a source and its list; its tracks stay.
pub fn delete_source(conn: &Connection, source_id: i64) -> Result<()> {
    conn.execute("DELETE FROM source_items WHERE source_id = ?1", [source_id])?;
    conn.execute("DELETE FROM sources WHERE id = ?1", [source_id])?;
    Ok(())
}

// ----------------------------------------------------------------- settings

/// Lossless formats offered on the settings page.
pub const FORMAT_CHOICES: &[&str] = &["flac", "aiff", "wav", "alac", "ape", "wv"];

/// The settings page's fields.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsForm {
    pub library_dir: String,
    /// One folder per line.
    pub scan_dirs: String,
    /// The folders shared on Soulseek, one per line.
    pub shared_dirs: String,
    pub lossless_formats: Vec<String>,
    pub skip_existing: bool,
    pub write_playlists: bool,
    pub accept_mp3_320: bool,
    pub accept_mp3_v0: bool,
    pub auto_threshold: f64,
    pub review_threshold: f64,
    pub bandcamp_browser: String,
    pub check_downloads: bool,
    pub look_for_better: bool,
    pub prefer_real_lossless: bool,
    pub analysis_enabled: bool,
    pub bpm_min: f64,
    pub bpm_max: f64,
    pub key_notation: KeyNotation,
    pub write_analysis: bool,
    pub online: bool,
    pub overwrite_tags: bool,
    pub embed_source_art: bool,
    pub sound_enabled: bool,
    pub sound_write_genre: bool,
    pub check_updates: bool,
    pub discogs_token: String,
}

impl SettingsForm {
    pub fn from_settings(s: &Settings) -> SettingsForm {
        SettingsForm {
            library_dir: s.library_dir.display().to_string(),
            scan_dirs: s
                .library
                .scan_dirs
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join("\n"),
            shared_dirs: s
                .shared_dirs()
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join("\n"),
            lossless_formats: s.matching.lossless_formats.clone(),
            skip_existing: s.library.skip_existing,
            write_playlists: s.library.write_playlists,
            accept_mp3_320: s.matching.accept_mp3_320,
            accept_mp3_v0: s.matching.accept_mp3_v0,
            auto_threshold: s.matching.auto_threshold,
            review_threshold: s.matching.review_threshold,
            bandcamp_browser: s.bandcamp.cookies_from_browser.clone().unwrap_or_default(),
            check_downloads: s.quality.check_downloads,
            look_for_better: s.quality.look_for_better,
            prefer_real_lossless: s.quality.prefer_real_lossless,
            analysis_enabled: s.analysis.enabled,
            bpm_min: s.analysis.bpm_min,
            bpm_max: s.analysis.bpm_max,
            key_notation: s.analysis.key_notation,
            write_analysis: s.tagging.write_analysis,
            online: s.tagging.online,
            overwrite_tags: s.tagging.overwrite,
            embed_source_art: s.tagging.embed_source_art,
            sound_enabled: s.sound.enabled,
            sound_write_genre: s.sound.write_genre,
            check_updates: s.updates.check,
            discogs_token: s.tagging.discogs_token.clone(),
        }
    }
}

/// What saving changed, so the caller can restart slskd or rescan.
#[derive(Debug, PartialEq, Eq)]
pub struct Saved {
    pub library_moved: bool,
    /// Other folders are shared now: slskd needs a restart.
    pub shares_changed: bool,
}

/// Checks the form and stores it (over `config.toml`). Creates the library folder.
pub fn save_settings(conn: &Connection, before: &Settings, form: &SettingsForm) -> Result<Saved> {
    let library_text = form.library_dir.trim();
    if library_text.is_empty() {
        bail!("the download folder can't be empty");
    }
    let library = crate::library::expand_home(library_text);
    if library.exists() && !library.is_dir() {
        bail!("{} is a file, not a folder", library.display());
    }
    let formats: Vec<String> = form
        .lossless_formats
        .iter()
        .filter(|f| FORMAT_CHOICES.contains(&f.as_str()))
        .cloned()
        .collect();
    if formats.is_empty() && !form.accept_mp3_320 && !form.accept_mp3_v0 {
        bail!("accept at least one format");
    }
    if !(0.0 < form.review_threshold && form.review_threshold <= form.auto_threshold && form.auto_threshold <= 100.0) {
        bail!("the scores must be 0 < review ≤ auto ≤ 100");
    }
    let scan_dirs: Vec<String> = form
        .scan_dirs
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| crate::library::expand_home(l).display().to_string())
        .collect();
    std::fs::create_dir_all(&library)?;
    // shared folders: just the library (old or new) is stored as "none chosen",
    // so the sharing follows the library when it moves
    let mut shared: Vec<PathBuf> = Vec::new();
    for line in form.shared_dirs.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let dir = crate::library::expand_home(line);
        if !shared.contains(&dir) {
            shared.push(dir);
        }
    }
    let untouched = before.soulseek.shared_dirs.is_empty() && shared == before.shared_dirs();
    if untouched || shared == [library.clone()] {
        shared.clear();
    }
    if let Some(missing) = shared.iter().find(|d| !d.is_dir()) {
        bail!("the shared folder {} doesn't exist", missing.display());
    }
    let browser = Some(form.bandcamp_browser.trim()).filter(|b| !b.is_empty());
    if !(40.0 <= form.bpm_min && form.bpm_min * 1.9 <= form.bpm_max && form.bpm_max <= 300.0) {
        bail!("the BPM range must span almost a doubling (e.g. 85 to 175), within 40-300");
    }
    let values: [(&str, Value); 26] = [
        (
            "soulseek.shared_dirs",
            shared
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .into(),
        ),
        ("library_dir", library.display().to_string().into()),
        ("library.scan_dirs", scan_dirs.into()),
        ("library.skip_existing", form.skip_existing.into()),
        ("library.write_playlists", form.write_playlists.into()),
        ("match.lossless_formats", formats.into()),
        ("match.accept_mp3_320", form.accept_mp3_320.into()),
        ("match.accept_mp3_v0", form.accept_mp3_v0.into()),
        ("match.auto_threshold", form.auto_threshold.into()),
        ("match.review_threshold", form.review_threshold.into()),
        ("bandcamp.cookies_from_browser", browser.into()),
        ("quality.check_downloads", form.check_downloads.into()),
        ("quality.look_for_better", form.look_for_better.into()),
        ("quality.prefer_real_lossless", form.prefer_real_lossless.into()),
        ("analysis.enabled", form.analysis_enabled.into()),
        ("analysis.bpm_min", form.bpm_min.into()),
        ("analysis.bpm_max", form.bpm_max.into()),
        ("analysis.key_notation", serde_json::to_value(form.key_notation)?),
        ("tagging.write_analysis", form.write_analysis.into()),
        ("tagging.online", form.online.into()),
        ("tagging.overwrite", form.overwrite_tags.into()),
        ("tagging.embed_source_art", form.embed_source_art.into()),
        ("sound.enabled", form.sound_enabled.into()),
        ("sound.write_genre", form.sound_write_genre.into()),
        ("updates.check", form.check_updates.into()),
        ("tagging.discogs_token", form.discogs_token.trim().into()),
    ];
    for (key, value) in values {
        config::save(conn, key, value)?;
    }
    let after = config::Settings {
        library_dir: library.clone(),
        soulseek: config::SoulseekSettings {
            shared_dirs: shared,
            ..before.soulseek.clone()
        },
        ..before.clone()
    };
    Ok(Saved {
        library_moved: library != before.library_dir,
        shares_changed: after.shared_dirs() != before.shared_dirs(),
    })
}

/// The first-run form: the Soulseek account and, optionally, the download folder.
/// An empty password keeps the saved one.
pub fn save_setup(conn: &Connection, before: &Settings, username: &str, password: &str, library: &str) -> Result<()> {
    let username = username.trim();
    let password = if password.is_empty() {
        before.soulseek.password.as_str()
    } else {
        password
    };
    if username.is_empty() || password.is_empty() {
        bail!("enter a username and a password");
    }
    let library = library.trim();
    if !library.is_empty() {
        let dir = crate::library::expand_home(library);
        if dir.exists() && !dir.is_dir() {
            bail!("{} is a file, not a folder", dir.display());
        }
        std::fs::create_dir_all(&dir)?;
        config::save(conn, "library_dir", dir.display().to_string().into())?;
    }
    config::save(conn, "soulseek.username", username.into())?;
    config::save(conn, "soulseek.password", password.into())?;
    Ok(())
}

/// The folder the setup page suggests: the configured one, unless it's still the
/// built-in default, then a folder in the user's Music.
pub fn suggested_library(s: &Settings) -> String {
    if s.library_dir == Path::new("data/library")
        && let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))
    {
        return Path::new(&home).join("Music").join("unz-unz").display().to_string();
    }
    s.library_dir.display().to_string()
}

/// Tag names and values sorted, for showing (`BTreeMap` keeps keys in order).
pub fn sorted(map: &Map<String, Value>) -> BTreeMap<&str, String> {
    map.iter()
        .map(|(k, v)| {
            let text = match v {
                Value::String(s) => s.clone(),
                Value::Array(items) => items
                    .iter()
                    .map(|i| i.as_str().map_or_else(|| i.to_string(), String::from))
                    .collect::<Vec<_>>()
                    .join(", "),
                other => other.to_string(),
            };
            (k.as_str(), text)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::testutil::rows;

    fn status(conn: &Connection, id: i64) -> String {
        conn.query_row("SELECT status FROM tracks WHERE id = ?1", [id], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn track_actions() {
        let conn = Database::memory().unwrap();
        let t = rows::track(&conn, "Artist", "Song", None, Some(300.0));
        conn.execute(
            "UPDATE tracks SET status = 'in_library', local_path = '/x.flac', attempts = 3 WHERE id = ?1",
            [t],
        )
        .unwrap();

        download_anyway(&conn, t).unwrap();
        let (force, path, attempts): (bool, Option<String>, i64) = conn
            .query_row(
                "SELECT force_download, local_path, attempts FROM tracks WHERE id = ?1",
                [t],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert!(force && path.is_none() && attempts == 0);
        assert_eq!(status(&conn, t), "new");

        ignore(&conn, t).unwrap();
        assert_eq!(status(&conn, t), "ignored");

        search_again(&conn, t, Some("  artist song remix ")).unwrap();
        assert_eq!(status(&conn, t), "new");
        let words = |conn: &Connection| -> Option<String> {
            conn.query_row("SELECT search_override FROM tracks WHERE id = ?1", [t], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(words(&conn).as_deref(), Some("artist song remix"));
        search_again(&conn, t, None).unwrap(); // keeps the words
        assert_eq!(words(&conn).as_deref(), Some("artist song remix"));
        search_again(&conn, t, Some("")).unwrap(); // back to automatic
        assert_eq!(words(&conn), None);

        assert!(edit_track(&conn, t, " ", "x", "").is_err());
        edit_track(&conn, t, "New Artist ", "New Song", " Club Mix ").unwrap();
        let (artist, mix): (String, Option<String>) = conn
            .query_row("SELECT artist, mix FROM tracks WHERE id = ?1", [t], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((artist.as_str(), mix.as_deref()), ("New Artist", Some("Club Mix")));
    }

    #[test]
    fn detail_splits_candidates_and_reads_items() {
        let conn = Database::memory().unwrap();
        let t = rows::track(&conn, "Artist", "Song", None, Some(300.0));
        let src = rows::source(&conn, "Warmups");
        rows::item(&conn, src, t, Some(4));
        conn.execute("UPDATE source_items SET meta = '{\"genre\": \"house\"}'", [])
            .unwrap();
        let add =
            |name: &str, score: f64, reject: Option<&str>, failed: bool| {
                conn.execute(
                "INSERT INTO candidates (track_id, query, username, filename, size, ext, bitrate, score, score_detail,
                                         reject_reason, failed, created_at)
                 VALUES (?1, 'q', 'peer', ?2, 1000, 'mp3', 320, ?3, '{\"title\": 100}', ?4, ?5, ?6)",
                params![t, format!("Music\\Album\\{name}"), score, reject, failed, format_time(now())],
            )
            .unwrap();
            };
        add("b.mp3", 70.0, None, false);
        add("a.mp3", 90.0, None, false);
        add("c.mp3", 40.0, Some("wrong mix"), false);
        add("d.mp3", 88.0, None, true);

        let d = track_detail(&conn, t).unwrap().unwrap();
        assert_eq!(
            d.good.iter().map(|c| c.file_name()).collect::<Vec<_>>(),
            ["a.mp3", "b.mp3"]
        );
        assert_eq!(
            (d.good[0].folder(), d.good[0].quality().as_str()),
            ("Album", "mp3 320k")
        );
        assert_eq!(d.good[0].detail["title"], 100);
        assert_eq!((d.failed.len(), d.misses.len()), (1, 1));
        assert_eq!(d.items[0].source_name, "Warmups");
        assert_eq!(
            (d.items[0].position, d.items[0].meta["genre"].as_str()),
            (Some(4), Some("house"))
        );
        assert!(track_detail(&conn, 999).unwrap().is_none());
    }

    #[test]
    fn sources_add_toggle_folder_delete() {
        let conn = Database::memory().unwrap();
        assert!(add_source(&conn, "https://example.com/list").is_err());
        let id = add_source(&conn, " https://soundcloud.com/someone/likes ").unwrap();
        assert_eq!(add_source(&conn, "https://soundcloud.com/someone/likes").unwrap(), id); // no duplicate
        toggle_source(&conn, id).unwrap();
        set_source_folder(&conn, id, " Warmups ").unwrap();
        let (enabled, folder): (bool, Option<String>) = conn
            .query_row("SELECT enabled, folder FROM sources WHERE id = ?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!((enabled, folder.as_deref()), (false, Some("Warmups")));

        let t = rows::track(&conn, "A", "B", None, None);
        rows::item(&conn, id, t, Some(0));
        delete_source(&conn, id).unwrap();
        let left: (i64, i64) = conn
            .query_row(
                "SELECT (SELECT count(*) FROM sources), (SELECT count(*) FROM tracks)",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(left, (0, 1)); // the track stays
    }

    #[test]
    fn settings_are_checked_then_saved() {
        let dir = tempfile::tempdir().unwrap();
        let conn = Database::memory().unwrap();
        let before = Settings::default();
        let mut form = SettingsForm::from_settings(&before);
        form.library_dir = dir.path().join("lib").display().to_string();
        form.scan_dirs = " /a \n\n/b".into();

        let bad = |change: &dyn Fn(&mut SettingsForm)| {
            let mut f = form.clone();
            change(&mut f);
            save_settings(&conn, &before, &f).unwrap_err().to_string()
        };
        assert!(bad(&|f| f.library_dir = " ".into()).contains("empty"));
        assert!(bad(&|f| f.review_threshold = 95.0).contains("review"));
        assert!(
            bad(&|f| {
                f.lossless_formats.clear();
                f.accept_mp3_320 = false;
                f.accept_mp3_v0 = false;
            })
            .contains("format")
        );

        assert!(bad(&|f| f.shared_dirs = "/no/such/folder".into()).contains("doesn't exist"));

        // the library moves, the shared box untouched: sharing follows the library
        assert_eq!(
            save_settings(&conn, &before, &form).unwrap(),
            Saved {
                library_moved: true,
                shares_changed: true
            }
        );
        assert!(dir.path().join("lib").is_dir());
        let after = before.with_overrides(&conn).unwrap();
        assert_eq!(after.library.scan_dirs, [Path::new("/a"), Path::new("/b")]);
        assert_eq!(after.shared_dirs(), [dir.path().join("lib")]);

        // another folder too
        let mut more = SettingsForm::from_settings(&after);
        more.shared_dirs.push_str(&format!("\n{}\n", dir.path().display()));
        assert!(save_settings(&conn, &after, &more).unwrap().shares_changed);
        let after = after.with_overrides(&conn).unwrap();
        assert_eq!(after.shared_dirs(), [dir.path().join("lib"), dir.path().to_path_buf()]);
        assert!(
            !save_settings(&conn, &after, &SettingsForm::from_settings(&after))
                .unwrap()
                .shares_changed
        );
        assert_eq!(SettingsForm::from_settings(&after).library_dir, form.library_dir);

        assert!(save_setup(&conn, &after, "me", "", "").is_err()); // no password saved yet
        save_setup(&conn, &after, " me ", "secret", "").unwrap();
        let after = after.with_overrides(&conn).unwrap();
        assert_eq!(
            (after.soulseek.username.as_str(), after.soulseek.password.as_str()),
            ("me", "secret")
        );
        save_setup(&conn, &after, "me2", "", "").unwrap(); // empty keeps the password
        assert_eq!(after.with_overrides(&conn).unwrap().soulseek.password, "secret");
    }
}
