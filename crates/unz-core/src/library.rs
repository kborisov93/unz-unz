//! Move finished downloads into the library and tag them.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard};
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use lofty::TextEncoding;
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::id3::v2::{CommentFrame, Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::iff::aiff::AiffFile;
use lofty::iff::wav::WavFile;
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::tag::VorbisComments;
use regex::Regex;

/// Characters Windows (and some players) don't allow in file names.
pub(crate) static UNSAFE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"[<>:"/\\|?*\x00-\x1f]"#).unwrap());
static SPACES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());

/// ("parent folder", "file name") of a Soulseek path like `@@abc\Music\Album\01 x.flac`.
pub fn remote_parts(remote_filename: &str) -> (String, String) {
    let path = remote_filename.replace('\\', "/");
    let parts: Vec<&str> = path.split('/').collect();
    let parent = if parts.len() > 1 { parts[parts.len() - 2] } else { "" };
    (parent.to_string(), parts[parts.len() - 1].to_string())
}

/// Where slskd saved a download: `<downloads>/<remote parent folder>/<file name>`,
/// else the newest file with that name anywhere below (preferring the right size).
///
/// The peer chose those names, so they're used only as plain names: a `..` or a
/// drive (`C:`) would point outside the downloads folder.
pub fn find_download(downloads_dir: &Path, remote_filename: &str, size: Option<u64>) -> Option<PathBuf> {
    let (parent, name) = remote_parts(remote_filename);
    if !plain_name(&name) {
        return None;
    }
    if plain_name(&parent) {
        let direct = downloads_dir.join(&parent).join(&name);
        if direct.is_file() {
            return Some(direct);
        }
    }
    let mut matches = Vec::new();
    find_named(downloads_dir, &name, &mut matches);
    if let Some(size) = size.filter(|&s| s > 0) {
        let sized: Vec<_> = matches.iter().filter(|(_, len, _)| *len == size).cloned().collect();
        if !sized.is_empty() {
            matches = sized;
        }
    }
    matches
        .into_iter()
        .max_by_key(|(_, _, modified)| *modified)
        .map(|(path, _, _)| path)
}

/// One ordinary file or folder name: not empty, `.`, `..`, a drive or a root.
fn plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(std::path::Component::Normal(_))) && parts.next().is_none()
}

/// Every file called `name` below `dir`, with its size and modification time.
fn find_named(dir: &Path, name: &str, out: &mut Vec<(PathBuf, u64, SystemTime)>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            find_named(&path, name, out);
        } else if meta.is_file() && entry.file_name().to_string_lossy() == name {
            out.push((path, meta.len(), meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)));
        }
    }
}

/// Held while a music file is written, moved or tagged; see [`writing`].
static WRITING: Mutex<()> = Mutex::new(());

/// Take this around any change to a music file. Several threads change them (the
/// analysis writes the tempo, the lookup lane a cover, you a tag), and tags are
/// read, changed and written back in place: two at once on the same file could
/// damage it. One writer at a time for the whole library is simple, and fast
/// enough: a write takes milliseconds, the analysis before it seconds.
pub fn writing() -> MutexGuard<'static, ()> {
    WRITING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Waits for a write in progress and lets no other start, for good: call it just
/// before the program ends with threads still running, so none is cut off in the
/// middle of a file.
pub fn no_more_writing() {
    std::mem::forget(writing());
}

/// "Artist - Title (Mix).ext", safe as a file name on every system.
pub fn library_name(artist: &str, title: &str, mix: Option<&str>, ext: &str) -> String {
    let mut base = format!("{artist} - {title}");
    if let Some(mix) = mix.filter(|m| !m.is_empty()) {
        base.push_str(&format!(" ({mix})"));
    }
    let base = UNSAFE.replace_all(&base, "-");
    let base = SPACES.replace_all(&base, " ");
    let base: String = base.trim_matches(|c| c == ' ' || c == '.').chars().take(180).collect();
    format!("{base}.{}", ext.to_lowercase().trim_start_matches('.'))
}

/// `path`, or `name (2).ext`, `name (3).ext`, ... if it's taken.
pub fn unique_path(path: &Path) -> Result<PathBuf> {
    if !path.exists() {
        return Ok(path.to_path_buf());
    }
    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
    let suffix = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for i in 2..1000 {
        let candidate = path.with_file_name(format!("{stem} ({i}){suffix}"));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    bail!("{} and 998 numbered copies already exist", path.display())
}

/// A source's folder: absolute, or inside the library (no `..` escapes).
pub fn folder_for(library_dir: &Path, folder: Option<&str>) -> PathBuf {
    let Some(folder) = folder.filter(|f| !f.is_empty()) else {
        return library_dir.to_path_buf();
    };
    let expanded = expand_home(folder);
    if expanded.is_absolute() {
        return expanded;
    }
    let mut out = library_dir.to_path_buf();
    for part in folder.split(['/', '\\']) {
        let part = UNSAFE.replace_all(part, "-");
        let part = part.trim_matches(|c| c == ' ' || c == '.');
        if !part.is_empty() {
            out.push(part);
        }
    }
    out
}

/// `~/x` -> the home folder's `x`.
pub fn expand_home(path: &str) -> PathBuf {
    match (
        path.strip_prefix("~/").or(path.strip_prefix("~\\")),
        std::env::home_dir(),
    ) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if path == "~" => std::env::home_dir().unwrap_or_default(),
        _ => PathBuf::from(path),
    }
}

/// What we write into a file we import.
pub struct TagInfo<'a> {
    pub artist: &'a str,
    pub title: &'a str,
    pub mix: Option<&'a str>,
    pub source_urls: &'a [String],
    pub track_id: i64,
}

/// Moves a finished download into `library_dir` under a clean name, tags it, and
/// returns the new path.
pub fn import_file(src: &Path, library_dir: &Path, info: &TagInfo) -> Result<PathBuf> {
    let _writing = writing();
    fs::create_dir_all(library_dir).with_context(|| format!("creating {}", library_dir.display()))?;
    let ext = src
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dest = unique_path(&library_dir.join(library_name(info.artist, info.title, info.mix, &ext)))?;
    move_file(src, &dest)?;
    if let Some(parent) = src.parent() {
        let _ = fs::remove_dir(parent); // tidy the folder slskd made; fails harmlessly if not empty
    }
    if let Err(e) = write_tags(&dest, info) {
        // a tagging problem must not lose the file
        log::warn!("could not tag {}: {e:#}", dest.display());
    }
    Ok(dest)
}

/// `rename`, or copy + delete when the library is on another drive.
fn move_file(src: &Path, dest: &Path) -> Result<()> {
    if fs::rename(src, dest).is_ok() {
        return Ok(());
    }
    if let Err(e) = fs::copy(src, dest) {
        let _ = fs::remove_file(dest); // half a file (the disk is full?): it's tried again later
        return Err(e).with_context(|| format!("copying {} to {}", src.display(), dest.display()));
    }
    fs::remove_file(src).with_context(|| format!("removing {}", src.display()))?;
    Ok(())
}

/// Keeps the file's own tags; fills in artist and title only when missing; always
/// records where the track came from (UNZ_SOURCE, UNZ_TRACK_ID, and the comment if empty).
pub fn write_tags(path: &Path, info: &TagInfo) -> Result<()> {
    let full_title = match info.mix.filter(|m| !m.is_empty()) {
        Some(mix) => format!("{} ({mix})", info.title),
        None => info.title.to_string(),
    };
    let source = info.source_urls.join(" ");
    let track_id = info.track_id.to_string();
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();

    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let options = ParseOptions::new();
    let write = WriteOptions::default();
    match ext.as_str() {
        "flac" => {
            let mut flac = FlacFile::read_from(&mut file, options)?;
            let mut tag = flac.vorbis_comments_mut().map(std::mem::take).unwrap_or_default();
            tag_vorbis(&mut tag, info.artist, &full_title, &source, &track_id);
            flac.set_vorbis_comments(tag);
            drop(file);
            flac.save_to_path(path, write)?;
        }
        "mp3" => {
            let mut mp3 = MpegFile::read_from(&mut file, options)?;
            let mut tag = mp3.id3v2_mut().map(std::mem::take).unwrap_or_default();
            tag_id3(&mut tag, info.artist, &full_title, &source, &track_id);
            mp3.set_id3v2(tag);
            drop(file);
            mp3.save_to_path(path, write)?;
        }
        // an ID3 chunk, which is what Rekordbox reads in AIFF and WAV
        "aiff" | "aif" => {
            let mut aiff = AiffFile::read_from(&mut file, options)?;
            let mut tag = aiff.id3v2_mut().map(std::mem::take).unwrap_or_default();
            tag_id3(&mut tag, info.artist, &full_title, &source, &track_id);
            aiff.set_id3v2(tag);
            drop(file);
            aiff.save_to_path(path, write)?;
        }
        "wav" => {
            let mut wav = WavFile::read_from(&mut file, options)?;
            let mut tag = wav.id3v2_mut().map(std::mem::take).unwrap_or_default();
            tag_id3(&mut tag, info.artist, &full_title, &source, &track_id);
            wav.set_id3v2(tag);
            drop(file);
            wav.save_to_path(path, write)?;
        }
        "m4a" => {
            let mut mp4 = Mp4File::read_from(&mut file, options)?;
            let mut tag = mp4.ilst_mut().map(std::mem::take).unwrap_or_default();
            tag_mp4(&mut tag, info.artist, &full_title, &source, &track_id);
            mp4.set_ilst(tag);
            drop(file);
            mp4.save_to_path(path, write)?;
        }
        _ => {} // other formats keep their tags as they are
    }
    Ok(())
}

fn tag_vorbis(tag: &mut VorbisComments, artist: &str, title: &str, source: &str, track_id: &str) {
    let empty = |tag: &VorbisComments, key: &str| tag.get(key).is_none_or(str::is_empty);
    if empty(tag, "ARTIST") {
        tag.insert("ARTIST".into(), artist.into());
    }
    if empty(tag, "TITLE") {
        tag.insert("TITLE".into(), title.into());
    }
    tag.insert("UNZ_SOURCE".into(), source.into());
    tag.insert("UNZ_TRACK_ID".into(), track_id.into());
    if empty(tag, "COMMENT") {
        tag.insert("COMMENT".into(), source.into());
    }
}

fn tag_id3(tag: &mut Id3v2Tag, artist: &str, title: &str, source: &str, track_id: &str) {
    for (id, value) in [("TPE1", artist), ("TIT2", title)] {
        let id = FrameId::new(id).unwrap();
        if tag.get_text(&id).is_none_or(str::is_empty) {
            tag.insert(Frame::Text(TextInformationFrame::new(
                id,
                TextEncoding::UTF8,
                value.to_string(),
            )));
        }
    }
    tag.insert_user_text("UNZ_SOURCE".into(), source.into());
    tag.insert_user_text("UNZ_TRACK_ID".into(), track_id.into());
    if tag.comments().next().is_none() {
        let comment = CommentFrame::new(TextEncoding::UTF8, *b"eng", String::new(), source.to_string());
        tag.insert(Frame::Comment(comment));
    }
}

fn tag_mp4(tag: &mut Ilst, artist: &str, title: &str, source: &str, track_id: &str) {
    for (fourcc, value) in [(*b"\xa9ART", artist), (*b"\xa9nam", title), (*b"\xa9cmt", source)] {
        let ident = AtomIdent::Fourcc(fourcc);
        if tag.get(&ident).is_none() {
            tag.insert(Atom::new(ident, AtomData::UTF8(value.into())));
        }
    }
    for (name, value) in [("UNZ_SOURCE", source), ("UNZ_TRACK_ID", track_id)] {
        let ident = AtomIdent::Freeform {
            mean: "com.apple.iTunes".into(),
            name: name.into(),
        };
        tag.replace_atom(Atom::new(ident, AtomData::UTF8(value.into())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library_index::read_audio;
    use crate::testutil::{self, flac};

    #[test]
    fn names_and_paths() {
        assert_eq!(
            remote_parts("@@abc\\Music\\Album\\01 x.flac"),
            ("Album".into(), "01 x.flac".into())
        );
        assert_eq!(remote_parts("x.flac"), ("".into(), "x.flac".into()));
        assert_eq!(
            library_name("A/C", "T: 1?", Some("B  Remix"), ".FLAC"),
            "A-C - T- 1- (B Remix).flac"
        );
        assert_eq!(library_name("A", "T.", None, "mp3"), "A - T.mp3");
        let lib = Path::new("/music");
        assert_eq!(folder_for(lib, None), lib);
        assert_eq!(folder_for(lib, Some("/elsewhere/x")), Path::new("/elsewhere/x"));
        assert_eq!(
            folder_for(lib, Some("Techno\\..\\Deep: House/")),
            Path::new("/music/Techno/Deep- House")
        );
    }

    #[test]
    fn unique_paths_count_up() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("A - B.flac");
        assert_eq!(unique_path(&path).unwrap(), path);
        fs::write(&path, b"").unwrap();
        fs::write(dir.path().join("A - B (2).flac"), b"").unwrap();
        assert_eq!(unique_path(&path).unwrap(), dir.path().join("A - B (3).flac"));
    }

    #[test]
    fn downloads_are_found_where_slskd_puts_them_or_by_name() {
        let dir = tempfile::tempdir().unwrap();
        let direct = testutil::write(&dir.path().join("Album/01 x.flac"), b"12345");
        assert_eq!(
            find_download(dir.path(), "@@a\\Music\\Album\\01 x.flac", None),
            Some(direct)
        );
        let other = testutil::write(&dir.path().join("Other (1)/02 y.flac"), b"123");
        testutil::write(&dir.path().join("Wrong/02 y.flac"), b"1");
        assert_eq!(
            find_download(dir.path(), "@@a\\Music\\Gone\\02 y.flac", Some(3)),
            Some(other)
        );
        assert_eq!(find_download(dir.path(), "@@a\\nothing.flac", None), None);
    }

    #[test]
    fn a_peers_folder_names_never_lead_out_of_the_downloads() {
        let root = tempfile::tempdir().unwrap();
        let downloads = root.path().join("downloads");
        fs::create_dir_all(&downloads).unwrap();
        testutil::write(&root.path().join("secret.flac"), b"not a download");
        assert_eq!(find_download(&downloads, "@@a\\..\\secret.flac", None), None);
        assert_eq!(find_download(&downloads, "@@a\\Music\\..", None), None);
        assert_eq!(find_download(&downloads, "@@a\\Music\\.", None), None);
        // a file at the top of the downloads is still found
        let top = testutil::write(&downloads.join("x.flac"), b"1");
        assert_eq!(find_download(&downloads, "x.flac", None), Some(top));
        assert!(plain_name("Album (2004)") && !plain_name("") && !plain_name(".."));
    }

    fn info() -> TagInfo<'static> {
        static URLS: LazyLock<Vec<String>> =
            LazyLock::new(|| vec!["https://example.com/a".into(), "https://example.com/b".into()]);
        TagInfo {
            artist: "Kesta",
            title: "Lowfield",
            mix: Some("Fen Moss Remix"),
            source_urls: &URLS,
            track_id: 7,
        }
    }

    #[test]
    fn import_moves_renames_and_tags_every_format() {
        let dir = tempfile::tempdir().unwrap();
        let lib = dir.path().join("lib");
        let files = [
            ("flac", testutil::minimal_flac()),
            ("mp3", testutil::minimal_mp3()),
            ("wav", testutil::minimal_wav()),
            ("aiff", testutil::minimal_aiff()),
        ];
        for (ext, bytes) in files {
            let src = testutil::write(&dir.path().join(format!("dl/{ext}/02 x.{ext}")), &bytes);
            let dest = import_file(&src, &lib, &info()).unwrap();
            assert_eq!(dest, lib.join(format!("Kesta - Lowfield (Fen Moss Remix).{ext}")));
            assert!(
                !src.exists() && !src.parent().unwrap().exists(),
                "{ext}: the download folder is tidied"
            );
            let read = read_audio(&dest).unwrap_or_else(|| panic!("{ext}: unreadable after tagging"));
            let tags = &read.tags;
            assert_eq!(read.artist(), Some("Kesta"), "{ext}: {tags:?}");
            assert_eq!(read.title(), Some("Lowfield (Fen Moss Remix)"), "{ext}");
            assert_eq!(
                tags["unz_source"], "https://example.com/a https://example.com/b",
                "{ext}"
            );
            assert_eq!(tags["unz_track_id"], "7", "{ext}");
            assert_eq!(tags["comment"], "https://example.com/a https://example.com/b", "{ext}");
        }
    }

    #[test]
    fn existing_tags_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        let path = flac(
            &dir.path().join("x.flac"),
            &[("artist", "Real Artist"), ("label", "Frostline"), ("comment", "mine")],
        );
        write_tags(&path, &info()).unwrap();
        let tags = read_audio(&path).unwrap().tags;
        assert_eq!(
            (tags["artist"].as_str(), tags["title"].as_str()),
            ("Real Artist", "Lowfield (Fen Moss Remix)")
        );
        assert_eq!(
            (tags["label"].as_str(), tags["comment"].as_str()),
            ("Frostline", "mine")
        );
        assert_eq!(tags["unz_track_id"], "7");
    }

    /// Writes one tagged file per format to $UNZ_SAMPLES_DIR, to check them with
    /// other programs (Rekordbox, a tag editor). Run with `--ignored`.
    #[test]
    #[ignore]
    fn write_samples() {
        let Ok(out) = std::env::var("UNZ_SAMPLES_DIR") else {
            return;
        };
        let out = Path::new(&out);
        for (ext, bytes) in [
            ("flac", testutil::minimal_flac()),
            ("mp3", testutil::minimal_mp3()),
            ("wav", testutil::minimal_wav()),
            ("aiff", testutil::minimal_aiff()),
        ] {
            let path = testutil::write(&out.join(format!("sample.{ext}")), &bytes);
            write_tags(&path, &info()).unwrap();
        }
    }
}
