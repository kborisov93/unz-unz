//! An index of the audio files you already have (the library plus extra scan
//! folders), kept in the `library_files` table.
//!
//! Used to skip tracks that are already in the collection, and to record what an
//! imported file actually is (codec, bit depth, sample rate, tags).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::Result;
use lofty::config::ParseOptions;
use lofty::file::{AudioFile, TaggedFileExt};
use lofty::id3::v2::{Frame, Id3v2Tag};
use lofty::mp4::{AtomData, AtomIdent, Mp4Codec, Mp4File};
use lofty::tag::ItemKey;
use rusqlite::{Connection, OptionalExtension, params};

use crate::db::{format_time, now};
use crate::fuzz::{ratio, token_set_ratio};
use crate::matcher::NEUTRAL_MIX;
use crate::normalize::{fold, parse, track_key};

const AUDIO_SUFFIXES: &[&str] = &[
    "flac", "aiff", "aif", "wav", "m4a", "mp3", "ogg", "opus", "wv", "ape", "alac",
];
const MAX_TAG_LEN: usize = 500;

/// Codec, technical details and tags of an audio file.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AudioInfo {
    pub codec: String,
    pub duration_s: Option<f64>,
    /// kbps
    pub bitrate: Option<i64>,
    pub bit_depth: Option<i64>,
    pub sample_rate: Option<i64>,
    pub size: u64,
    /// Lowercase names as the Python version wrote them: artist, title, album, label, ...
    pub tags: BTreeMap<String, String>,
}

impl AudioInfo {
    pub fn artist(&self) -> Option<&str> {
        self.tag("artist").or(self.tag("albumartist"))
    }

    pub fn title(&self) -> Option<&str> {
        self.tag("title")
    }

    fn tag(&self, name: &str) -> Option<&str> {
        self.tags.get(name).map(String::as_str).filter(|v| !v.is_empty())
    }
}

/// Reads an audio file; `None` if it can't be read (broken files must not stop a scan).
pub fn read_audio(path: &Path) -> Option<AudioInfo> {
    match read_audio_inner(path) {
        Ok(info) => Some(info),
        Err(e) => {
            log::debug!("unreadable {}: {e:#}", path.display());
            None
        }
    }
}

fn read_audio_inner(path: &Path) -> Result<AudioInfo> {
    let ext = extension(path);
    let tagged = lofty::read_from_path(path)?;
    let props = tagged.properties();
    let duration = props.duration().as_secs_f64();
    let mut codec = if ext == "aif" { "aiff".to_string() } else { ext.clone() };
    if ext == "m4a" {
        let mp4 = Mp4File::read_from(&mut File::open(path)?, ParseOptions::new())?;
        codec = if mp4.properties().codec() == Some(Mp4Codec::ALAC) {
            "alac"
        } else {
            "aac"
        }
        .into();
    }
    Ok(AudioInfo {
        codec,
        duration_s: (duration > 0.0).then(|| (duration * 100.0).round() / 100.0),
        bitrate: props.audio_bitrate().filter(|&b| b > 0).map(i64::from),
        bit_depth: props.bit_depth().filter(|&b| b > 0).map(i64::from),
        sample_rate: props.sample_rate().filter(|&r| r > 0).map(i64::from),
        size: fs::metadata(path)?.len(),
        tags: read_tags(path, &ext),
    })
}

fn extension(path: &Path) -> String {
    path.extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default()
}

fn clip(text: &str) -> String {
    text.chars().take(MAX_TAG_LEN).collect()
}

/// The file's tags under the names the Python version used. Pictures are skipped.
fn read_tags(path: &Path, ext: &str) -> BTreeMap<String, String> {
    let options = ParseOptions::new();
    let Ok(mut file) = File::open(path) else {
        return BTreeMap::new();
    };
    let result = match ext {
        "flac" => lofty::flac::FlacFile::read_from(&mut file, options).map(|f| {
            f.vorbis_comments().map(|tag| {
                // a key may appear more than once: joined with "; "
                let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
                for (k, v) in tag.items() {
                    out.entry(k.to_lowercase()).or_default().push(v.to_string());
                }
                out.into_iter().map(|(k, v)| (k, clip(&v.join("; ")))).collect()
            })
        }),
        "mp3" => lofty::mpeg::MpegFile::read_from(&mut file, options).map(|f| f.id3v2().map(id3_tags)),
        "aiff" | "aif" => lofty::iff::aiff::AiffFile::read_from(&mut file, options).map(|f| f.id3v2().map(id3_tags)),
        "wav" => lofty::iff::wav::WavFile::read_from(&mut file, options).map(|f| f.id3v2().map(id3_tags)),
        "m4a" => Mp4File::read_from(&mut file, options).map(|f| f.ilst().map(mp4_tags)),
        _ => return generic_tags(path),
    };
    result.ok().flatten().unwrap_or_default()
}

/// ID3 frame -> name, as in the Python version.
const ID3_NAMES: &[(&str, &str)] = &[
    ("TPE1", "artist"),
    ("TIT2", "title"),
    ("TALB", "album"),
    ("TPE2", "albumartist"),
    ("TCON", "genre"),
    ("TDRC", "date"),
    ("TPUB", "organization"),
    ("TKEY", "initialkey"),
    ("TBPM", "bpm"),
    ("TRCK", "tracknumber"),
    ("TSRC", "isrc"),
    ("COMM", "comment"),
];

fn id3_tags(tag: &Id3v2Tag) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for frame in tag.iter() {
        let id = frame.id().as_str();
        let text = match frame {
            Frame::UserText(f) => {
                out.insert(f.description.to_lowercase(), clip(&f.content));
                continue;
            }
            Frame::Text(f) => f.value.replace('\0', "; "), // several values are stored separated by NUL
            Frame::Comment(f) => f.content.to_string(),
            _ => continue,
        };
        if let Some((_, name)) = ID3_NAMES.iter().find(|(fid, _)| *fid == id) {
            out.entry(name.to_string()).or_insert_with(|| clip(&text));
        }
    }
    out
}

fn mp4_tags(tag: &lofty::mp4::Ilst) -> BTreeMap<String, String> {
    const NAMES: &[(&[u8; 4], &str)] = &[
        (b"\xa9nam", "title"),
        (b"\xa9ART", "artist"),
        (b"\xa9alb", "album"),
        (b"aART", "albumartist"),
        (b"\xa9gen", "genre"),
        (b"\xa9day", "date"),
        (b"\xa9cmt", "comment"),
        (b"\xa9wrt", "composer"),
    ];
    let mut out = BTreeMap::new();
    for atom in tag {
        let name = match atom.ident() {
            AtomIdent::Fourcc(code) => match NAMES.iter().find(|(c, _)| *c == code) {
                Some((_, name)) => name.to_string(),
                None => continue,
            },
            AtomIdent::Freeform { name, .. } => name.to_lowercase(),
        };
        let values: Vec<String> = atom
            .data()
            .filter_map(|d| match d {
                AtomData::UTF8(s) | AtomData::UTF16(s) => Some(s.clone()),
                _ => None,
            })
            .collect();
        if !values.is_empty() {
            out.insert(name, clip(&values.join("; ")));
        }
    }
    out
}

/// Other formats (ogg, opus, ...): lofty's format-independent tag.
fn generic_tags(path: &Path) -> BTreeMap<String, String> {
    const NAMES: &[(ItemKey, &str)] = &[
        (ItemKey::TrackArtist, "artist"),
        (ItemKey::TrackTitle, "title"),
        (ItemKey::AlbumTitle, "album"),
        (ItemKey::AlbumArtist, "albumartist"),
        (ItemKey::Genre, "genre"),
        (ItemKey::RecordingDate, "date"),
        (ItemKey::Label, "label"),
        (ItemKey::InitialKey, "initialkey"),
        (ItemKey::Bpm, "bpm"),
        (ItemKey::TrackNumber, "tracknumber"),
        (ItemKey::Isrc, "isrc"),
        (ItemKey::Comment, "comment"),
    ];
    let Ok(tagged) = lofty::read_from_path(path) else {
        return BTreeMap::new();
    };
    let Some(tag) = tagged.primary_tag().or(tagged.first_tag()) else {
        return BTreeMap::new();
    };
    NAMES
        .iter()
        .filter_map(|(key, name)| tag.get_string(*key).map(|v| (name.to_string(), clip(v))))
        .collect()
}

/// (artist, title, mix, key) from the tags, else from the file name.
pub fn key_for(path: &Path, info: Option<&AudioInfo>) -> (String, String, Option<String>, String) {
    let parsed = match info.and_then(|i| Some((i.artist()?, i.title()?))) {
        Some((artist, title)) => parse(&format!("{artist} - {title}"), Some(artist), Some(artist), None),
        None => {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy().replace('_', " ");
            parse(&stem, None, None, None)
        }
    };
    let key = parsed.key();
    (parsed.artist, parsed.title, parsed.mix, key)
}

/// Seconds since 1970, computed exactly like Python's `os.stat().st_mtime`, so
/// files indexed by either version aren't re-read by the other.
pub fn mtime(meta: &fs::Metadata) -> f64 {
    let since = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default();
    since.as_secs() as f64 + since.subsec_nanos() as f64 * 1e-9
}

fn upsert(conn: &Connection, path: &Path, meta: &fs::Metadata) -> Result<()> {
    let info = read_audio(path);
    let (artist, title, mix, key) = key_for(path, info.as_ref());
    let ext = info.as_ref().map_or_else(|| extension(path), |i| i.codec.clone());
    let tags = info.as_ref().map(|i| serde_json::to_string(&i.tags)).transpose()?;
    conn.execute(
        "INSERT INTO library_files (path, key, artist, title, mix, ext, duration_s, bitrate, bit_depth,
                                    sample_rate, size, mtime, tags, scanned_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         ON CONFLICT (path) DO UPDATE SET key = ?2, artist = ?3, title = ?4, mix = ?5, ext = ?6,
             duration_s = ?7, bitrate = ?8, bit_depth = ?9, sample_rate = ?10, size = ?11,
             mtime = ?12, tags = ?13, scanned_at = ?14",
        params![
            path.to_string_lossy(),
            key,
            artist,
            title,
            mix,
            ext,
            info.as_ref().and_then(|i| i.duration_s),
            info.as_ref().and_then(|i| i.bitrate),
            info.as_ref().and_then(|i| i.bit_depth),
            info.as_ref().and_then(|i| i.sample_rate),
            meta.len() as i64,
            mtime(meta),
            tags,
            format_time(now()),
        ],
    )?;
    Ok(())
}

/// Indexes one file right away (after an import).
pub fn add_file(conn: &Connection, path: &Path) -> Result<()> {
    let path = dunce::canonicalize(path)?;
    upsert(conn, &path, &fs::metadata(&path)?)
}

/// Reads an indexed file again if it changed since. Does nothing for a file that
/// isn't in the index.
pub fn update_changed(conn: &Connection, path: &Path) -> Result<()> {
    let Ok(path) = dunce::canonicalize(path) else {
        return Ok(());
    };
    let known: Option<(i64, f64)> = conn
        .query_row(
            "SELECT size, mtime FROM library_files WHERE path = ?1",
            [path.to_string_lossy()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let meta = fs::metadata(&path)?;
    if known.is_some_and(|k| k != (meta.len() as i64, mtime(&meta))) {
        upsert(conn, &path, &meta)?;
    }
    Ok(())
}

/// Forgets a file that is about to be deleted: its index entry and analysis.
pub fn forget_file(conn: &Connection, path: &Path) -> Result<()> {
    let path = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let path = path.to_string_lossy();
    conn.execute("DELETE FROM library_files WHERE path = ?1", [&path])?;
    conn.execute("DELETE FROM file_analysis WHERE path = ?1", [&path])?;
    Ok(())
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct ScanResult {
    pub files: usize,
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    pub missing_dirs: Vec<String>,
}

/// Walks the folders, reading only new or changed files, and forgets files that
/// are gone (unless a folder is missing: an unplugged drive must not empty the index).
pub fn scan(conn: &mut Connection, dirs: &[PathBuf]) -> Result<ScanResult> {
    let mut res = ScanResult::default();
    let known: HashMap<String, (i64, f64)> = conn
        .prepare("SELECT path, size, mtime FROM library_files")?
        .query_map([], |r| Ok((r.get(0)?, (r.get(1)?, r.get(2)?))))?
        .collect::<rusqlite::Result<_>>()?;

    let mut roots: Vec<PathBuf> = Vec::new();
    for dir in dirs {
        let expanded = crate::library::expand_home(&dir.to_string_lossy());
        match dunce::canonicalize(&expanded) {
            Ok(root) if root.is_dir() => {
                if !roots.iter().any(|r| root.starts_with(r)) {
                    roots.push(root);
                }
            }
            _ => res.missing_dirs.push(dir.to_string_lossy().into_owned()),
        }
    }

    let mut seen: HashSet<String> = HashSet::new();
    let mut todo: Vec<(PathBuf, fs::Metadata)> = Vec::new();
    for root in &roots {
        walk(root, &mut |path, meta| {
            let key = path.to_string_lossy().into_owned();
            if !seen.insert(key.clone()) {
                return;
            }
            res.files += 1;
            match known.get(&key) {
                Some(&(size, mtime_then)) if size == meta.len() as i64 && mtime_then == mtime(&meta) => {}
                Some(_) => {
                    res.updated += 1;
                    todo.push((path, meta));
                }
                None => {
                    res.added += 1;
                    todo.push((path, meta));
                }
            }
        });
    }
    // one transaction per 200 files: fast, and other programs get turns in between
    for batch in todo.chunks(200) {
        let tx = conn.transaction()?;
        for (path, meta) in batch {
            upsert(&tx, path, meta)?;
        }
        tx.commit()?;
    }

    let gone: Vec<&String> = known.keys().filter(|p| !seen.contains(*p)).collect();
    if !gone.is_empty() && res.missing_dirs.is_empty() {
        let tx = conn.transaction()?;
        for path in &gone {
            tx.execute("DELETE FROM library_files WHERE path = ?1", [path])?;
        }
        tx.commit()?;
        res.removed = gone.len();
    }
    Ok(res)
}

/// Calls `found` for every audio file below `dir`, skipping hidden folders.
fn walk(dir: &Path, found: &mut impl FnMut(PathBuf, fs::Metadata)) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else { continue };
        if meta.is_dir() {
            if !entry.file_name().to_string_lossy().starts_with('.') {
                walk(&path, found);
            }
        } else if meta.is_file() && AUDIO_SUFFIXES.contains(&extension(&path).as_str()) {
            found(path, meta);
        }
    }
}

/// Changes whenever the index changes, so callers can re-check only then.
pub fn generation(conn: &Connection) -> Result<(i64, Option<String>)> {
    Ok(
        conn.query_row("SELECT count(id), max(scanned_at) FROM library_files", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?,
    )
}

fn mix_norm(mix: &str) -> String {
    fold(&NEUTRAL_MIX.replace_all(mix, " "))
}

struct IndexedFile {
    artist: String,
    title: String,
    mix: String,
    duration_s: Option<f64>,
    path: String,
}

/// Finds a library file for a track: the same key, or a very close title and artist
/// with the same mix and length.
pub struct LibraryMatcher {
    by_key: HashMap<String, Vec<usize>>,
    rows: Vec<IndexedFile>,
}

impl LibraryMatcher {
    pub fn load(conn: &Connection) -> Result<LibraryMatcher> {
        let mut by_key: HashMap<String, Vec<usize>> = HashMap::new();
        let mut rows = Vec::new();
        let mut stmt = conn.prepare("SELECT key, duration_s, path FROM library_files ORDER BY id")?;
        let mut query = stmt.query([])?;
        while let Some(r) = query.next()? {
            let key: String = r.get(0)?;
            let mut parts = key.split('|').map(String::from);
            let (artist, title, mix) = (
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
                parts.next().unwrap_or_default(),
            );
            by_key.entry(key).or_default().push(rows.len());
            rows.push(IndexedFile {
                artist,
                title,
                mix: mix_norm(&mix),
                duration_s: r.get(1)?,
                path: r.get(2)?,
            });
        }
        Ok(LibraryMatcher { by_key, rows })
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The path of the library copy, if there is one.
    pub fn find(&self, artist: &str, title: &str, mix: Option<&str>, duration_s: Option<f64>) -> Option<String> {
        let close_in_length = |file: &IndexedFile, limit: f64| match (file.duration_s, duration_s) {
            (Some(a), Some(b)) if a != 0.0 && b != 0.0 => Some((a - b).abs() <= limit),
            _ => None, // one of the lengths is unknown
        };
        let key = track_key(artist, title, mix);
        for &i in self.by_key.get(&key).into_iter().flatten() {
            if close_in_length(&self.rows[i], 20.0).unwrap_or(true) {
                return Some(self.rows[i].path.clone());
            }
        }
        let mut parts = key.split('|');
        let (want_artist, want_title) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let want_mix = mix_norm(mix.unwrap_or(""));
        if want_title.is_empty() {
            return None;
        }
        for file in &self.rows {
            let title_score = ratio(want_title, &file.title);
            if title_score < 90.0 || file.mix != want_mix || token_set_ratio(&file.artist, want_artist) < 85.0 {
                continue;
            }
            match close_in_length(file, 5.0) {
                Some(true) => return Some(file.path.clone()),
                Some(false) => {}
                None if title_score >= 95.0 => return Some(file.path.clone()),
                None => {}
            }
        }
        None
    }
}

/// The `library_files` row for a path, if indexed (tests and the track page).
pub fn indexed_key(conn: &Connection, path: &Path) -> Result<Option<String>> {
    Ok(conn
        .query_row(
            "SELECT key FROM library_files WHERE path = ?1",
            [path.to_string_lossy()],
            |r| r.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::testutil::{self, flac};

    #[test]
    fn reads_codec_details_and_tags() {
        let dir = tempfile::tempdir().unwrap();
        let path = flac(
            &dir.path().join("x.flac"),
            &[("artist", "Kesta"), ("title", "Lowfield"), ("label", "Frostline")],
        );
        let info = read_audio(&path).unwrap();
        assert_eq!(
            (info.codec.as_str(), info.bit_depth, info.sample_rate),
            ("flac", Some(16), Some(44100))
        );
        assert_eq!(info.artist(), Some("Kesta"));
        assert_eq!(info.tags["label"], "Frostline");
        let wav = read_audio(&testutil::write(&dir.path().join("y.wav"), &testutil::minimal_wav())).unwrap();
        assert_eq!(
            (wav.codec.as_str(), wav.duration_s, wav.sample_rate),
            ("wav", Some(0.1), Some(44100))
        );
    }

    fn keys(conn: &Connection) -> Vec<String> {
        let mut keys: Vec<String> = conn
            .prepare("SELECT key FROM library_files")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        keys.sort();
        keys
    }

    #[test]
    fn scan_is_incremental_and_forgets_deleted_files() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Database::memory().unwrap();
        let (lib, extra) = (dir.path().join("lib"), dir.path().join("collection"));
        let a = flac(
            &lib.join("whatever.flac"),
            &[("artist", "Kesta"), ("title", "Lowfield (Fen Moss Remix)")],
        );
        flac(&extra.join("sub/Tomo Rell - Coldwater.flac"), &[]); // no tags: parsed from the name
        testutil::write(&extra.join("cover.jpg"), b"x");
        testutil::write(&extra.join(".hidden/Secret - Track.flac"), &testutil::minimal_flac());

        let dirs = [lib.clone(), extra.clone()];
        let r = scan(&mut conn, &dirs).unwrap();
        assert_eq!((r.files, r.added), (2, 2));
        assert_eq!(keys(&conn), ["kesta|lowfield|fen moss remix", "tomo rell|coldwater|"]);

        let r = scan(&mut conn, &dirs).unwrap();
        assert_eq!((r.added, r.updated, r.removed), (0, 0, 0));

        fs::remove_file(a).unwrap();
        assert_eq!(scan(&mut conn, &dirs).unwrap().removed, 1);
        // a folder that's missing (an unplugged drive) does not wipe its files from the index
        let r = scan(&mut conn, &[lib, extra.join("gone")]).unwrap();
        assert!(!r.missing_dirs.is_empty() && r.removed == 0);
    }

    #[test]
    fn matcher_exact_fuzzy_mix_and_length() {
        let dir = tempfile::tempdir().unwrap();
        let mut conn = Database::memory().unwrap();
        flac(
            &dir.path().join("lib/a.flac"),
            &[("artist", "Kesta"), ("title", "Lowfield (Original Mix)")],
        );
        flac(
            &dir.path().join("lib/b.flac"),
            &[
                ("artist", "Mara Lindqvist & Pell Marrow"),
                ("title", "Slowburn (Extended Mix)"),
            ],
        );
        scan(&mut conn, &[dir.path().join("lib")]).unwrap();
        let m = LibraryMatcher::load(&conn).unwrap();
        assert!(m.find("Kesta", "Lowfield", None, None).is_some()); // "Original Mix" is no mix
        assert!(m.find("KESTA", "Lowfield", None, Some(300.0)).is_some());
        assert!(m.find("Kesta", "Lowfield", Some("Fen Moss Remix"), None).is_none());
        assert!(m.find("Mara Lindqvist", "Slowburn", None, None).is_some()); // extended = original, extra artist
        assert!(
            m.find("Mara Lindqvist", "Slowbern", Some("Someone Remix"), None)
                .is_none()
        );
        assert!(m.find("Someone Else", "Slowburn", None, None).is_none());
    }
}
