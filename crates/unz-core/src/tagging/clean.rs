//! Tidier artist and title tags, and file names to match.
//!
//! Files from Soulseek arrive with whatever tags their uploader gave them:
//! "PREMIERE: Artist - Title [FREE DL]", "TITLE (ORIGINAL MIX)", a featured
//! artist in the title, the artist repeated in the title… This keeps one style:
//!
//! - artist: `Artist feat. Guest` (featured artists move from the title here);
//! - title: `Title (Someone Remix)`, without junk, catalog numbers or "(Original Mix)";
//! - ALL CAPS or all-lowercase titles get Title Case (artist names are left
//!   alone: "SOPHIE" or "deadmau5" are spelled that way on purpose);
//! - the file name: `Artist - Title (Mix).ext`, like new downloads.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use rusqlite::{Connection, params};

use super::{Changes, Field};
use crate::config::Settings;
use crate::library;
use crate::normalize::{FEAT_RE, fold, tidy_title};
use crate::quality;

/// Clean artist and title tags.
#[derive(Debug, Clone, PartialEq)]
pub struct Names {
    /// With "feat. …".
    pub artist: String,
    /// The title without the mix.
    pub title: String,
    pub mix: Option<String>,
}

impl Names {
    /// The title tag: `Title (Mix)`.
    pub fn full_title(&self) -> String {
        match &self.mix {
            Some(mix) => format!("{} ({mix})", self.title),
            None => self.title.clone(),
        }
    }
}

/// "feat. A & B" / "(ft. A)" → "A & B".
fn feat_names(found: &str) -> String {
    let inner = found.trim().trim_matches(['(', ')', '[', ']', ' ']);
    let inner = inner.trim_start_matches(|c: char| c.is_alphabetic()); // feat / ft / featuring
    inner.trim_start_matches(['.', ' ']).trim().to_string()
}

/// Title Case for text that is all upper or all lower case; other text is kept.
fn fix_case(text: &str) -> String {
    let letters: Vec<char> = text.chars().filter(|c| c.is_alphabetic()).collect();
    let words = text
        .split_whitespace()
        .filter(|w| w.chars().any(char::is_alphabetic))
        .count();
    let all_upper = letters.iter().all(|c| !c.is_lowercase()) && letters.len() >= 6 && words >= 2;
    // one lowercase word is usually a style ("alleswirdgut"); a lowercase sentence is laziness
    let all_lower = !letters.is_empty() && letters.iter().all(|c| !c.is_uppercase()) && words >= 2;
    if !(all_upper || all_lower) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut start = true;
    for c in text.chars() {
        if start && c.is_alphabetic() {
            out.extend(c.to_uppercase());
        } else {
            out.extend(c.to_lowercase());
        }
        // a new word starts after spaces, brackets and dashes, not after apostrophes ("Don't")
        start = c.is_whitespace() || matches!(c, '(' | '[' | '-' | '/');
    }
    // words that are usually written in capitals in DJ titles
    let fixes = [("Dj", "DJ"), ("Vip", "VIP"), ("Ep", "EP"), ("Lp", "LP"), ("Uk", "UK")];
    out.split(' ')
        .map(|w| {
            let bare = w.trim_matches(|c: char| !c.is_alphanumeric());
            match fixes.iter().find(|(from, _)| *from == bare) {
                Some((from, to)) => w.replacen(from, to, 1),
                None => w.to_string(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The clean form of an artist and title tag.
pub fn clean(artist: &str, title: &str) -> Names {
    let mut artist = artist.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut title = title.trim().to_string();
    // "Artist - Title" in the title tag (common in files tagged from YouTube)
    if !artist.is_empty()
        && let Some((head, rest)) = title.split_once(" - ")
        && fold(head) == fold(&artist)
    {
        title = rest.to_string();
    }
    // featured artists, from the title and the artist
    let mut guests: Vec<String> = Vec::new();
    for text in [&mut artist, &mut title] {
        let mut found = Vec::new();
        for m in FEAT_RE.find_iter(text) {
            found.push(feat_names(m.as_str()));
        }
        if !found.is_empty() {
            *text = FEAT_RE
                .replace_all(text, " ")
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
        }
        for name in found {
            if !name.is_empty() && !guests.iter().any(|g| fold(g) == fold(&name)) {
                guests.push(name);
            }
        }
    }
    let (title, mix) = tidy_title(&title);
    let title = fix_case(&title);
    let mix = mix.map(|m| fix_case(&m));
    let artist = artist.trim_end_matches([',', '&', ' ']).to_string();
    let artist = if guests.is_empty() {
        artist
    } else {
        format!("{artist} feat. {}", guests.join(", "))
    };
    Names { artist, title, mix }
}

/// What cleaning would change for one file.
#[derive(Debug, Clone, PartialEq)]
pub struct Proposal {
    pub track_id: Option<i64>,
    pub path: PathBuf,
    pub old_artist: String,
    pub old_title: String,
    pub names: Names,
    /// A new file name, if the current one doesn't match.
    pub new_name: Option<String>,
}

impl Proposal {
    pub fn changes_tags(&self) -> bool {
        self.names.artist != self.old_artist || self.names.full_title() != self.old_title
    }
}

/// The names a track's file should have. `track` is the track's artist, title
/// and mix: they came from the source (and your corrections), so they decide
/// the file name. The file's own tags are replaced only when they are empty or
/// messy (cleaning would change them); tidy tags that just spell things
/// differently are left alone. Returns `None` when there is nothing to change.
pub fn propose(path: &Path, track: (&str, &str, Option<&str>)) -> Result<Option<Proposal>> {
    let tags = super::read_fields(path)?;
    let get = |f: Field| tags.iter().find(|(k, _)| *k == f).map(|(_, v)| v.trim().to_string());
    let (old_artist, old_title) = (
        get(Field::Artist).unwrap_or_default(),
        get(Field::Title).unwrap_or_default(),
    );
    let (artist, title, mix) = track;
    let title = match mix.filter(|m| !m.is_empty()) {
        Some(m) => format!("{title} ({m})"),
        None => title.to_string(),
    };
    let names = clean(artist, &title);
    let tidy = clean(&old_artist, &old_title);
    // each tag on its own: a messy title doesn't make a fine artist tag wrong
    let artist_messy = old_artist.is_empty() || tidy.artist != old_artist;
    let title_messy = old_title.is_empty() || tidy.full_title() != old_title;
    let ext = path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let wanted = library::library_name(&names.artist, &names.title, names.mix.as_deref(), &ext);
    let current = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // "Name (2).flac" is the same name made unique: leave it
    let stem_of = |name: &str| {
        let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
        match stem.rsplit_once(" (") {
            Some((head, n)) if n.trim_end_matches(')').parse::<u32>().is_ok() => head.to_string(),
            _ => stem.to_string(),
        }
    };
    let new_name = (stem_of(&current) != stem_of(&wanted)).then_some(wanted);
    let proposal = Proposal {
        track_id: None,
        path: path.to_path_buf(),
        // tags that are fine stay as they are
        names: Names {
            artist: if artist_messy {
                names.artist.clone()
            } else {
                old_artist.clone()
            },
            title: if title_messy {
                names.title.clone()
            } else {
                old_title.clone()
            },
            mix: if title_messy { names.mix.clone() } else { None },
        },
        old_artist,
        old_title,
        new_name,
    };
    Ok((proposal.changes_tags() || proposal.new_name.is_some()).then_some(proposal))
}

/// Proposals for every downloaded track (files in the download folder only).
pub fn library_proposals(conn: &Connection, settings: &Settings) -> Result<Vec<Proposal>> {
    let mut stmt = conn.prepare(
        "SELECT id, artist, title, mix, local_path FROM tracks
         WHERE local_path IS NOT NULL AND kind != 'file' ORDER BY artist, title",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for (id, artist, title, mix, path) in rows {
        let path = PathBuf::from(path);
        if !path.exists() || !super::writable(settings, &path) {
            continue;
        }
        match propose(&path, (&artist, &title, mix.as_deref())) {
            Ok(Some(mut p)) => {
                p.track_id = Some(id);
                out.push(p);
            }
            Ok(None) => {}
            Err(e) => log::warn!("can't read tags of {}: {e:#}", path.display()),
        }
    }
    Ok(out)
}

/// Writes the clean tags and renames the file; the database follows the file.
/// Returns the file's path afterwards.
pub fn apply(conn: &Connection, settings: &Settings, p: &Proposal) -> Result<PathBuf> {
    anyhow::ensure!(
        super::writable(settings, &p.path),
        "{} is not in the download folder",
        p.path.display()
    );
    if p.changes_tags() {
        let changes = Changes {
            fields: vec![
                (Field::Artist, p.names.artist.clone()),
                (Field::Title, p.names.full_title()),
            ],
            cover: None,
        };
        super::write(&p.path, &changes, true)?;
    }
    let mut path = p.path.clone();
    if let Some(name) = &p.new_name {
        let target = new_path(&p.path, name)?;
        let old_canonical = dunce::canonicalize(&p.path)?;
        let old_spectrogram = quality::spectrogram_path(&settings.data_dir(), &old_canonical);
        let _writing = library::writing(); // no thread is tagging it meanwhile
        std::fs::rename(&p.path, &target)
            .with_context(|| format!("renaming {} to {}", p.path.display(), target.display()))?;
        let new_canonical = dunce::canonicalize(&target)?;
        moved(conn, &p.path, &old_canonical, &target, &new_canonical)?;
        if old_spectrogram.exists() {
            let _ = std::fs::rename(
                &old_spectrogram,
                quality::spectrogram_path(&settings.data_dir(), &target),
            );
        }
        path = target;
    }
    super::refresh(conn, &path)?;
    Ok(path)
}

/// `path` with a new file name, numbered if another file has that name already.
/// On Windows and Macs "artist.flac" and "Artist.flac" are the same file: when only
/// upper and lower case change, the name isn't taken, it's this file's own.
fn new_path(path: &Path, name: &str) -> Result<PathBuf> {
    let wanted = path.with_file_name(name);
    let own = match (dunce::canonicalize(path), dunce::canonicalize(&wanted)) {
        (Ok(old), Ok(new)) => old == new,
        _ => false, // free
    };
    if own { Ok(wanted) } else { library::unique_path(&wanted) }
}

/// Points every table at a file's new path.
fn moved(conn: &Connection, old: &Path, old_canonical: &Path, new: &Path, new_canonical: &Path) -> Result<()> {
    let (oc, nc) = (old_canonical.to_string_lossy(), new_canonical.to_string_lossy());
    conn.execute(
        "UPDATE OR REPLACE library_files SET path = ?2 WHERE path = ?1",
        params![oc, nc],
    )?;
    conn.execute(
        "UPDATE OR REPLACE file_analysis SET path = ?2 WHERE path = ?1",
        params![oc, nc],
    )?;
    // tracks keep the path the way they had it (relative or absolute)
    conn.execute(
        "UPDATE tracks SET local_path = ?3 WHERE local_path IN (?1, ?2)",
        params![old.to_string_lossy(), oc, new.to_string_lossy()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(artist: &str, title: &str, mix: Option<&str>) -> Names {
        Names {
            artist: artist.into(),
            title: title.into(),
            mix: mix.map(Into::into),
        }
    }

    #[test]
    fn cleans_typical_download_tags() {
        let cases = [
            (("Kesta", "Lowfield (Original Mix)"), names("Kesta", "Lowfield", None)),
            (
                ("Kesta", "PREMIERE: Lowfield [FREE DL]"),
                names("Kesta", "Lowfield", None),
            ),
            (
                ("Kesta", "Kesta - Lowfield (Fen Moss Remix)"),
                names("Kesta", "Lowfield", Some("Fen Moss Remix")),
            ),
            (
                ("Kesta", "Lowfield feat. Orrin Vale"),
                names("Kesta feat. Orrin Vale", "Lowfield", None),
            ),
            (
                ("Kesta ft. Orrin Vale", "Lowfield (feat. Orrin Vale) - Fen Moss Remix"),
                names("Kesta feat. Orrin Vale", "Lowfield", Some("Fen Moss Remix")),
            ),
            (
                ("KESTA", "LOWFIELD NIGHTS (DUB MIX)"),
                names("KESTA", "Lowfield Nights", Some("Dub Mix")),
            ),
            (("kesta", "lowfield vip"), names("kesta", "Lowfield VIP", None)),
            (("Kesta", "lowfield"), names("Kesta", "lowfield", None)),
            (("Kesta", "Don't Stop [FRST013]"), names("Kesta", "Don't Stop", None)),
            (("Kesta", "Rave In The UK"), names("Kesta", "Rave In The UK", None)),
        ];
        for ((artist, title), want) in cases {
            assert_eq!(clean(artist, title), want, "{artist} / {title}");
        }
        assert_eq!(names("A", "T", Some("M")).full_title(), "T (M)");
    }

    #[test]
    fn renames_and_moves_the_database_along() -> Result<()> {
        use crate::testutil::{self, rows as tdb};
        let dir = tempfile::tempdir()?;
        let conn = crate::db::Database::memory()?;
        let settings = Settings {
            library_dir: dir.path().join("library"),
            db_path: dir.path().join("unz.db"),
            ..Settings::default()
        };
        let path = testutil::flac(
            &settings.library_dir.join("download.flac"),
            &[("ARTIST", "Kesta"), ("TITLE", "Lowfield (Original Mix) [FREE DL]")],
        );
        let track = tdb::track(&conn, "Kesta", "Lowfield", None, None);
        conn.execute(
            "UPDATE tracks SET local_path = ?1 WHERE id = ?2",
            params![path.to_string_lossy(), track],
        )?;
        crate::library_index::add_file(&conn, &path)?;

        let proposals = library_proposals(&conn, &settings)?;
        assert_eq!(proposals.len(), 1);
        let p = &proposals[0];
        assert_eq!(p.names.full_title(), "Lowfield");
        assert_eq!(p.new_name.as_deref(), Some("Kesta - Lowfield.flac"));
        let new = apply(&conn, &settings, p)?;
        assert!(new.ends_with("Kesta - Lowfield.flac") && new.exists() && !path.exists());
        let local: String = conn.query_row("SELECT local_path FROM tracks WHERE id = ?1", [track], |r| r.get(0))?;
        assert_eq!(PathBuf::from(local), new);
        let indexed: i64 = conn.query_row(
            "SELECT COUNT(*) FROM library_files WHERE path = ?1",
            [dunce::canonicalize(&new)?.to_string_lossy()],
            |r| r.get(0),
        )?;
        assert_eq!(indexed, 1);
        assert!(super::super::read_fields(&new)?.contains(&(Field::Title, "Lowfield".into())));
        // nothing left to do
        assert!(library_proposals(&conn, &settings)?.is_empty());
        Ok(())
    }

    #[test]
    fn a_name_that_means_the_same_file_is_not_numbered() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = crate::testutil::write(&dir.path().join("kesta - low.flac"), b"x");
        let wanted = dir.path().join("Kesta - Low.flac");
        // Linux tells the two names apart: a link stands in for a disk that doesn't
        #[cfg(target_os = "linux")]
        std::os::unix::fs::symlink(&path, &wanted)?;
        assert_eq!(new_path(&path, "Kesta - Low.flac")?, wanted);
        // another file's name is taken
        crate::testutil::write(&dir.path().join("Other.flac"), b"y");
        assert_eq!(new_path(&path, "Other.flac")?, dir.path().join("Other (2).flac"));
        Ok(())
    }
}
