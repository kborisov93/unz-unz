//! Writing what we know about a track into its file's tags, which is where
//! Rekordbox, CDJs and every other player read it from.
//!
//! - analysis results: BPM, key and energy (after the analysis);
//! - online metadata: album, label, year, genre, ISRC, catalog number and the
//!   cover (`online.rs`);
//! - tidier artist and title tags and file names (`clean.rs`).
//!
//! Only files in the download folder are changed: folders that are only scanned
//! (your own collection) are never written to. By default only empty tags are
//! filled; `[tagging] overwrite` replaces existing values too.
//!
//! Each format keeps tags its own way (FLAC: Vorbis comments, MP3/AIFF/WAV: ID3v2
//! frames, M4A: iTunes atoms); [`Fields`] hides the difference.

pub mod clean;
pub mod online;

use std::fs::File;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use lofty::TextEncoding;
use lofty::config::{ParseOptions, ParsingMode, WriteOptions};
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::iff::aiff::AiffFile;
use lofty::iff::wav::WavFile;
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::OggPictureStorage as _;
use lofty::ogg::tag::VorbisComments;
use lofty::picture::{MimeType, Picture, PictureType};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::analysis::Analysis;
use crate::analysis::key::Key;
use crate::config::Settings;
use crate::library_index;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Field {
    Artist,
    Title,
    Album,
    AlbumArtist,
    Label,
    Year,
    Genre,
    Bpm,
    Key,
    Energy,
    Isrc,
    CatalogNumber,
}

impl Field {
    pub const ALL: [Field; 12] = [
        Field::Artist,
        Field::Title,
        Field::Album,
        Field::AlbumArtist,
        Field::Label,
        Field::Year,
        Field::Genre,
        Field::Bpm,
        Field::Key,
        Field::Energy,
        Field::Isrc,
        Field::CatalogNumber,
    ];

    /// Shown in the app.
    pub fn label(self) -> &'static str {
        match self {
            Field::Artist => "Artist",
            Field::Title => "Title",
            Field::Album => "Album",
            Field::AlbumArtist => "Album artist",
            Field::Label => "Label",
            Field::Year => "Year",
            Field::Genre => "Genre",
            Field::Bpm => "BPM",
            Field::Key => "Key",
            Field::Energy => "Energy",
            Field::Isrc => "ISRC",
            Field::CatalogNumber => "Catalog number",
        }
    }

    /// The stored name (`track_meta.field`).
    pub fn as_str(self) -> &'static str {
        match self {
            Field::Artist => "artist",
            Field::Title => "title",
            Field::Album => "album",
            Field::AlbumArtist => "album_artist",
            Field::Label => "label",
            Field::Year => "year",
            Field::Genre => "genre",
            Field::Bpm => "bpm",
            Field::Key => "key",
            Field::Energy => "energy",
            Field::Isrc => "isrc",
            Field::CatalogNumber => "catalog_number",
        }
    }

    pub fn parse(text: &str) -> Option<Field> {
        Field::ALL.into_iter().find(|f| f.as_str() == text)
    }

    fn vorbis(self) -> &'static str {
        match self {
            Field::Artist => "ARTIST",
            Field::Title => "TITLE",
            Field::Album => "ALBUM",
            Field::AlbumArtist => "ALBUMARTIST",
            Field::Label => "LABEL",
            Field::Year => "DATE",
            Field::Genre => "GENRE",
            Field::Bpm => "BPM",
            Field::Key => "INITIALKEY",
            Field::Energy => "ENERGY",
            Field::Isrc => "ISRC",
            Field::CatalogNumber => "CATALOGNUMBER",
        }
    }

    /// An ID3v2 text frame, or a user text frame (TXXX) with this description.
    fn id3(self) -> Result<&'static str, &'static str> {
        match self {
            Field::Artist => Ok("TPE1"),
            Field::Title => Ok("TIT2"),
            Field::Album => Ok("TALB"),
            Field::AlbumArtist => Ok("TPE2"),
            Field::Label => Ok("TPUB"),
            Field::Year => Ok("TDRC"),
            Field::Genre => Ok("TCON"),
            Field::Bpm => Ok("TBPM"),
            Field::Key => Ok("TKEY"),
            Field::Isrc => Ok("TSRC"),
            Field::Energy => Err("ENERGY"),
            Field::CatalogNumber => Err("CATALOGNUMBER"),
        }
    }

    /// An iTunes atom: a four-letter code, or a free-form name.
    fn mp4(self) -> Result<[u8; 4], &'static str> {
        match self {
            Field::Artist => Ok(*b"\xa9ART"),
            Field::Title => Ok(*b"\xa9nam"),
            Field::Album => Ok(*b"\xa9alb"),
            Field::AlbumArtist => Ok(*b"aART"),
            Field::Year => Ok(*b"\xa9day"),
            Field::Genre => Ok(*b"\xa9gen"),
            Field::Label => Err("LABEL"),
            Field::Bpm => Err("BPM"),
            Field::Key => Err("initialkey"),
            Field::Energy => Err("ENERGY"),
            Field::Isrc => Err("ISRC"),
            Field::CatalogNumber => Err("CATALOGNUMBER"),
        }
    }
}

/// Reading and setting fields, the same way for every tag format.
trait Fields {
    fn field(&self, f: Field) -> Option<String>;
    fn set_field(&mut self, f: Field, value: &str);
    fn insert_cover(&mut self, picture: Picture);
}

impl Fields for VorbisComments {
    fn field(&self, f: Field) -> Option<String> {
        self.get(f.vorbis()).map(str::to_string)
    }
    fn set_field(&mut self, f: Field, value: &str) {
        let _ = self.remove(f.vorbis()).count();
        self.insert(f.vorbis().into(), value.into());
    }
    fn insert_cover(&mut self, picture: Picture) {
        let _ = self.insert_picture(picture, None);
    }
}

impl Fields for Id3v2Tag {
    fn field(&self, f: Field) -> Option<String> {
        match f.id3() {
            Ok(id) => self.get_text(&FrameId::new(id).ok()?).map(str::to_string),
            Err(desc) => self.get_user_text(desc).map(str::to_string),
        }
    }
    fn set_field(&mut self, f: Field, value: &str) {
        match f.id3() {
            Ok(id) => {
                let id = FrameId::new(id).expect("valid frame id");
                self.insert(Frame::Text(TextInformationFrame::new(
                    id,
                    TextEncoding::UTF8,
                    value.to_string(),
                )));
            }
            Err(desc) => {
                self.insert_user_text(desc.into(), value.into());
            }
        }
    }
    fn insert_cover(&mut self, picture: Picture) {
        self.insert_picture(picture);
    }
}

fn mp4_ident(f: Field) -> AtomIdent<'static> {
    match f.mp4() {
        Ok(code) => AtomIdent::Fourcc(code),
        Err(name) => AtomIdent::Freeform {
            mean: "com.apple.iTunes".into(),
            name: name.into(),
        },
    }
}

impl Fields for Ilst {
    fn field(&self, f: Field) -> Option<String> {
        self.get(&mp4_ident(f))?.data().find_map(|d| match d {
            AtomData::UTF8(s) => Some(s.clone()),
            _ => None,
        })
    }
    fn set_field(&mut self, f: Field, value: &str) {
        self.replace_atom(Atom::new(mp4_ident(f), AtomData::UTF8(value.into())));
    }
    fn insert_cover(&mut self, picture: Picture) {
        self.insert_picture(picture);
    }
}

/// What to write: values per field, and maybe a cover picture (JPEG or PNG).
#[derive(Debug, Clone, Default)]
pub struct Changes {
    pub fields: Vec<(Field, String)>,
    pub cover: Option<Vec<u8>>,
}

/// What writing did.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Written {
    pub fields: Vec<Field>,
    /// Fields left alone because they already had a (different) value.
    pub kept: Vec<Field>,
    pub cover: bool,
}

fn apply(
    tag: &mut dyn Fields,
    changes: &Changes,
    overwrite: bool,
    ours: &[(Field, String)],
    had_cover: bool,
) -> Written {
    let mut written = Written::default();
    for (field, value) in &changes.fields {
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        match tag.field(*field).filter(|v| !v.trim().is_empty()) {
            Some(current) if current.trim() == value => {}
            Some(current) if !overwrite && !is_ours(ours, *field, &current) => written.kept.push(*field),
            _ => {
                tag.set_field(*field, value);
                written.fields.push(*field);
            }
        }
    }
    if let Some(data) = &changes.cover
        && (overwrite || !had_cover)
    {
        let mime = if data.starts_with(b"\x89PNG") {
            MimeType::Png
        } else {
            MimeType::Jpeg
        };
        let picture = Picture::unchecked(data.clone())
            .pic_type(PictureType::CoverFront)
            .mime_type(mime)
            .build();
        tag.insert_cover(picture);
        written.cover = true;
    }
    written
}

/// Is this value in the file the one we wrote there earlier?
fn is_ours(ours: &[(Field, String)], field: Field, current: &str) -> bool {
    ours.iter()
        .any(|(f, value)| *f == field && value.trim() == current.trim())
}

/// The current values of all fields in a file (empty ones left out).
pub fn read_fields(path: &Path) -> Result<Vec<(Field, String)>> {
    let mut out = Vec::new();
    edit(path, &mut |tag: &mut dyn Fields, _| {
        for f in Field::ALL {
            if let Some(v) = tag.field(f).filter(|v| !v.trim().is_empty()) {
                out.push((f, v));
            }
        }
        false
    })?;
    Ok(out)
}

/// The file's embedded front cover (or its first picture).
pub fn read_cover(path: &Path) -> Option<Vec<u8>> {
    use lofty::file::TaggedFileExt as _;
    let options = ParseOptions::new()
        .read_properties(false)
        .parsing_mode(ParsingMode::Relaxed);
    let tagged = lofty::probe::Probe::open(path).ok()?.options(options).read().ok()?;
    let pictures: Vec<&Picture> = tagged.tags().iter().flat_map(|t| t.pictures()).collect();
    pictures
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or(pictures.first())
        .map(|p| p.data().to_vec())
}

/// Opens the file's tag, lets `change` edit it, and saves when it says so.
/// `change` also learns whether the file already has a cover.
fn edit(path: &Path, change: &mut dyn FnMut(&mut dyn Fields, bool) -> bool) -> Result<()> {
    let _writing = crate::library::writing();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    // tags only (no audio properties); a broken frame is skipped, not fatal
    let options = ParseOptions::new()
        .read_properties(false)
        .parsing_mode(ParsingMode::Relaxed);
    let write = WriteOptions::default();
    macro_rules! id3_file {
        ($ty:ty) => {{
            let mut f = <$ty>::read_from(&mut file, options)?;
            let mut tag = f.id3v2_mut().map(std::mem::take).unwrap_or_default();
            let had_cover = tag.get(&FrameId::new("APIC").unwrap()).is_some();
            let save = change(&mut tag, had_cover);
            f.set_id3v2(tag);
            drop(file);
            if save {
                f.save_to_path(path, write)?;
            }
        }};
    }
    match ext.as_str() {
        "flac" => {
            let mut flac = FlacFile::read_from(&mut file, options)?;
            let mut tag = flac.vorbis_comments_mut().map(std::mem::take).unwrap_or_default();
            // lofty writes pictures held by the comments as ordinary FLAC picture blocks
            let had_cover = !flac.pictures().is_empty() || !tag.pictures().is_empty();
            let save = change(&mut tag, had_cover);
            flac.set_vorbis_comments(tag);
            drop(file);
            if save {
                flac.save_to_path(path, write)?;
            }
        }
        "mp3" => id3_file!(MpegFile),
        "aiff" | "aif" => id3_file!(AiffFile),
        "wav" => id3_file!(WavFile),
        "m4a" | "mp4" | "aac" => {
            let mut mp4 = Mp4File::read_from(&mut file, options)?;
            let mut tag = mp4.ilst_mut().map(std::mem::take).unwrap_or_default();
            let had_cover = tag.pictures().is_some_and(|mut p| p.next().is_some());
            let save = change(&mut tag, had_cover);
            mp4.set_ilst(tag);
            drop(file);
            if save {
                mp4.save_to_path(path, write)?;
            }
        }
        other => anyhow::bail!("can't write tags into .{other} files"),
    }
    Ok(())
}

/// Writes `changes` into the file: empty fields always, filled ones only with
/// `overwrite`. The file is saved only if something changed.
pub fn write(path: &Path, changes: &Changes, overwrite: bool) -> Result<Written> {
    write_over(path, changes, overwrite, &[])
}

/// Like `write`, but values that are still as we wrote them (`ours`) are replaced too.
fn write_over(path: &Path, changes: &Changes, overwrite: bool, ours: &[(Field, String)]) -> Result<Written> {
    let mut written = Written::default();
    edit(path, &mut |tag, had_cover| {
        written = apply(tag, changes, overwrite, ours, had_cover);
        !written.fields.is_empty() || written.cover
    })?;
    Ok(written)
}

/// Is this file one we may write to (inside the download folder)?
pub fn writable(settings: &Settings, path: &Path) -> bool {
    let (Ok(file), Ok(library)) = (dunce::canonicalize(path), dunce::canonicalize(&settings.library_dir)) else {
        return false;
    };
    file.starts_with(library)
}

/// After writing tags the file's size and time changed: tell the library index
/// and the analysis table, so neither thinks it's a different file.
pub fn refresh(conn: &Connection, path: &Path) -> Result<()> {
    library_index::add_file(conn, path)?;
    let canonical = dunce::canonicalize(path)?;
    let meta = std::fs::metadata(&canonical)?;
    conn.execute(
        "UPDATE file_analysis SET size = ?1, mtime = ?2 WHERE path = ?3",
        params![
            meta.len() as i64,
            library_index::mtime(&meta),
            canonical.to_string_lossy()
        ],
    )?;
    Ok(())
}

/// BPM, key and energy from the analysis, written as `settings` say.
pub fn analysis_changes(a: &Analysis, settings: &Settings) -> Changes {
    analysis_fields(a.bpm(), a.key, Some(a.energy), settings)
}

fn analysis_fields(bpm: Option<f64>, key: Option<Key>, energy: Option<u8>, settings: &Settings) -> Changes {
    let mut fields = Vec::new();
    if let Some(bpm) = bpm {
        // ID3 wants whole numbers; players read the beat grid for the exact tempo
        fields.push((Field::Bpm, format!("{}", bpm.round() as i64)));
    }
    if let Some(key) = key {
        fields.push((Field::Key, key.written(settings.analysis.key_notation)));
    }
    if let Some(energy) = energy {
        fields.push((Field::Energy, energy.to_string()));
    }
    Changes { fields, cover: None }
}

/// Writes the stored analysis of every downloaded file into its tags (for files
/// analyzed before tagging was switched on). A file that can't be written (another
/// format, damaged) is logged and skipped. Returns (files changed, files seen).
pub fn write_stored_analysis(conn: &Connection, settings: &Settings) -> Result<(usize, usize)> {
    let mut stmt = conn.prepare(
        "SELECT path, bpm, key, energy FROM file_analysis WHERE version > 0 AND error IS NULL ORDER BY path",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<f64>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<i64>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let (mut changed, mut seen) = (0, 0);
    for (path, bpm, key, energy) in rows {
        let path = PathBuf::from(path);
        if !path.exists() || !writable(settings, &path) {
            continue;
        }
        seen += 1;
        let changes = analysis_fields(
            bpm,
            key.as_deref().and_then(Key::parse),
            energy.map(|e| e as u8),
            settings,
        );
        match write_fields(conn, settings, &path, &changes, true) {
            Ok(Some(w)) if !w.fields.is_empty() => changed += 1,
            Ok(_) => {}
            Err(e) => log::warn!("could not tag {}: {e:#}", path.display()),
        }
    }
    Ok((changed, seen))
}

/// Writes the analysis into a library file's tags, if the settings allow it,
/// and records the values for the file's track.
pub fn write_analysis(conn: &Connection, settings: &Settings, path: &Path, a: &Analysis) -> Result<Option<Written>> {
    let allowed = settings.tagging.write_analysis && writable(settings, path);
    write_fields(conn, settings, path, &analysis_changes(a, settings), allowed)
}

/// The energy again, once the sound model rated it better than the analysis alone could.
pub fn write_energy(conn: &Connection, settings: &Settings, path: &Path, energy: u8) -> Result<Option<Written>> {
    let allowed = settings.tagging.write_analysis && writable(settings, path);
    let changes = analysis_fields(None, None, Some(energy), settings);
    write_fields(conn, settings, path, &changes, allowed)
}

/// Writes what the analysis found (if `allowed`) and records it for the file's track.
/// A value the analysis wrote earlier makes room for the new one; one that came with
/// the file, or was changed since, stays (unless the settings say to overwrite).
fn write_fields(
    conn: &Connection,
    settings: &Settings,
    path: &Path,
    changes: &Changes,
    allowed: bool,
) -> Result<Option<Written>> {
    let track_id = track_for_path(conn, path)?;
    let ours: Vec<(Field, String)> = match track_id {
        Some(id) => conn
            .prepare(
                "SELECT field, value FROM track_meta
                 WHERE track_id = ?1 AND origin = 'analysis' AND status = 'written'",
            )?
            .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter_map(|(field, value)| Some((Field::parse(&field)?, value)))
            .collect(),
        None => Vec::new(),
    };
    let written = if allowed {
        let written = write_over(path, changes, settings.tagging.overwrite, &ours)?;
        if !written.fields.is_empty() {
            refresh(conn, path)?;
        }
        Some(written)
    } else {
        None
    };
    if let Some(track_id) = track_id {
        for (field, value) in &changes.fields {
            let status = match &written {
                Some(w) if w.fields.contains(field) => "written",
                Some(w) if w.kept.contains(field) => "kept",
                // already in the file: from us, or did it come with it?
                Some(_) if is_ours(&ours, *field, value) => "written",
                _ => "found",
            };
            remember(conn, track_id, *field, value, "analysis", status)?;
        }
    }
    Ok(written)
}

/// The track whose file this is (tracks keep paths relative to the working folder).
pub fn track_for_path(conn: &Connection, path: &Path) -> Result<Option<i64>> {
    use rusqlite::OptionalExtension as _;
    let canonical = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let mut cwd = std::env::current_dir()
        .and_then(dunce::canonicalize)
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
    cwd.push(std::path::MAIN_SEPARATOR);
    Ok(conn
        .query_row(
            "SELECT id FROM tracks WHERE local_path = ?1 OR local_path = ?2 OR ?3 || local_path = ?1 LIMIT 1",
            params![canonical.to_string_lossy(), path.to_string_lossy(), cwd],
            |r| r.get(0),
        )
        .optional()?)
}

/// Records what was found for a track and whether it went into the file:
/// `status` is "written", "kept" (the file had another value) or "found".
pub fn remember(conn: &Connection, track_id: i64, field: Field, value: &str, origin: &str, status: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO track_meta (track_id, field, value, origin, status, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(track_id, field, origin) DO UPDATE SET value = excluded.value, status = excluded.status,
             updated_at = excluded.updated_at",
        params![
            track_id,
            field.as_str(),
            value,
            origin,
            status,
            crate::db::format_time(crate::db::now())
        ],
    )?;
    Ok(())
}

/// One row of `track_meta`.
#[derive(Debug, Clone)]
pub struct Found {
    pub field: Field,
    pub value: String,
    pub origin: String,
    pub status: String,
}

pub fn found(conn: &Connection, track_id: i64) -> Result<Vec<Found>> {
    let mut stmt =
        conn.prepare("SELECT field, value, origin, status FROM track_meta WHERE track_id = ?1 ORDER BY origin, field")?;
    let rows = stmt
        .query_map([track_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<rusqlite::Result<Vec<(String, String, String, String)>>>()?;
    Ok(rows
        .into_iter()
        .filter_map(|(f, value, origin, status)| {
            Some(Found {
                field: Field::parse(&f)?,
                value,
                origin,
                status,
            })
        })
        .collect())
}

/// Everything the track page shows about a track's tags.
#[derive(Debug, Clone)]
pub struct TagState {
    /// The file's tags now.
    pub current: Vec<(Field, String)>,
    /// Values found by the analysis and lookups.
    pub found: Vec<Found>,
    /// Tidier names, if any.
    pub clean: Option<clean::Proposal>,
    /// Is the file in the download folder (so we may change it)?
    pub writable: bool,
    /// When MusicBrainz was last asked.
    pub looked_up: Option<String>,
}

pub fn tag_state(conn: &Connection, settings: &Settings, track: &crate::models::Track) -> Result<Option<TagState>> {
    use rusqlite::OptionalExtension as _;
    let Some(path) = track.local_path.as_deref().map(PathBuf::from).filter(|p| p.exists()) else {
        return Ok(None);
    };
    let writable = writable(settings, &path);
    let clean = if writable {
        clean::propose(&path, (&track.artist, &track.title, track.mix.as_deref())).unwrap_or(None)
    } else {
        None
    };
    Ok(Some(TagState {
        current: read_fields(&path).unwrap_or_default(),
        found: found(conn, track.id)?,
        clean,
        writable,
        looked_up: conn
            .query_row(
                "SELECT fetched_at FROM lookup_cache WHERE track_id = ?1 AND service = 'musicbrainz' AND result IS NOT NULL",
                [track.id],
                |r| r.get(0),
            )
            .optional()?,
    }))
}

/// Writes one value into a track's file, replacing what's there.
pub fn apply_value(conn: &Connection, settings: &Settings, track_id: i64, field: Field, value: &str) -> Result<()> {
    let path = track_path(conn, track_id)?.context("the track has no file")?;
    anyhow::ensure!(
        writable(settings, &path),
        "{} is not in the download folder",
        path.display()
    );
    let changes = Changes {
        fields: vec![(field, value.to_string())],
        cover: None,
    };
    write(&path, &changes, true)?;
    refresh(conn, &path)?;
    conn.execute(
        "UPDATE track_meta SET status = CASE WHEN value = ?3 THEN 'written' ELSE 'kept' END
         WHERE track_id = ?1 AND field = ?2",
        params![track_id, field.as_str(), value],
    )?;
    Ok(())
}

/// Shown in the app: "musicbrainz" → "MusicBrainz".
pub fn origin_label(origin: &str) -> &str {
    match origin {
        "musicbrainz" => "MusicBrainz",
        "discogs" => "Discogs",
        "bandcamp" => "Bandcamp",
        "analysis" => "Analysis",
        other => other,
    }
}

/// The path of a track's file, if it has one.
pub fn track_path(conn: &Connection, track_id: i64) -> Result<Option<PathBuf>> {
    use rusqlite::OptionalExtension as _;
    let path: Option<Option<String>> = conn
        .query_row("SELECT local_path FROM tracks WHERE id = ?1", [track_id], |r| r.get(0))
        .optional()?;
    Ok(path.flatten().map(PathBuf::from))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil;

    #[test]
    fn fills_empty_fields_and_keeps_others_in_every_format() -> Result<()> {
        let dir = tempfile::tempdir()?;
        for (name, bytes) in [
            ("a.flac", testutil::minimal_flac()),
            ("a.mp3", testutil::minimal_mp3()),
            ("a.wav", testutil::minimal_wav()),
        ] {
            let path = testutil::write(&dir.path().join(name), &bytes);
            let first = Changes {
                fields: vec![(Field::Genre, "Techno".into()), (Field::Bpm, "128".into())],
                cover: None,
            };
            assert_eq!(
                write(&path, &first, false)?.fields,
                vec![Field::Genre, Field::Bpm],
                "{name}"
            );
            let second = Changes {
                fields: vec![
                    (Field::Genre, "House".into()),
                    (Field::Key, "8A".into()),
                    (Field::Energy, "7".into()),
                    (Field::CatalogNumber, "FAKE001".into()),
                ],
                cover: Some(testutil::tiny_png()),
            };
            let w = write(&path, &second, false)?;
            assert_eq!(
                w.fields,
                vec![Field::Key, Field::Energy, Field::CatalogNumber],
                "{name}"
            );
            assert_eq!((w.kept.clone(), w.cover), (vec![Field::Genre], true), "{name}");
            let now = read_fields(&path)?;
            assert!(now.contains(&(Field::Genre, "Techno".into())), "{name}: {now:?}");
            assert!(now.contains(&(Field::Energy, "7".into())), "{name}: {now:?}");
            // overwrite replaces; a second cover is not added when not overwriting
            let w = write(&path, &second, true)?;
            assert_eq!(w.fields, vec![Field::Genre], "{name}");
            assert!(read_fields(&path)?.contains(&(Field::Genre, "House".into())));
            let again = write(
                &path,
                &Changes {
                    fields: vec![],
                    cover: Some(testutil::tiny_png()),
                },
                false,
            )?;
            assert!(!again.cover, "{name}");
        }
        Ok(())
    }

    #[test]
    fn one_file_that_cannot_be_tagged_does_not_stop_the_others() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let conn = crate::db::Database::memory()?;
        let settings = Settings {
            library_dir: dir.path().join("lib"),
            ..Default::default()
        };
        // in the order of the list: a format we can't tag, then a WAV
        for (name, bytes) in [("a.ogg", b"OggS".to_vec()), ("b.wav", testutil::minimal_wav())] {
            let path = dunce::canonicalize(testutil::write(&settings.library_dir.join(name), &bytes))?;
            conn.execute(
                "INSERT INTO file_analysis (path, size, mtime, version, bpm, analyzed_at)
                 VALUES (?1, 0, 0, 1, 128, '2026-01-01 00:00:00')",
                [path.to_string_lossy()],
            )?;
        }
        assert_eq!(write_stored_analysis(&conn, &settings)?, (1, 2));
        let tags = read_fields(&settings.library_dir.join("b.wav"))?;
        assert!(tags.contains(&(Field::Bpm, "128".into())), "{tags:?}");
        Ok(())
    }

    #[test]
    fn the_analysis_replaces_its_own_values_but_not_the_users() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let conn = crate::db::Database::memory()?;
        let settings = Settings {
            library_dir: dir.path().join("lib"),
            ..Default::default()
        };
        let path = dunce::canonicalize(testutil::write(
            &settings.library_dir.join("a.flac"),
            &testutil::minimal_flac(),
        ))?;
        conn.execute(
            "INSERT INTO tracks (id, key, artist, title, kind, status, attempts, created_at, updated_at, local_path)
             VALUES (1, 'a|b|', 'Nova Drift', 'Glass Harbour', 'track', 'imported', 0, '2026-12-01 10:00:00', '2026-12-01 10:00:00', ?1)",
            [path.to_string_lossy()],
        )?;
        let energy = || -> Result<String> {
            let fields = read_fields(&path)?;
            Ok(fields
                .into_iter()
                .find(|(f, _)| *f == Field::Energy)
                .map(|(_, v)| v)
                .unwrap_or_default())
        };
        write_energy(&conn, &settings, &path, 7)?;
        assert_eq!(energy()?, "7");
        // rated the same again, then better: still ours to replace
        write_energy(&conn, &settings, &path, 7)?;
        write_energy(&conn, &settings, &path, 4)?;
        assert_eq!(energy()?, "4");
        // the user (or Mixed In Key) changed it: theirs stays
        let theirs = Changes {
            fields: vec![(Field::Energy, "9".into())],
            cover: None,
        };
        write(&path, &theirs, true)?;
        write_energy(&conn, &settings, &path, 5)?;
        write_energy(&conn, &settings, &path, 6)?;
        assert_eq!(energy()?, "9");
        Ok(())
    }
}
