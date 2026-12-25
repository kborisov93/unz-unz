//! One .m3u8 playlist per source, in the source's order, and one for each of the
//! user's own playlists (in a folder of their own), for Rekordbox or any player.
//!
//! Rekordbox: File > Import > Import Playlist, or drag the .m3u8 into the tree.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf};

use anyhow::Result;
use rusqlite::Connection;

use crate::library::UNSAFE;
use crate::own_playlists;

pub const PLAYLIST_DIR: &str = "_playlists";
/// In there: the user's own playlists.
pub const OWN_DIR: &str = "My playlists";
/// A comment in the files of own playlists. Only files with it are removed when a
/// playlist is gone: anything else in the folder isn't ours.
const OURS: &str = "#UNZ-UNZ:own playlist";

/// The playlist file of every source, by source id. Sources with the same name
/// ("Likes" on two sites) get their own: "Likes", "Likes (2)", oldest source first.
pub fn playlist_paths(library_dir: &Path, sources: &[(i64, Option<String>)]) -> HashMap<i64, PathBuf> {
    paths_in(&library_dir.join(PLAYLIST_DIR), sources)
}

fn paths_in(dir: &Path, sources: &[(i64, Option<String>)]) -> HashMap<i64, PathBuf> {
    let mut sources: Vec<_> = sources.iter().collect();
    sources.sort_by_key(|(id, _)| *id);
    // lowercase: on Windows and Macs "likes" and "Likes" are one file
    let key = |p: &Path| p.to_string_lossy().to_lowercase();
    // a name that is used as it is isn't given to a numbered one ("Likes (2)" can be a real name)
    let plain: Vec<PathBuf> = sources
        .iter()
        .map(|(id, name)| playlist_path(dir, *id, name.as_deref()))
        .collect();
    let mut used: HashSet<String> = HashSet::new();
    let mut out = HashMap::new();
    let mut again = Vec::new();
    for ((id, _), path) in sources.iter().zip(plain) {
        if used.insert(key(&path)) {
            out.insert(*id, path);
        } else {
            again.push((*id, path));
        }
    }
    for (id, path) in again {
        let stem = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
        let free = (2..)
            .map(|n| path.with_file_name(format!("{stem} ({n}).m3u8")))
            .find(|p| used.insert(key(p)))
            .expect("there is always a next number");
        out.insert(id, free);
    }
    out
}

fn playlist_path(dir: &Path, source_id: i64, name: Option<&str>) -> PathBuf {
    let fallback = format!("source {source_id}");
    let name = UNSAFE
        .replace_all(name.filter(|n| !n.is_empty()).unwrap_or(&fallback), "-")
        .to_string();
    let name: String = name.trim_matches(|c| c == ' ' || c == '.').chars().take(120).collect();
    let name = if name.is_empty() { fallback } else { name };
    dir.join(format!("{name}.m3u8"))
}

/// `path` relative to `base` ("../x/y.flac"), or absolute when that's impossible
/// (another drive on Windows).
fn relative_path(path: &Path, base: &Path) -> PathBuf {
    let (path_parts, base_parts): (Vec<Component>, Vec<Component>) =
        (path.components().collect(), base.components().collect());
    if path_parts.first() != base_parts.first() {
        return path.to_path_buf();
    }
    let common = path_parts.iter().zip(&base_parts).take_while(|(a, b)| a == b).count();
    let mut out = PathBuf::new();
    for _ in common..base_parts.len() {
        out.push("..");
    }
    for part in &path_parts[common..] {
        out.push(part);
    }
    out
}

/// Like Python's `Path.resolve()`: absolute, symlinks resolved as far as the path exists.
fn resolve(path: &Path) -> PathBuf {
    if let Ok(p) = dunce::canonicalize(path) {
        return p;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if parent != path => resolve(parent).join(name),
        _ => std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf()),
    }
}

/// The text of a source's playlist (paths relative to `out_dir` where possible) and its
/// number of entries.
pub fn render(conn: &Connection, source_id: i64, title: &str, out_dir: &Path) -> Result<(String, usize)> {
    let ids: Vec<i64> = conn
        .prepare(
            "SELECT track_id FROM source_items WHERE source_id = ?1 AND removed_at IS NULL AND track_id IS NOT NULL
             ORDER BY coalesce(position, 1000000), id",
        )?
        .query_map([source_id], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    render_tracks(conn, &ids, title, out_dir)
}

fn render_tracks(conn: &Connection, ids: &[i64], title: &str, out_dir: &Path) -> Result<(String, usize)> {
    let mut lines = vec!["#EXTM3U".to_string(), format!("#PLAYLIST:{title}")];
    let mut stmt =
        conn.prepare("SELECT artist, title, mix, local_path, file_duration_s, duration_s FROM tracks WHERE id = ?1")?;
    let out_dir = resolve(out_dir);
    let mut seen = HashSet::new();
    let mut n = 0;
    for id in ids {
        let mut rows = stmt.query([id])?;
        let Some(r) = rows.next()? else { continue };
        let local_path: Option<String> = r.get(3)?;
        let Some(local_path) = local_path.filter(|p| !p.is_empty() && Path::new(p).is_file()) else {
            continue;
        };
        if !seen.insert(*id) {
            continue;
        }
        let (artist, title, mix): (String, String, Option<String>) = (r.get(0)?, r.get(1)?, r.get(2)?);
        let duration: Option<f64> = [r.get::<_, Option<f64>>(4)?, r.get(5)?]
            .into_iter()
            .flatten()
            .find(|&d| d != 0.0);
        let duration = duration.map_or(-1, |d| d as i64);
        let mut label = format!("{artist} - {title}");
        if let Some(mix) = mix.filter(|m| !m.is_empty()) {
            label.push_str(&format!(" ({mix})"));
        }
        let reference = relative_path(&resolve(Path::new(&local_path)), &out_dir);
        lines.push(format!("#EXTINF:{duration},{label}"));
        lines.push(reference.to_string_lossy().replace('\\', "/"));
        n += 1;
    }
    Ok((lines.join("\n") + "\n", n))
}

/// (Re)writes the playlist of every source and every own one; only touches files whose
/// content changed.
pub fn write_all(conn: &Connection, library_dir: &Path) -> Result<Vec<(PathBuf, usize)>> {
    let sources: Vec<(i64, Option<String>, String)> = conn
        .prepare("SELECT id, name, url FROM sources ORDER BY id")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let names: Vec<(i64, Option<String>)> = sources.iter().map(|(id, name, _)| (*id, name.clone())).collect();
    let mut paths = playlist_paths(library_dir, &names);
    let mut out = Vec::new();
    for (id, name, url) in sources {
        let path = paths.remove(&id).expect("every source has a path");
        let title = name.filter(|n| !n.is_empty()).unwrap_or(url);
        let (text, n) = render(conn, id, &title, path.parent().unwrap())?;
        if n == 0 && !path.exists() {
            continue;
        }
        write(&path, &text, n)?;
        out.push((path, n));
    }
    out.extend(write_own(conn, &library_dir.join(PLAYLIST_DIR).join(OWN_DIR))?);
    Ok(out)
}

fn write(path: &Path, text: &str, n: usize) -> Result<()> {
    fs::create_dir_all(path.parent().unwrap())?;
    if fs::read_to_string(path).ok().as_deref() != Some(text) {
        fs::write(path, text)?;
        log::info!("playlist {}: {n} tracks", path.file_name().unwrap().to_string_lossy());
    }
    Ok(())
}

/// Writes the user's own playlists into `dir`, and removes the files of those that
/// were renamed or deleted.
fn write_own(conn: &Connection, dir: &Path) -> Result<Vec<(PathBuf, usize)>> {
    let lists = own_playlists::all(conn)?;
    let names: Vec<(i64, Option<String>)> = lists.iter().map(|p| (p.id, Some(p.name.clone()))).collect();
    let paths = paths_in(dir, &names);
    let mut out = Vec::new();
    for list in &lists {
        let path = &paths[&list.id];
        // one the user put there themselves stays
        if path.exists() && !is_ours(path) {
            log::warn!("{} isn't from unz-unz: left as it is", path.display());
            continue;
        }
        let (text, n) = render_tracks(conn, &list.tracks, &list.name, dir)?;
        write(path, &text.replacen('\n', &format!("\n{OURS}\n"), 1), n)?;
        out.push((path.clone(), n));
    }
    let keep: HashSet<String> = paths.values().map(|p| p.to_string_lossy().to_lowercase()).collect();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|e| e == "m3u8")
            && !keep.contains(&path.to_string_lossy().to_lowercase())
            && is_ours(&path)
        {
            fs::remove_file(&path)?;
        }
    }
    Ok(out)
}

fn is_ours(path: &Path) -> bool {
    fs::read_to_string(path).is_ok_and(|text| text.lines().nth(1) == Some(OURS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::testutil::{flac, rows};

    #[test]
    fn playlists_follow_the_source_order() {
        let dir = tempfile::tempdir().unwrap();
        let conn = Database::memory().unwrap();
        let lib = dir.path().join("lib");
        let f1 = flac(&lib.join("A - One.flac"), &[]);
        let f2 = flac(&dir.path().join("elsewhere/B - Two.flac"), &[]);
        let src = rows::source(&conn, "Likes");
        let t1 = rows::track(&conn, "A", "One", None, Some(61.0));
        let t2 = rows::track(&conn, "B", "Two", None, None);
        let t3 = rows::track(&conn, "C", "Three", None, None); // not downloaded: left out
        for (id, path) in [(t1, &f1), (t2, &f2)] {
            conn.execute(
                "UPDATE tracks SET status = 'imported', local_path = ?1 WHERE id = ?2",
                (path.to_str(), id),
            )
            .unwrap();
        }
        rows::item(&conn, src, t1, Some(2));
        rows::item(&conn, src, t2, Some(0));
        rows::item(&conn, src, t3, Some(1));
        let written = write_all(&conn, &lib).unwrap();
        assert_eq!(written.len(), 1);
        let (path, n) = &written[0];
        assert_eq!(*n, 2);
        assert_eq!(
            fs::read_to_string(path).unwrap().lines().collect::<Vec<_>>(),
            [
                "#EXTM3U",
                "#PLAYLIST:Likes",
                "#EXTINF:-1,B - Two",
                "../../elsewhere/B - Two.flac",
                "#EXTINF:61,A - One",
                "../A - One.flac"
            ]
        );
    }

    #[test]
    fn relative_paths() {
        assert_eq!(
            relative_path(Path::new("/m/lib/a.flac"), Path::new("/m/lib/_playlists")),
            Path::new("../a.flac")
        );
        assert_eq!(
            relative_path(Path::new("/x/b.flac"), Path::new("/m/lib/_playlists")),
            Path::new("../../../x/b.flac")
        );
    }

    #[test]
    fn sources_with_the_same_name_get_their_own_playlists() {
        let s = |id, name: &str| (id, Some(name.to_string()));
        let paths = playlist_paths(
            Path::new("/m"),
            &[
                s(4, "Likes (2)"),
                s(3, "likes"),
                s(1, "Likes"),
                s(2, "Likes"),
                (5, None),
            ],
        );
        let name = |id| paths[&id].file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name(1), "Likes.m3u8");
        assert_eq!(name(2), "Likes (3).m3u8"); // (2) is another source's real name
        assert_eq!(name(3), "likes (4).m3u8");
        assert_eq!(name(4), "Likes (2).m3u8");
        assert_eq!(name(5), "source 5.m3u8");
    }

    #[test]
    fn own_playlists_get_files_that_go_with_them() {
        let dir = tempfile::tempdir().unwrap();
        let conn = Database::memory().unwrap();
        let file = flac(&dir.path().join("A - One.flac"), &[]);
        let ids: Vec<i64> = ["One", "Two"].map(|t| rows::track(&conn, "A", t, None, None)).to_vec();
        conn.execute(
            "UPDATE tracks SET local_path = ?1 WHERE id = ?2",
            (file.to_str(), ids[0]),
        )
        .unwrap();
        let folder = dir.path().join(PLAYLIST_DIR).join(OWN_DIR);
        let list = own_playlists::create(&conn, "Fri/day").unwrap();
        own_playlists::add(&conn, list, &ids).unwrap();
        assert_eq!(
            write_all(&conn, dir.path()).unwrap(),
            [(folder.join("Fri-day.m3u8"), 1)]
        );
        let text = fs::read_to_string(folder.join("Fri-day.m3u8")).unwrap();
        assert_eq!(
            text.lines().collect::<Vec<_>>(),
            [
                "#EXTM3U",
                OURS,
                "#PLAYLIST:Fri/day",
                "#EXTINF:-1,A - One",
                "../../A - One.flac"
            ]
        );
        // renamed: the old file goes, one from somebody else stays
        let foreign = folder.join("mine.m3u8");
        fs::write(&foreign, "#EXTM3U\n").unwrap();
        own_playlists::rename(&conn, list, "Saturday").unwrap();
        write_all(&conn, dir.path()).unwrap();
        assert!(folder.join("Saturday.m3u8").exists() && !folder.join("Fri-day.m3u8").exists());
        own_playlists::rename(&conn, list, "mine").unwrap(); // a name that's taken there
        write_all(&conn, dir.path()).unwrap();
        assert_eq!(fs::read_to_string(&foreign).unwrap(), "#EXTM3U\n");
        own_playlists::delete(&conn, list).unwrap();
        write_all(&conn, dir.path()).unwrap();
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 1);
    }
}
