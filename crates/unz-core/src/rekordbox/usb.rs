//! A USB stick for Pioneer players, without Rekordbox.
//!
//! What ends up on the stick:
//!
//! ```text
//! Contents/<Artist>/<Album>/<file>          the music
//! PIONEER/rekordbox/export.pdb, exportExt.pdb   Device Library (all CDJ/XDJ)
//! PIONEER/rekordbox/exportLibrary.db        OneLibrary (CDJ-3000X, XDJ-AZ, OPUS-QUAD, OMNIS-DUO)
//! PIONEER/USBANLZ/Pxxx/xxxxxxxx/ANLZ0000.*  beat grid, cues, waveforms per track
//! PIONEER/Artwork/00001/a1.jpg, a1_m.jpg    covers (80 and 240 px)
//! PIONEER/unz-unz.json                      what we wrote (for the next update)
//! ```
//!
//! Updating is incremental: audio files are copied only when new or changed, the
//! databases and analysis files are rebuilt each time (in a temporary folder,
//! moved into place at the end), and last, files we put there earlier and that are
//! no longer wanted are removed. So a stick pulled out halfway, or an export that
//! fails, leaves the library that was there. `unz-unz.json` is written before the
//! first file is copied: the stick counts as ours, and the next export goes on.
//! A `PIONEER` folder that Rekordbox made is never overwritten: you're asked first,
//! and it's kept as `PIONEER.backup-<time>`.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use rbox::devlib::models::NewDevContent;
use rbox::devlib::{DeviceLibrary, LibraryCreateOptions};
use rbox::onelib::connection::ConnectionOptions;
use rbox::onelib::{NewContent, OneLibrary};
use serde::{Deserialize, Serialize};

use super::{Export, ExportTrack, anlz};
use crate::library::UNSAFE;

/// Identifies "our" library to the players (any fixed number works).
const MASTER_DB_ID: i64 = 0x756e_7a75; // "unzu"
const MARKER: &str = "unz-unz.json";

#[derive(Debug, Clone)]
pub struct UsbOptions {
    pub device_library: bool,
    pub one_library: bool,
    /// Replace a `PIONEER` folder Rekordbox made (it is kept as a backup).
    pub replace_foreign: bool,
}

impl Default for UsbOptions {
    fn default() -> Self {
        UsbOptions {
            device_library: true,
            one_library: true,
            replace_foreign: false,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub tracks: usize,
    pub playlists: usize,
    pub copied: usize,
    pub kept: usize,
    pub removed: usize,
    pub bytes_copied: u64,
    /// Tracks left off because they sound bad (accept them on the track page).
    pub held_back: usize,
    /// Where an existing Rekordbox `PIONEER` folder was moved.
    pub backup: Option<PathBuf>,
    pub warnings: Vec<String>,
}

/// The stick has a `PIONEER` folder that we didn't make.
#[derive(Debug)]
pub struct ForeignLibrary(pub PathBuf);

impl std::fmt::Display for ForeignLibrary {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} already has a Rekordbox library (a PIONEER folder unz-unz didn't make). \
             Export again with \"replace\" to move it aside as a backup.",
            self.0.display()
        )
    }
}

impl std::error::Error for ForeignLibrary {}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Marker {
    version: u32,
    exported_at: String,
    /// Path on the stick → the source file's size and time when copied.
    files: BTreeMap<String, Stamp>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Stamp {
    size: u64,
    /// Milliseconds (whole numbers survive JSON exactly; floats may not).
    mtime_ms: i64,
    source: String,
}

impl Stamp {
    /// For a file that's still to be copied: like no real file, so the next export
    /// copies it if this one doesn't get that far.
    fn pending(source: &Stamp) -> Stamp {
        Stamp {
            size: 0,
            mtime_ms: 0,
            source: source.source.clone(),
        }
    }
}

impl Marker {
    /// Written beside and renamed: never half a file.
    fn save(&self, path: &Path) -> Result<()> {
        let part = path.with_extension("json.part");
        fs::write(&part, serde_json::to_vec_pretty(self)?).with_context(|| format!("writing {}", part.display()))?;
        fs::rename(&part, path).with_context(|| format!("writing {}", path.display()))
    }
}

/// Only what's inside `Contents` is ours to delete. The list of files is read from
/// the stick, where anyone can have changed it: `/../x` would be a file outside.
fn is_music_path(usb_path: &str) -> bool {
    use std::path::Component;
    usb_path.strip_prefix("/Contents/").is_some_and(|rest| {
        !rest.contains(['\\', ':']) && Path::new(rest).components().all(|c| matches!(c, Component::Normal(_)))
    })
}

fn stamp(path: &Path) -> Result<Stamp> {
    let meta = fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(Stamp {
        size: meta.len(),
        mtime_ms: (crate::library_index::mtime(&meta) * 1000.0).round() as i64,
        source: path.to_string_lossy().into_owned(),
    })
}

/// A folder or file name that FAT32/exFAT accept, kept short.
fn safe_name(text: &str, fallback: &str) -> String {
    let text = UNSAFE.replace_all(text.trim(), "-");
    let text: String = text.chars().take(80).collect();
    let text = text.trim_matches(|c: char| c == ' ' || c == '.').to_string();
    if text.is_empty() { fallback.to_string() } else { text }
}

/// Where each track goes on the stick: `/Contents/Artist/Album/file.ext`.
fn plan_paths(export: &Export) -> Vec<String> {
    let mut used: HashMap<String, usize> = HashMap::new();
    export
        .tracks
        .iter()
        .map(|t| {
            let artist = safe_name(t.album_artist.as_deref().unwrap_or(&t.artist), "Unknown Artist");
            let album = safe_name(t.album.as_deref().unwrap_or(""), "Unknown Album");
            let file = t
                .path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let (stem, ext) = file.rsplit_once('.').unwrap_or((&file, ""));
            let stem = safe_name(stem, "track");
            let mut path = format!("/Contents/{artist}/{album}/{stem}.{ext}");
            // two different files with the same name
            let n = used.entry(path.to_lowercase()).or_insert(0);
            *n += 1;
            if *n > 1 {
                path = format!("/Contents/{artist}/{album}/{stem} ({n}).{ext}");
            }
            path
        })
        .collect()
}

fn local(root: &Path, usb_path: &str) -> PathBuf {
    root.join(usb_path.trim_start_matches('/'))
}

/// Pioneer's numbers for audio formats.
fn file_type(codec: &str) -> i32 {
    match codec {
        "mp3" => 1,
        "m4a" | "aac" => 4,
        "flac" => 5,
        "alac" => 6,
        "wav" => 11,
        "aiff" | "aif" => 12,
        _ => 0,
    }
}

/// A square JPEG of `size` px.
fn thumbnail(cover: &[u8], size: u32) -> Result<Vec<u8>> {
    let image = image::load_from_memory(cover)?;
    let image = image
        .resize_to_fill(size, size, image::imageops::FilterType::Lanczos3)
        .to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&image)?;
    Ok(out)
}

/// Covers, written once each: track index → artwork number (1, 2, ...) and path.
fn write_artwork(root: &Path, export: &Export, report: &mut Report) -> Vec<Option<(i64, String)>> {
    let mut seen: HashMap<u64, (i64, String)> = HashMap::new();
    let mut next = 1;
    export
        .tracks
        .iter()
        .map(|t| {
            let cover = t.cover()?;
            let hash = cover.iter().fold(0xcbf29ce484222325u64, |h, b| {
                (h ^ *b as u64).wrapping_mul(0x100000001b3)
            });
            if let Some(found) = seen.get(&hash) {
                return Some(found.clone());
            }
            let dir = rbox::core::share::artwork_dir_usb(next as u32);
            let path = format!("{dir}/a{next}.jpg");
            let written = (|| -> Result<()> {
                fs::create_dir_all(local(root, &dir))?;
                fs::write(local(root, &path), thumbnail(&cover, 80)?)?;
                fs::write(local(root, &format!("{dir}/a{next}_m.jpg")), thumbnail(&cover, 240)?)?;
                Ok(())
            })();
            match written {
                Ok(()) => {
                    let entry = (next, path);
                    seen.insert(hash, entry.clone());
                    next += 1;
                    Some(entry)
                }
                Err(e) => {
                    report.warnings.push(format!("cover of {}: {e:#}", t.title));
                    None
                }
            }
        })
        .collect()
}

fn valid_isrc(isrc: &Option<String>) -> Option<String> {
    let isrc = isrc.as_deref()?.replace('-', "").to_uppercase();
    (isrc.len() == 12 && isrc.chars().all(|c| c.is_ascii_alphanumeric())).then_some(isrc)
}

/// Finds or makes a named row once (artists, albums, genres...).
struct Names<K> {
    ids: HashMap<K, i64>,
}

impl<K: std::hash::Hash + Eq + Clone> Names<K> {
    fn new() -> Self {
        Names { ids: HashMap::new() }
    }
    fn get(&mut self, key: K, make: impl FnOnce() -> Result<i64>) -> Result<i64> {
        if let Some(id) = self.ids.get(&key) {
            return Ok(*id);
        }
        let id = make()?;
        self.ids.insert(key, id);
        Ok(id)
    }
}

struct Placed<'a> {
    track: &'a ExportTrack,
    usb_path: String,
    analysis_path: String,
    artwork: Option<(i64, String)>,
}

fn device_library(dir: &Path, placed: &[Placed], export: &Export, date: &str) -> Result<()> {
    fs::create_dir_all(dir)?;
    let mut lib = DeviceLibrary::create(dir, &LibraryCreateOptions::new(date, "unz-unz", MASTER_DB_ID))?;
    let (mut artists, mut albums, mut genres, mut labels, mut keys, mut art) = (
        Names::new(),
        Names::new(),
        Names::new(),
        Names::new(),
        Names::new(),
        Names::new(),
    );
    let mut content_ids = Vec::new();
    for p in placed {
        let t = p.track;
        let artist_id = artists.get(t.artist.clone(), || Ok(lib.create_artist(t.artist.clone())?.id))?;
        let mut c = NewDevContent::new(p.usb_path.clone());
        c.title = t.title.clone();
        c.artist_id = artist_id;
        if let Some(album) = &t.album {
            let album_artist = match &t.album_artist {
                Some(a) => artists.get(a.clone(), || Ok(lib.create_artist(a.clone())?.id))?,
                None => artist_id,
            };
            c.album_id = albums.get((album.clone(), album_artist), || {
                Ok(lib.create_album(album.clone(), Some(album_artist))?.id)
            })?;
        }
        if let Some(genre) = &t.genre {
            c.genre_id = genres.get(genre.clone(), || Ok(lib.create_genre(genre.clone())?.id))?;
        }
        if let Some(label) = &t.label {
            c.label_id = labels.get(label.clone(), || Ok(lib.create_label(label.clone())?.id))?;
        }
        if let Some(key) = t.key {
            let name = key.musical();
            let next = keys.ids.len() as i64 + 1;
            c.key_id = keys.get(name.clone(), || Ok(lib.create_key(name.clone(), next)?.id))?;
        }
        if let Some((n, path)) = &p.artwork {
            c.artwork_id = art.get(*n, || {
                let a = lib.create_artwork(path.clone())?;
                anyhow::ensure!(a.id == *n, "artwork numbering out of step ({} vs {n})", a.id);
                Ok(a.id)
            })?;
        }
        c.sample_rate = t.sample_rate.unwrap_or(0);
        c.file_size = t.size as i64;
        c.bitrate = t.bitrate.unwrap_or(0);
        c.bpmx100 = t.bpm.map_or(0, |b| (b * 100.0).round() as i64);
        c.length = t.duration_s.round() as i32;
        c.release_year = t.year.unwrap_or(0);
        c.bit_depth = t.bit_depth.unwrap_or(0) as i32;
        c.file_type = file_type(&t.codec);
        c.comment = super::comment(t);
        c.date_added = t.date_added.clone();
        c.analysis_date = date.to_string();
        c.analysis_path = p.analysis_path.clone();
        c.isrc = valid_isrc(&t.isrc).unwrap_or_default();
        content_ids.push(lib.insert_content(c)?.id);
    }
    for playlist in &export.playlists {
        let pl = lib.create_playlist(playlist.name.clone(), None, None)?;
        for &i in &playlist.tracks {
            lib.create_playlist_content(pl.id, content_ids[i], None)?;
        }
    }
    lib.save()?;
    Ok(())
}

/// The OneLibrary file's SQLCipher key (the same for every stick; rbox carries it
/// shifted by one so it isn't plain text in the binary).
fn one_library_key() -> String {
    const MAGIC: &str = "s9heeos5l958941bs7dr{cll1fm7rzunc4usccy916kn85wf{75j6p9gosrszrmt";
    MAGIC.bytes().map(|b| (b - 1) as char).collect()
}

fn open_one_library(file: &Path) -> Result<rusqlite::Connection> {
    let conn = rusqlite::Connection::open(file)?;
    conn.pragma_update(None, "key", one_library_key())?;
    Ok(conn)
}

/// Makes the new, still empty `content` table match Pioneer's (checked against
/// pyrekordbox, which models real files): rbox 0.3.2 names one column
/// `originalartist_id` where Pioneer has `artist_id_originalArtist` (the name rbox
/// itself reads and writes), and leaves out `djPlayCount` after `isrc`.
fn fix_content_table(conn: &rusqlite::Connection) -> Result<()> {
    let sql: String = conn.query_row(
        "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = 'content'",
        [],
        |r| r.get(0),
    )?;
    let mut fixed = sql.replace("`originalartist_id` INTEGER", "`artist_id_originalArtist` INTEGER");
    if !fixed.contains("`djPlayCount`") {
        fixed = fixed.replace("`isrc` TEXT,", "`isrc` TEXT,\n    `djPlayCount` INTEGER,");
    }
    if fixed != sql {
        let rows: i64 = conn.query_row("SELECT count(*) FROM content", [], |r| r.get(0))?;
        anyhow::ensure!(rows == 0, "the content table should be empty here");
        conn.execute_batch(&format!("DROP TABLE content; {fixed};"))?;
    }
    Ok(())
}

fn one_library(file: &Path, placed: &[Placed], export: &Export) -> Result<()> {
    if file.exists() {
        fs::remove_file(file)?;
    }
    // Pioneer's schema has foreign keys pointing at columns that don't exist
    // (`artist(id)` for `artist_id`); Rekordbox doesn't enforce them, nor do we
    let mut options = ConnectionOptions::for_export();
    options.foreign_keys(false);
    drop(OneLibrary::create_with_open_options(file, MASTER_DB_ID, &options)?);
    fix_content_table(&open_one_library(file)?)?;
    let lib = OneLibrary::from_path_with_open_options(file, &options)?;
    let (mut artists, mut albums, mut genres, mut labels, mut keys, mut images) = (
        Names::new(),
        Names::new(),
        Names::new(),
        Names::new(),
        Names::new(),
        Names::new(),
    );
    let mut content_ids = Vec::new();
    for p in placed {
        let t = p.track;
        let artist_id = artists.get(t.artist.clone(), || Ok(lib.create_artist(t.artist.clone())?.id))?;
        let image_id = match &p.artwork {
            Some((n, path)) => Some(images.get(*n, || Ok(lib.create_image(path.clone())?.id))?),
            None => None,
        };
        let mut c = NewContent::new(p.usb_path.clone());
        c.title = Some(t.title.clone());
        c.artist_id = Some(artist_id);
        if let Some(album) = &t.album {
            let album_artist = match &t.album_artist {
                Some(a) => artists.get(a.clone(), || Ok(lib.create_artist(a.clone())?.id))?,
                None => artist_id,
            };
            c.album_id = Some(albums.get((album.clone(), album_artist), || {
                Ok(lib.create_album(album.clone(), Some(album_artist), image_id)?.id)
            })?);
        }
        if let Some(genre) = &t.genre {
            c.genre_id = Some(genres.get(genre.clone(), || Ok(lib.create_genre(genre.clone())?.id))?);
        }
        if let Some(label) = &t.label {
            c.label_id = Some(labels.get(label.clone(), || Ok(lib.create_label(label.clone())?.id))?);
        }
        if let Some(key) = t.key {
            let name = key.musical();
            c.key_id = Some(keys.get(name.clone(), || Ok(lib.create_key(name.clone())?.id))?);
        }
        c.image_id = image_id;
        c.bpmx100 = t.bpm.map(|b| (b * 100.0).round() as i64);
        c.length = Some(t.duration_s.round() as i32);
        c.release_year = t.year;
        c.file_name = p.usb_path.rsplit('/').next().map(str::to_string);
        c.file_size = Some(t.size as i64);
        c.file_type = Some(file_type(&t.codec));
        c.bitrate = t.bitrate;
        c.bit_depth = t.bit_depth.map(|b| b as i32);
        c.sampling_rate = t.sample_rate;
        c.isrc = valid_isrc(&t.isrc);
        c.dj_comment = Some(super::comment(t)).filter(|c| !c.is_empty());
        c.analysis_data_file_path = Some(p.analysis_path.clone());
        content_ids.push(lib.insert_content(c)?.id);
    }
    for playlist in &export.playlists {
        let pl = lib.create_playlist(playlist.name.clone(), None, None)?;
        for &i in &playlist.tracks {
            lib.create_playlist_content(pl.id, content_ids[i], None)?;
        }
    }
    drop(lib);

    // rbox reads cues but has no way to add them yet: write the rows directly
    let conn = open_one_library(file)?;
    let tx = conn.unchecked_transaction()?;
    {
        let mut insert = tx.prepare(
            "INSERT INTO cue (content_id, kind, colorTableIndex, cueComment, isActiveLoop,
                 beatLoopNumerator, beatLoopDenominator, inUsec, outUsec, in150FramePerSec, out150FramePerSec,
                 inMpegFrameNumber, outMpegFrameNumber, inMpegAbs, outMpegAbs,
                 inDecodingStartFramePosition, outDecodingStartFramePosition, inFileOffsetInBlock,
                 outFileOffsetInBlock, inNumberOfSampleInBlock, outNumberOfSampleInBlock)
             VALUES (?1, ?2, 0, ?3, 0, ?4, ?5, ?6, ?7, ?8, ?9, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0)",
        )?;
        for (p, content_id) in placed.iter().zip(&content_ids) {
            let beat = p.track.bpm.map(|b| 60.0 / b);
            for cue in &p.track.cues {
                let end = cue.loop_s.map(|len| cue.time_s + len);
                let beats = match (cue.loop_s, beat) {
                    (Some(len), Some(beat)) => (len / beat).round() as i64,
                    _ => 0,
                };
                insert.execute(rusqlite::params![
                    content_id,
                    cue.hot.map_or(0, |h| h as i64 + 1),
                    cue.label,
                    beats,
                    if beats > 0 { 1 } else { 0 },
                    (cue.time_s * 1e6).round() as i64,
                    end.map_or(-1, |e| (e * 1e6).round() as i64),
                    (cue.time_s * 150.0).round() as i64,
                    end.map_or(-1, |e| (e * 150.0).round() as i64),
                ])?;
            }
        }
    }
    tx.commit()?;
    Ok(())
}

/// Removes empty folders from `dir` up to (not including) `stop`.
fn prune(mut dir: &Path, stop: &Path) {
    while dir != stop && dir.starts_with(stop) {
        if fs::remove_dir(dir).is_err() {
            break;
        }
        match dir.parent() {
            Some(parent) => dir = parent,
            None => break,
        }
    }
}

/// Exports to the stick at `root`. `progress` gets (0..1, what's happening).
pub fn export(
    root: &Path,
    export: &Export,
    options: &UsbOptions,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<Report> {
    anyhow::ensure!(root.is_dir(), "{} is not a folder or drive", root.display());
    anyhow::ensure!(
        options.device_library || options.one_library,
        "choose at least one library format"
    );
    // never empty a stick because the library couldn't be found
    anyhow::ensure!(
        !export.tracks.is_empty(),
        "nothing to export: no tracks with a file (is the library folder there?)"
    );
    let mut report = Report {
        tracks: export.tracks.len(),
        playlists: export.playlists.len(),
        held_back: export.held_back,
        ..Report::default()
    };
    let pioneer = root.join("PIONEER");
    let marker_path = pioneer.join(MARKER);
    if pioneer.exists() && !marker_path.exists() {
        if !options.replace_foreign {
            return Err(ForeignLibrary(root.to_path_buf()).into());
        }
        let backup = root.join(format!(
            "PIONEER.backup-{}",
            chrono::Local::now().format("%Y%m%d-%H%M%S")
        ));
        fs::rename(&pioneer, &backup).with_context(|| format!("moving {} aside", pioneer.display()))?;
        report.backup = Some(backup);
    }
    let old: Marker = fs::read(&marker_path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();

    // ---- the music
    let paths = plan_paths(export);
    let mut new = Marker {
        version: 1,
        exported_at: crate::db::format_time(crate::db::now()),
        files: BTreeMap::new(),
    };
    let stamps = export
        .tracks
        .iter()
        .map(|t| stamp(&t.path))
        .collect::<Result<Vec<_>>>()?;
    let needed: u64 = paths
        .iter()
        .zip(&stamps)
        .filter(|(p, s)| old.files.get(*p) != Some(s))
        .map(|(_, s)| s.size)
        .sum();
    let mut tight = false;
    if let Some(free) = free_space(root) {
        // the analysis files and databases take a few MB more
        let spare = 64 * 1024 * 1024;
        // about half a MB per track: is there room for the new ones beside the old?
        tight = needed + spare + export.tracks.len() as u64 * 500_000 > free;
        if needed + spare > free {
            bail!(
                "not enough space on {}: {:.0} MB to copy, {:.0} MB free",
                root.display(),
                needed as f64 / 1e6,
                free as f64 / 1e6
            );
        }
    }
    // from here on the stick is ours; what's on it is noted as it gets there
    fs::create_dir_all(&pioneer)?;
    let mut on_stick = Marker {
        files: old.files.clone(),
        ..new.clone()
    };
    for (path, source) in paths.iter().zip(&stamps) {
        if old.files.get(path) != Some(source) {
            on_stick.files.insert(path.clone(), Stamp::pending(source));
        }
    }
    on_stick.save(&marker_path)?;
    let total = export.tracks.len().max(1) as f32;
    for (i, ((t, usb_path), source)) in export.tracks.iter().zip(&paths).zip(stamps).enumerate() {
        progress(0.7 * i as f32 / total, &format!("Copying {}", t.title));
        let dest = local(root, usb_path);
        let unchanged =
            old.files.get(usb_path) == Some(&source) && fs::metadata(&dest).is_ok_and(|m| m.len() == source.size);
        if unchanged {
            report.kept += 1;
        } else {
            fs::create_dir_all(dest.parent().unwrap())?;
            let partial = dest.with_extension("unz-partial");
            fs::copy(&t.path, &partial)
                .with_context(|| format!("copying {} to {}", t.path.display(), dest.display()))?;
            fs::rename(&partial, &dest)?;
            report.copied += 1;
            report.bytes_copied += source.size;
            on_stick.files.insert(usb_path.clone(), source.clone());
            if report.copied.is_multiple_of(25) {
                on_stick.save(&marker_path)?;
            }
        }
        new.files.insert(usb_path.clone(), source);
    }
    on_stick.save(&marker_path)?;

    // ---- analysis files, covers and databases: rebuilt every time, then swapped in
    let temp = pioneer.join(".unz-temp");
    let _ = fs::remove_file(&temp);
    let _ = fs::remove_dir_all(&temp);
    fs::create_dir_all(&temp)?;
    if tight {
        // no room for both: the old ones have to go first
        for dir in REBUILT {
            let _ = fs::remove_dir_all(pioneer.join(dir));
        }
    }
    let built = build(&temp, export, &paths, options, &mut report, progress).and_then(|()| swap_in(&temp, &pioneer));
    let _ = fs::remove_dir_all(&temp);
    built?;

    // ---- the old library is gone: now the music only it had can go too
    let contents = root.join("Contents");
    for gone in old.files.keys().filter(|p| !new.files.contains_key(*p)) {
        if !is_music_path(gone) {
            log::warn!("not removing {gone:?}, listed on the stick: it isn't music we put there");
            continue;
        }
        let file = local(root, gone);
        if fs::remove_file(&file).is_ok() {
            report.removed += 1;
        }
        if let Some(dir) = file.parent() {
            prune(dir, &contents);
        }
    }
    new.save(&marker_path)?;
    progress(1.0, "Done");
    Ok(report)
}

/// The folders in `PIONEER` that every export makes anew.
const REBUILT: [&str; 3] = ["USBANLZ", "Artwork", "rekordbox"];

/// Makes the analysis files, covers and databases in `temp`, laid out as on the
/// stick (`<temp>/PIONEER/...`).
fn build(
    temp: &Path,
    export: &Export,
    paths: &[String],
    options: &UsbOptions,
    report: &mut Report,
    progress: &mut dyn FnMut(f32, &str),
) -> Result<()> {
    let databases = temp.join("PIONEER").join("rekordbox");
    fs::create_dir_all(&databases)?;
    let mut placed = Vec::new();
    progress(0.75, "Writing analysis files");
    let artwork = write_artwork(temp, export, report);
    for ((t, usb_path), art) in export.tracks.iter().zip(paths).zip(artwork) {
        let analysis_path = anlz::write(temp, usb_path, t)?;
        placed.push(Placed {
            track: t,
            usb_path: usb_path.clone(),
            analysis_path,
            artwork: art,
        });
    }
    let date = chrono::Local::now().format("%Y-%m-%d").to_string();
    // each in a folder of its own: the libraries may leave working files behind
    let work = temp.join("work");
    fs::create_dir_all(&work)?;
    if options.device_library {
        progress(0.85, "Writing the Device Library (export.pdb)");
        device_library(&work, &placed, export, &date).context("writing export.pdb")?;
        for name in ["export.pdb", "exportExt.pdb"] {
            if work.join(name).exists() {
                fs::rename(work.join(name), databases.join(name))?;
            }
        }
    }
    if options.one_library {
        progress(0.92, "Writing OneLibrary (exportLibrary.db)");
        let file = work.join("exportLibrary.db");
        one_library(&file, &placed, export).context("writing exportLibrary.db")?;
        fs::rename(&file, databases.join("exportLibrary.db"))?;
    }
    Ok(())
}

/// Puts what `build` made in place of the old folders. Only renames, so it takes a
/// moment even on a slow stick; the old ones are deleted with `temp` afterwards.
/// When one can't be replaced (Windows: a file in it is open in another program),
/// the ones before it are put back: the library is all old or all new.
fn swap_in(temp: &Path, pioneer: &Path) -> Result<()> {
    let old = temp.join("old");
    fs::create_dir_all(&old)?;
    for (n, dir) in REBUILT.iter().enumerate() {
        if let Err(e) = swap_folder(&temp.join("PIONEER").join(dir), &pioneer.join(dir), &old.join(dir)) {
            for (i, dir) in REBUILT[..=n].iter().enumerate().rev() {
                let current = pioneer.join(dir);
                // the one that failed may still be where it was
                if !old.join(dir).exists() || (i == n && current.exists()) {
                    continue;
                }
                let _ = fs::remove_dir_all(&current);
                if let Err(e) = rename_folder(&old.join(dir), &current) {
                    log::error!("could not put {} back: {e}", current.display());
                }
            }
            return Err(e.context("the stick's library couldn't be replaced (is it open in another program?)"));
        }
    }
    Ok(())
}

/// Renames a folder. Windows refuses while any file in it is open, and a virus
/// scanner opens files just after they're written: so not at the first refusal.
fn rename_folder(from: &Path, to: &Path) -> std::io::Result<()> {
    const TRIES: u32 = 10;
    let mut n = 1;
    loop {
        match fs::rename(from, to) {
            Err(e) if n < TRIES && e.kind() == std::io::ErrorKind::PermissionDenied => {
                n += 1;
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            other => return other,
        }
    }
}

fn swap_folder(new: &Path, current: &Path, old: &Path) -> Result<()> {
    if current.exists() {
        rename_folder(current, old).with_context(|| format!("moving {} aside", current.display()))?;
    }
    if new.exists() {
        rename_folder(new, current).with_context(|| format!("putting {} in place", current.display()))?;
    }
    Ok(())
}

/// A drive that looks like a USB stick or card.
#[derive(Debug, Clone, PartialEq)]
pub struct Drive {
    pub path: PathBuf,
    pub name: String,
    pub free: u64,
    pub total: u64,
    /// Has a `PIONEER` folder already.
    pub has_library: bool,
}

/// Removable drives, plus what usually holds them: `/media/<you>/*`,
/// `/run/media/<you>/*`, `/Volumes/*` (macOS), other drive letters on Windows
/// and their `/mnt/<letter>` under WSL.
pub fn drives() -> Vec<Drive> {
    let disks = sysinfo::Disks::new_with_refreshed_list();
    let wsl_letter = regex::Regex::new(r"^/mnt/[a-z]$").unwrap();
    let mut found: Vec<Drive> = disks
        .list()
        .iter()
        .filter(|d| {
            let m = d.mount_point().to_string_lossy();
            let system = m == "/" || m == "/mnt/c" || m.eq_ignore_ascii_case("C:\\");
            !system
                && (d.is_removable()
                    || m.starts_with("/media/")
                    || m.starts_with("/run/media/")
                    || (m.starts_with("/Volumes/") && m != "/Volumes/Macintosh HD")
                    || wsl_letter.is_match(&m)
                    || (cfg!(windows) && m.len() <= 3))
        })
        .map(|d| Drive {
            path: d.mount_point().to_path_buf(),
            // WSL shows Windows drives as `D:\134` (an escaped backslash)
            name: d.name().to_string_lossy().replace("\\134", "\\"),
            free: d.available_space(),
            total: d.total_space(),
            has_library: d.mount_point().join("PIONEER").is_dir(),
        })
        .collect();
    found.sort_by(|a, b| a.path.cmp(&b.path));
    found.dedup_by(|a, b| a.path == b.path);
    found
}

/// Free space on the drive holding `path`, if it can be told.
pub fn free_space(path: &Path) -> Option<u64> {
    let path = dunce::canonicalize(path).ok()?;
    let disks = sysinfo::Disks::new_with_refreshed_list();
    disks
        .list()
        .iter()
        .filter(|d| path.starts_with(d.mount_point()))
        .max_by_key(|d| d.mount_point().as_os_str().len())
        .map(|d| d.available_space())
}

/// What a stick holds, read back with rbox.
#[derive(Debug, Clone, Default)]
pub struct CheckReport {
    /// (tracks, playlists)
    pub device_library: Option<(usize, usize)>,
    /// (tracks, playlists, cues)
    pub one_library: Option<(usize, usize, usize)>,
    pub ours: bool,
    pub problems: Vec<String>,
}

/// Reads both libraries on a stick and checks that every track's audio and
/// analysis file is there and the analysis file names the track.
pub fn check(root: &Path) -> Result<CheckReport> {
    let dir = root.join("PIONEER").join("rekordbox");
    let mut report = CheckReport {
        ours: root.join("PIONEER").join(MARKER).exists(),
        ..CheckReport::default()
    };
    let check_track = |report: &mut CheckReport, path: &str, analysis: Option<&str>| {
        if !local(root, path).is_file() {
            report.problems.push(format!("{path}: audio file missing"));
        }
        match analysis.filter(|a| !a.is_empty()) {
            None => report.problems.push(format!("{path}: no analysis file")),
            Some(a) => match rbox::anlz::Anlz::load(local(root, a)) {
                Ok(mut anlz) => {
                    if anlz.get_path().ok().flatten().as_deref() != Some(path) {
                        report.problems.push(format!("{a}: names another track"));
                    }
                }
                Err(e) => report.problems.push(format!("{a}: {e}")),
            },
        }
    };
    if dir.join("export.pdb").exists() {
        let mut lib = DeviceLibrary::new(&dir).context("reading export.pdb")?;
        let contents = lib.get_contents()?;
        for c in &contents {
            check_track(&mut report, &c.path, Some(&c.analysis_path));
        }
        let playlists = lib.get_playlists()?.len();
        report.device_library = Some((contents.len(), playlists));
    }
    if dir.join("exportLibrary.db").exists() {
        let lib = OneLibrary::new(&dir).context("reading exportLibrary.db")?;
        let contents = lib.get_contents()?;
        for c in &contents {
            check_track(&mut report, &c.path, c.analysis_data_file_path.as_deref());
        }
        report.one_library = Some((contents.len(), lib.get_playlists()?.len(), lib.get_cues()?.len()));
    }
    if report.device_library.is_none() && report.one_library.is_none() {
        bail!("{} has no Rekordbox library", root.display());
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rekordbox::ExportPlaylist;
    use crate::rekordbox::tests::track;
    use crate::testutil;

    fn sample(dir: &Path) -> Export {
        let a = testutil::flac(
            &dir.join("lib/Kesta - Lowfield.flac"),
            &[("ARTIST", "Kesta"), ("TITLE", "Lowfield")],
        );
        let b = testutil::flac(
            &dir.join("lib/Orrin Vale - Fen.flac"),
            &[("ARTIST", "Orrin Vale"), ("TITLE", "Fen")],
        );
        let mut tb = track(&b, "Fen");
        tb.artist = "Orrin Vale".into();
        tb.album = None;
        tb.isrc = Some("XX-000-00-00001".into());
        Export {
            tracks: vec![track(&a, "Lowfield"), tb],
            playlists: vec![ExportPlaylist {
                name: "Warm-up".into(),
                tracks: vec![1, 0],
            }],
            held_back: 0,
        }
    }

    #[test]
    fn exports_both_libraries_and_updates_incrementally() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let stick = dir.path().join("stick");
        fs::create_dir_all(&stick)?;
        let mut export_data = sample(dir.path());
        let r = export(&stick, &export_data, &UsbOptions::default(), &mut |_, _| {})?;
        assert_eq!((r.copied, r.kept, r.removed), (2, 0, 0));
        assert!(stick.join("Contents/Kesta/Lowfield EP/Kesta - Lowfield.flac").is_file());
        assert!(
            stick
                .join("Contents/Orrin Vale/Unknown Album/Orrin Vale - Fen.flac")
                .is_file()
        );

        let c = check(&stick)?;
        assert!(c.problems.is_empty(), "{:?}", c.problems);
        assert_eq!(c.device_library, Some((2, 1)));
        assert_eq!(c.one_library, Some((2, 1, 8)));

        // the Device Library has the details
        let mut lib = DeviceLibrary::new(stick.join("PIONEER/rekordbox"))?;
        let contents = lib.get_contents()?;
        let fen = contents.iter().find(|c| c.title == "Fen").unwrap();
        assert_eq!(fen.bpmx100, 12800);
        assert_eq!(fen.isrc()?, "XX0000000001");
        let playlist = &lib.get_playlists()?[0];
        let order: Vec<String> = lib
            .get_playlist_contents(playlist.id)?
            .into_iter()
            .map(|c| c.title)
            .collect();
        assert_eq!(order, vec!["Fen", "Lowfield"]);
        drop(lib); // Windows: an open file keeps its folder from being replaced

        // again: nothing copied; one track dropped: its file goes
        let r = export(&stick, &export_data, &UsbOptions::default(), &mut |_, _| {})?;
        assert_eq!((r.copied, r.kept), (0, 2));
        export_data.tracks.truncate(1);
        export_data.playlists[0].tracks = vec![0];
        let r = export(&stick, &export_data, &UsbOptions::default(), &mut |_, _| {})?;
        assert_eq!((r.copied, r.kept, r.removed), (0, 1, 1));
        assert!(!stick.join("Contents/Orrin Vale").exists());
        assert_eq!(check(&stick)?.device_library, Some((1, 1)));
        Ok(())
    }

    #[test]
    fn a_rekordbox_stick_is_backed_up_not_overwritten() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let stick = dir.path().join("stick");
        fs::create_dir_all(stick.join("PIONEER/rekordbox"))?;
        fs::write(stick.join("PIONEER/rekordbox/export.pdb"), b"theirs")?;
        let data = sample(dir.path());
        let err = export(&stick, &data, &UsbOptions::default(), &mut |_, _| {}).unwrap_err();
        assert!(err.downcast_ref::<ForeignLibrary>().is_some());
        let options = UsbOptions {
            replace_foreign: true,
            ..UsbOptions::default()
        };
        let r = export(&stick, &data, &options, &mut |_, _| {})?;
        let backup = r.backup.unwrap();
        assert_eq!(fs::read(backup.join("rekordbox/export.pdb"))?, b"theirs");
        assert!(check(&stick)?.ours);
        Ok(())
    }

    /// As when the stick is pulled out: everything stops at `at` (0 to 1).
    fn stopped_at(at: f32, stick: &Path, data: &Export) {
        let run = std::panic::AssertUnwindSafe(|| {
            export(stick, data, &UsbOptions::default(), &mut |done, _| {
                assert!(done < at, "pulled out")
            })
        });
        assert!(std::panic::catch_unwind(run).is_err());
    }

    #[test]
    fn an_export_cut_short_leaves_the_library_that_was_there() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let stick = dir.path().join("stick");
        fs::create_dir_all(&stick)?;
        let mut data = sample(dir.path());
        export(&stick, &data, &UsbOptions::default(), &mut |_, _| {})?;
        data.tracks.truncate(1);
        data.playlists[0].tracks = vec![0];
        for at in [0.8, 0.9] {
            stopped_at(at, &stick, &data);
            let c = check(&stick)?;
            assert!(c.problems.is_empty(), "stopped at {at}: {:?}", c.problems);
            assert_eq!(c.device_library, Some((2, 1)), "stopped at {at}");
        }
        let r = export(&stick, &data, &UsbOptions::default(), &mut |_, _| {})?;
        assert_eq!((r.copied, r.kept, r.removed), (0, 1, 1));
        assert_eq!(check(&stick)?.device_library, Some((1, 1)));
        assert!(!stick.join("PIONEER/.unz-temp").exists());
        Ok(())
    }

    #[test]
    fn a_first_export_cut_short_goes_on_next_time() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let stick = dir.path().join("stick");
        fs::create_dir_all(&stick)?;
        let data = sample(dir.path());
        stopped_at(0.3, &stick, &data); // after the first of the two files
        // not taken for a library Rekordbox made
        let r = export(&stick, &data, &UsbOptions::default(), &mut |_, _| {})?;
        assert_eq!(r.copied + r.kept, 2);
        assert!(check(&stick)?.problems.is_empty());
        let r = export(&stick, &data, &UsbOptions::default(), &mut |_, _| {})?;
        assert_eq!((r.copied, r.kept), (0, 2));
        Ok(())
    }

    #[test]
    fn a_changed_list_on_the_stick_deletes_nothing_outside_it() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let stick = dir.path().join("stick");
        fs::create_dir_all(&stick)?;
        let data = sample(dir.path());
        export(&stick, &data, &UsbOptions::default(), &mut |_, _| {})?;
        let outside = testutil::write(&dir.path().join("mine.txt"), b"mine");
        let marker = stick.join("PIONEER").join(MARKER);
        let mut list: Marker = serde_json::from_slice(&fs::read(&marker)?)?;
        let any = list.files.values().next().unwrap().clone();
        for path in ["/../mine.txt", "/Contents/../../mine.txt"] {
            list.files.insert(path.into(), any.clone());
        }
        list.save(&marker)?;
        assert_eq!(
            export(&stick, &data, &UsbOptions::default(), &mut |_, _| {})?.removed,
            0
        );
        assert!(outside.exists());
        for bad in ["/PIONEER/x", "C:/x", "/Contents/C:/x", "/Contents/a\\..\\..\\x"] {
            assert!(!is_music_path(bad), "{bad}");
        }
        assert!(is_music_path("/Contents/Kesta/Lowfield EP/a.flac"));
        Ok(())
    }

    #[test]
    fn a_folder_that_cannot_be_replaced_leaves_all_the_old_ones() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let (temp, pioneer) = (dir.path().join("temp"), dir.path().join("PIONEER"));
        for name in REBUILT {
            testutil::write(&temp.join("PIONEER").join(name).join("x"), b"new");
            testutil::write(&pioneer.join(name).join("x"), b"old");
        }
        // in the way of the last one: it can't be moved aside
        testutil::write(&temp.join("old/rekordbox/in the way"), b"");
        assert!(swap_in(&temp, &pioneer).is_err());
        for name in REBUILT {
            assert_eq!(fs::read(pioneer.join(name).join("x"))?, b"old", "{name}");
        }
        fs::remove_dir_all(temp.join("old"))?;
        for name in REBUILT {
            testutil::write(&temp.join("PIONEER").join(name).join("x"), b"new");
        }
        swap_in(&temp, &pioneer)?;
        assert_eq!(fs::read(pioneer.join("rekordbox/x"))?, b"new");
        Ok(())
    }
}
