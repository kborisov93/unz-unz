//! What a DJ wants to know about a track before playing it: tempo and beat grid,
//! key, energy, a waveform, and where to put cue points. Everything runs on one
//! decode of the file, at about 22 kHz (half of CD quality, plenty for rhythm
//! and pitch, and twice as fast).
//!
//! The worker analyzes library files in the background, on a few threads at once
//! (see `worker.rs`); results go into the `file_analysis` table next to the
//! spectrum check (`quality.rs`). A file being worked on is *claimed* (`claim`),
//! so two threads never take the same one.

mod beat_model;
pub mod beats;
pub mod cues;
pub mod energy;
pub mod grid;
pub mod key;
pub mod tempo;
pub mod waveform;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context as _, Result};
use rusqlite::{Connection, params};

use crate::config::{AnalysisSettings, Settings};
use crate::db::{format_time, now};
use crate::decode::{Mono, decode_mono, downsample};
use crate::library_index::{self, mtime, read_audio};
use crate::quality;
use cues::Cue;
use grid::BeatGrid;
use key::Key;
use waveform::Waveform;

/// Bumped when the analysis changes enough that old results should be redone.
///
/// 2: the beat grid is found by a neural network and the attacks of the drums, and
/// can bend.
/// 3: keeps the drum hits per second, and rates the energy anew.
pub const VERSION: i64 = 3;

#[derive(Debug, Clone)]
pub struct Analysis {
    pub duration_s: f64,
    /// `None` for beatless audio (ambient, speech).
    pub grid: Option<BeatGrid>,
    pub key: Option<Key>,
    pub energy: u8,
    pub loudness_db: f64,
    pub hits_per_second: f64,
    pub waveform: Waveform,
    pub cues: Vec<Cue>,
}

impl Analysis {
    pub fn bpm(&self) -> Option<f64> {
        self.grid.as_ref().map(|g| g.bpm)
    }
}

/// Analyzes decoded audio (any sample rate).
pub fn analyze(audio: &Mono, settings: &AnalysisSettings) -> Analysis {
    let factor = ((audio.rate as f64 / 22_050.0).round() as usize).max(1);
    let audio = downsample(audio, factor);
    let hits_per_second = energy::hits_per_second(&tempo::onsets(&audio));
    let grid = beats::find(&audio, settings.bpm_min, settings.bpm_max);
    let key = key::detect(&key::chroma(&audio)).map(|(k, _)| k);
    let loudness_db = energy::loudness_db(&audio);
    let waveform = waveform::compute(&audio);
    let energy = energy::rating(loudness_db, hits_per_second, grid.as_ref().map(|g| g.bpm));
    let cues = grid.as_ref().map(|g| cues::place(&audio, g)).unwrap_or_default();
    Analysis {
        duration_s: audio.duration_s(),
        grid,
        key,
        energy,
        loudness_db,
        hits_per_second,
        waveform,
        cues,
    }
}

/// Stores the analysis of a library file, keeping its spectrum check. If the sound
/// model has heard the file before, its better energy rating goes into `a`.
pub fn store(conn: &Connection, path: &Path, a: &mut Analysis) -> Result<()> {
    let path = dunce::canonicalize(path)?;
    let meta = std::fs::metadata(&path)?;
    conn.execute(
        "INSERT INTO file_analysis (path, size, mtime, version, analyzed_at, error, duration_s, bpm, grid_offset_s,
             key, energy, loudness, waveform, cues, grid_bends, hits)
         VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)
         ON CONFLICT(path) DO UPDATE SET
             quality = CASE WHEN size = excluded.size AND mtime = excluded.mtime THEN quality ELSE NULL END,
             size = excluded.size, mtime = excluded.mtime, version = excluded.version,
             analyzed_at = excluded.analyzed_at, error = NULL, duration_s = excluded.duration_s,
             bpm = excluded.bpm, grid_offset_s = excluded.grid_offset_s, key = excluded.key,
             energy = excluded.energy, loudness = excluded.loudness, waveform = excluded.waveform,
             cues = excluded.cues, grid_bends = excluded.grid_bends, hits = excluded.hits",
        params![
            path.to_string_lossy(),
            meta.len() as i64,
            mtime(&meta),
            VERSION,
            format_time(now()),
            a.duration_s,
            a.bpm(),
            a.grid.as_ref().map(|g| g.downbeat_s),
            a.key.map(|k| k.camelot()),
            a.energy,
            a.loudness_db,
            a.waveform.to_bytes(),
            serde_json::to_string(&a.cues)?,
            a.grid.as_ref().and_then(BeatGrid::bends_json),
            a.hits_per_second,
        ],
    )?;
    if let Some(energy) = crate::sound::rate_energy(conn, &path)? {
        a.energy = energy;
    }
    Ok(())
}

/// Marks a file the analysis failed on (or crashed on), so it isn't tried again
/// until it changes.
pub fn mark_failed(conn: &Connection, path: &Path, error: &str) -> Result<()> {
    store_error(conn, path, error)
}

/// Records that a file couldn't be read, so it isn't tried again until it changes.
fn store_error(conn: &Connection, path: &Path, error: &str) -> Result<()> {
    let path = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let meta = std::fs::metadata(&path);
    conn.execute(
        "INSERT INTO file_analysis (path, size, mtime, version, analyzed_at, quality, quality_note, error)
         VALUES (?1, ?2, ?3, ?4, ?5, 'error', ?6, ?6)
         ON CONFLICT(path) DO UPDATE SET size = excluded.size, mtime = excluded.mtime, version = excluded.version,
             analyzed_at = excluded.analyzed_at, quality = 'error', quality_note = excluded.quality_note,
             error = excluded.error",
        params![
            path.to_string_lossy(),
            meta.as_ref().map_or(0, |m| m.len() as i64),
            meta.as_ref().map_or(0.0, mtime),
            VERSION,
            format_time(now()),
            error,
        ],
    )?;
    Ok(())
}

/// What processing one file did.
#[derive(Debug, Default)]
pub struct Processed {
    pub quality: Option<quality::Report>,
    pub analysis: Option<Analysis>,
}

/// Decodes a file once, and runs the spectrum check and/or the analysis on it,
/// as `settings` ask. Results are stored; a file that can't be read is stored as
/// an error.
pub fn process(conn: &Connection, path: &Path, settings: &Settings) -> Result<Processed> {
    // Changed since the library scan (tagged in another program)? The index must
    // know, or the result would never match it and the file be next again at once.
    library_index::update_changed(conn, path)?;
    let audio = match decode_mono(path, None) {
        Ok(a) => a,
        Err(e) => {
            store_error(conn, path, &format!("{e:#}"))?;
            return Ok(Processed::default());
        }
    };
    let mut done = Processed::default();
    if settings.analysis.enabled {
        let mut a = analyze(&audio, &settings.analysis);
        store(conn, path, &mut a)?;
        done.analysis = Some(a);
    }
    if settings.quality.check_downloads {
        let info = read_audio(path);
        let codec = info.as_ref().map_or_else(
            || {
                path.extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or_default()
                    .to_lowercase()
            },
            |i| i.codec.clone(),
        );
        let report = quality::judge(&audio, &codec, info.and_then(|i| i.bitrate));
        quality::store(conn, path, &report)?;
        let picture = quality::spectrogram_path(&settings.data_dir(), path);
        if let Err(e) = quality::save_spectrogram(&audio, &picture) {
            log::debug!("spectrogram of {}: {e:#}", path.display());
        }
        done.quality = Some(report);
    }
    Ok(done)
}

/// Analyzes audio that is already decoded (right after a download), stores the
/// result and writes it into the file's tags.
pub fn analyze_decoded(conn: &Connection, settings: &Settings, path: &Path, audio: &Mono) -> Result<Option<Analysis>> {
    if !settings.analysis.enabled {
        return Ok(None);
    }
    let mut a = analyze(audio, &settings.analysis);
    store(conn, path, &mut a)?;
    if let Err(e) = crate::tagging::write_analysis(conn, settings, path, &a) {
        log::warn!("could not tag {}: {e:#}", path.display());
    }
    Ok(Some(a))
}

/// Asks for these files to be analysed next, in this order, also when they were
/// before and while the analysis is paused.
pub fn ask(conn: &Connection, paths: &[PathBuf]) -> Result<()> {
    let tx = conn.unchecked_transaction()?; // at once: it can be the whole library
    for path in paths {
        let path = dunce::canonicalize(path).unwrap_or_else(|_| path.clone());
        conn.execute(
            "INSERT OR IGNORE INTO analysis_queue (path) VALUES (?1)",
            [path.to_string_lossy()],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Takes files off the list of those asked for (they wait their turn again).
pub fn take_back(conn: &Connection, paths: &[PathBuf]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    for path in paths {
        let path = dunce::canonicalize(path).unwrap_or_else(|_| path.clone());
        conn.execute("DELETE FROM analysis_queue WHERE path = ?1", [path.to_string_lossy()])?;
    }
    tx.commit()?;
    Ok(())
}

/// The files asked for, in order.
pub fn asked(conn: &Connection) -> Result<Vec<PathBuf>> {
    Ok(conn
        .prepare("SELECT path FROM analysis_queue ORDER BY id")?
        .query_map([], |r| r.get::<_, String>(0))?
        .map(|p| p.map(PathBuf::from))
        .collect::<rusqlite::Result<_>>()?)
}

/// The first file asked for that no thread is working on. Files that are gone are
/// taken off the list.
pub fn next_asked(conn: &Connection) -> Result<Option<PathBuf>> {
    let claimed = CLAIMED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default();
    let (mut next, mut gone) = (None, Vec::new());
    for path in asked(conn)? {
        if claimed.contains(&path) {
            continue;
        }
        if path.is_file() {
            next = Some(path);
            break;
        }
        gone.push(path);
    }
    if !gone.is_empty() {
        take_back(conn, &gone)?;
    }
    Ok(next)
}

/// How far the analysis is, for the window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Progress {
    /// Music files in the library.
    pub files: i64,
    /// Files still to be analysed (or heard by the sound model).
    pub waiting: i64,
    /// Files that couldn't be read.
    pub failed: i64,
    /// Files asked for, in order (see `ask`).
    pub asked: Vec<PathBuf>,
}

pub fn progress(conn: &Connection, settings: &Settings) -> Result<Progress> {
    let (files, waiting, failed) = conn.query_row(
        "SELECT count(*),
             coalesce(sum(a.path IS NULL OR a.size != l.size OR a.mtime != l.mtime
                 OR (a.error IS NULL AND ((?1 AND (a.quality IS NULL OR a.steep IS NULL)) OR (?2 AND a.version < ?3)
                     OR (?4 AND a.version > 0 AND coalesce(a.sound_version, 0) < ?5)))), 0),
             coalesce(sum(a.error IS NOT NULL), 0)
         FROM library_files l LEFT JOIN file_analysis a ON a.path = l.path",
        params![
            settings.quality.check_downloads,
            settings.analysis.enabled,
            VERSION,
            settings.sound.enabled,
            crate::sound::VERSION
        ],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    Ok(Progress {
        files,
        waiting,
        failed,
        asked: asked(conn)?,
    })
}

/// The next library file that still needs the spectrum check or the analysis
/// (files of the tracks in the list first, then the rest; newest first). Files that are gone (deleted, or on a drive that isn't
/// there) are passed over; the next library scan sorts them out.
pub fn next_unprocessed(conn: &Connection, settings: &Settings) -> Result<Option<PathBuf>> {
    let mut stmt = conn.prepare(
        "SELECT l.path FROM library_files l LEFT JOIN file_analysis a ON a.path = l.path
         WHERE a.path IS NULL OR a.size != l.size OR a.mtime != l.mtime
            OR (a.error IS NULL AND ((?1 AND (a.quality IS NULL OR a.steep IS NULL)) OR (?2 AND a.version < ?3)))
         ORDER BY EXISTS (SELECT 1 FROM tracks t WHERE t.local_path = l.path) DESC, l.id DESC",
    )?;
    let paths = stmt.query_map(
        params![settings.quality.check_downloads, settings.analysis.enabled, VERSION],
        |r| r.get::<_, String>(0),
    )?;
    first_unclaimed(paths)
}

/// Files a thread is working on (analysis, the sound model, an import).
static CLAIMED: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

/// A file being worked on; dropping it lets go.
#[derive(Debug)]
pub struct Claim(PathBuf);

impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(set) = CLAIMED.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
            set.remove(&self.0);
        }
    }
}

/// Takes `path` for this thread; `None` if another thread has it. However the
/// path is written (relative, through a link), it's the file that's taken.
pub fn claim(path: &Path) -> Option<Claim> {
    let path = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut set = CLAIMED.lock().unwrap_or_else(|e| e.into_inner());
    set.get_or_insert_with(HashSet::new)
        .insert(path.clone())
        .then(|| Claim(path))
}

/// The first of `paths` that exists and no thread is working on.
pub(crate) fn first_unclaimed(paths: impl Iterator<Item = rusqlite::Result<String>>) -> Result<Option<PathBuf>> {
    let claimed = CLAIMED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default();
    for path in paths {
        let path = PathBuf::from(path?);
        if !claimed.contains(&path) && path.is_file() {
            return Ok(Some(path));
        }
    }
    Ok(None)
}

/// Decodes and analyzes one file without storing anything (for `unz analyze FILE`).
pub fn analyze_file(path: &Path, settings: &AnalysisSettings) -> Result<Analysis> {
    let audio = decode_mono(path, None).with_context(|| format!("reading {}", path.display()))?;
    Ok(analyze(&audio, settings))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::decode::write_wav;
    use crate::testutil;

    #[test]
    fn processes_library_files_one_at_a_time() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let conn = Database::memory()?;
        let audio = beats::tests::techno(128.0, 0.25, 40.0, 44_100);
        let path = dir.path().join("loop.wav");
        write_wav(&path, 44_100, &audio.samples)?;
        crate::library_index::add_file(&conn, &path)?;
        let settings = Settings {
            db_path: dir.path().join("unz.db"),
            ..Default::default()
        };

        let next = next_unprocessed(&conn, &settings)?.expect("one file to do");
        let done = process(&conn, &next, &settings)?;
        let a = done.analysis.unwrap();
        assert_eq!(a.bpm(), Some(128.0));
        assert_eq!(done.quality.unwrap().verdict, quality::Verdict::Ok);
        assert_eq!(next_unprocessed(&conn, &settings)?, None);

        let stored = crate::store::file_analysis(&conn, &path.to_string_lossy())?.unwrap();
        assert_eq!((stored.version, stored.bpm), (VERSION, Some(128.0)));
        assert_eq!(stored.grid(), a.grid);
        assert_eq!(stored.quality.as_deref(), Some("ok"));
        assert!(Waveform::from_bytes(&stored.waveform.unwrap()).unwrap().slices.len() > 5_000);
        let cues: Vec<Cue> = serde_json::from_str(&stored.cues.unwrap())?;
        assert!(cues.iter().any(|c| c.hot == Some(0)));
        Ok(())
    }

    #[test]
    fn deleted_and_changed_files_do_not_come_back_again_and_again() -> Result<()> {
        use crate::testutil;
        let dir = tempfile::tempdir()?;
        let conn = Database::memory()?;
        let settings = Settings {
            db_path: dir.path().join("unz.db"),
            ..Default::default()
        };
        let mut files = Vec::new();
        for name in ["older.wav", "changed.wav", "deleted.wav"] {
            let path = testutil::write(&dir.path().join(name), &testutil::minimal_wav());
            crate::library_index::add_file(&conn, &path)?;
            files.push(dunce::canonicalize(path)?);
        }
        // after the scan, in another program:
        std::fs::remove_file(&files[2])?;
        let changes = crate::tagging::Changes {
            fields: vec![(crate::tagging::Field::Genre, "Techno".into())],
            cover: None,
        };
        crate::tagging::write(&files[1], &changes, true)?;

        let mut done = Vec::new();
        while let Some(path) = next_unprocessed(&conn, &settings)? {
            assert!(done.len() < 5, "again and again: {done:?}");
            process(&conn, &path, &settings)?;
            done.push(path);
        }
        assert_eq!(done, [files[1].clone(), files[0].clone()]);
        Ok(())
    }

    #[test]
    #[cfg(unix)]
    fn a_claim_is_on_the_file_not_on_how_its_path_is_written() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let real = crate::testutil::write(&dir.path().join("lib/a.wav"), b"x");
        std::os::unix::fs::symlink(dir.path().join("lib"), dir.path().join("link"))?;
        let first = claim(&dir.path().join("link/a.wav"));
        assert!(first.is_some() && claim(&real).is_none());
        drop(first);
        assert!(claim(&real).is_some());
        Ok(())
    }

    #[test]
    fn asked_files_come_first_and_tracks_before_the_rest() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let conn = Database::memory()?;
        let settings = Settings::default();
        let mut files = Vec::new();
        for name in ["one.wav", "two.wav", "three.wav"] {
            let path = testutil::write(&dir.path().join(name), &testutil::minimal_wav());
            library_index::add_file(&conn, &path)?;
            files.push(dunce::canonicalize(path)?);
        }
        let done = |path: &Path| {
            conn.execute(
                "INSERT INTO file_analysis (path, size, mtime, version, analyzed_at, quality, steep, sound_version)
                 SELECT path, size, mtime, ?2, 'x', 'ok', 0, ?3 FROM library_files WHERE path = ?1",
                params![path.to_string_lossy(), VERSION, crate::sound::VERSION],
            )
        };
        // newest first...
        assert_eq!(next_unprocessed(&conn, &settings)?.as_ref(), Some(&files[2]));
        // ...but a file in the track list goes before the others
        let id = testutil::rows::track(&conn, "Kesta", "Two", None, None);
        conn.execute(
            "UPDATE tracks SET local_path = ?1 WHERE id = ?2",
            params![files[1].to_string_lossy(), id],
        )?;
        assert_eq!(next_unprocessed(&conn, &settings)?.as_ref(), Some(&files[1]));

        // asked for: in that order, also if it was analysed already; once each
        done(&files[0])?;
        let gone = dir.path().join("gone.wav");
        ask(&conn, &[gone, files[0].clone(), files[2].clone(), files[0].clone()])?;
        assert_eq!(next_asked(&conn)?.as_ref(), Some(&files[0]));
        {
            let _busy = claim(&files[0]).unwrap();
            assert_eq!(next_asked(&conn)?.as_ref(), Some(&files[2]));
        }
        let p = progress(&conn, &settings)?;
        assert_eq!((p.files, p.waiting, p.failed), (3, 2, 0));
        assert_eq!(p.asked, [files[0].clone(), files[2].clone()]);
        take_back(&conn, &p.asked)?;
        assert_eq!(next_asked(&conn)?, None);
        Ok(())
    }
}
