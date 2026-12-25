//! The user's own playlists, put together by hand like in Rekordbox: any track of
//! the library, in any order. (The lists that are followed on YouTube and so on are
//! `sources`; those are read-only here.)
//!
//! A playlist holds tracks, not files. So a track that isn't downloaded yet can be in
//! one: it's left out of exports until it's there. A file of the library that isn't a
//! track yet becomes one when it's added (`store::as_tracks`).

use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::db::{format_time, now};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnPlaylist {
    pub id: i64,
    pub name: String,
    /// Track ids, in order. A track is in a playlist once.
    pub tracks: Vec<i64>,
}

/// Every playlist, by name, with its tracks.
pub fn all(conn: &Connection) -> Result<Vec<OwnPlaylist>> {
    let mut lists: Vec<OwnPlaylist> = conn
        .prepare("SELECT id, name FROM playlists ORDER BY lower(name), id")?
        .query_map([], |r| {
            Ok(OwnPlaylist {
                id: r.get(0)?,
                name: r.get(1)?,
                tracks: Vec::new(),
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    for list in &mut lists {
        list.tracks = tracks(conn, list.id)?;
    }
    Ok(lists)
}

/// The track ids of a playlist, in order.
pub fn tracks(conn: &Connection, playlist: i64) -> Result<Vec<i64>> {
    Ok(conn
        .prepare_cached("SELECT track_id FROM playlist_tracks WHERE playlist_id = ?1 ORDER BY position")?
        .query_map([playlist], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// A name nobody uses yet: "Playlist 3".
pub fn free_name(conn: &Connection) -> Result<String> {
    let mut taken = conn.prepare("SELECT 1 FROM playlists WHERE lower(name) = lower(?1)")?;
    for n in 1.. {
        let name = format!("Playlist {n}");
        if !taken.exists([&name])? {
            return Ok(name);
        }
    }
    unreachable!("there is always a next number")
}

fn checked<'a>(conn: &Connection, name: &'a str, me: Option<i64>) -> Result<&'a str> {
    let name = name.trim();
    ensure!(!name.is_empty(), "The playlist needs a name.");
    let other: Option<i64> = conn
        .query_row("SELECT id FROM playlists WHERE lower(name) = lower(?1)", [name], |r| {
            r.get(0)
        })
        .optional()?;
    ensure!(
        other.is_none() || other == me,
        "There already is a playlist called \"{name}\"."
    );
    Ok(name)
}

pub fn create(conn: &Connection, name: &str) -> Result<i64> {
    let name = checked(conn, name, None)?;
    conn.execute(
        "INSERT INTO playlists (name, created_at) VALUES (?1, ?2)",
        params![name, format_time(now())],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn rename(conn: &Connection, playlist: i64, name: &str) -> Result<()> {
    let name = checked(conn, name, Some(playlist))?;
    conn.execute("UPDATE playlists SET name = ?1 WHERE id = ?2", params![name, playlist])?;
    Ok(())
}

/// Deletes the playlist; its tracks stay.
pub fn delete(conn: &Connection, playlist: i64) -> Result<()> {
    conn.execute("DELETE FROM playlist_tracks WHERE playlist_id = ?1", [playlist])?;
    conn.execute("DELETE FROM playlists WHERE id = ?1", [playlist])?;
    Ok(())
}

/// Puts tracks at the end; those already in it stay where they are. Returns how many
/// are new.
pub fn add(conn: &Connection, playlist: i64, track_ids: &[i64]) -> Result<usize> {
    let mut order = tracks(conn, playlist)?;
    let before = order.len();
    for id in track_ids {
        if !order.contains(id) {
            order.push(*id);
        }
    }
    set(conn, playlist, &order)?;
    Ok(order.len() - before)
}

pub fn remove(conn: &Connection, playlist: i64, track_ids: &[i64]) -> Result<()> {
    let mut order = tracks(conn, playlist)?;
    order.retain(|id| !track_ids.contains(id));
    set(conn, playlist, &order)
}

/// Moves a track to where `before` is (`None`: to the end).
pub fn move_before(conn: &Connection, playlist: i64, track_id: i64, before: Option<i64>) -> Result<()> {
    let mut order = tracks(conn, playlist)?;
    if before == Some(track_id) || !order.contains(&track_id) {
        return Ok(());
    }
    order.retain(|id| *id != track_id);
    let at = before
        .and_then(|b| order.iter().position(|id| *id == b))
        .unwrap_or(order.len());
    order.insert(at, track_id);
    set(conn, playlist, &order)
}

/// Makes these the playlist's tracks, in this order.
pub fn set(conn: &Connection, playlist: i64, track_ids: &[i64]) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    ensure!(
        tx.prepare("SELECT 1 FROM playlists WHERE id = ?1")?
            .exists([playlist])?,
        "This playlist was deleted."
    );
    tx.execute("DELETE FROM playlist_tracks WHERE playlist_id = ?1", [playlist])?;
    {
        let mut insert =
            tx.prepare("INSERT OR IGNORE INTO playlist_tracks (playlist_id, track_id, position) VALUES (?1, ?2, ?3)")?;
        for (i, id) in track_ids.iter().enumerate() {
            insert.execute(params![playlist, id, i as i64])?;
        }
    }
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::testutil::rows;

    #[test]
    fn a_playlist_is_put_together_and_reordered() -> Result<()> {
        let conn = Database::memory()?;
        let t: Vec<i64> = ["One", "Two", "Three", "Four"]
            .iter()
            .map(|title| rows::track(&conn, "Kesta", title, None, None))
            .collect();
        let list = create(&conn, " Friday ")?;
        assert_eq!(add(&conn, list, &[t[0], t[1], t[2]])?, 3);
        // again: nothing twice, and nothing moves
        assert_eq!(add(&conn, list, &[t[1], t[3]])?, 1);
        assert_eq!(tracks(&conn, list)?, t);
        move_before(&conn, list, t[3], Some(t[1]))?;
        assert_eq!(tracks(&conn, list)?, [t[0], t[3], t[1], t[2]]);
        move_before(&conn, list, t[0], None)?;
        assert_eq!(tracks(&conn, list)?, [t[3], t[1], t[2], t[0]]);
        remove(&conn, list, &[t[1], t[2]])?;
        assert_eq!(all(&conn)?[0].tracks, [t[3], t[0]]);
        assert_eq!(all(&conn)?[0].name, "Friday");
        delete(&conn, list)?;
        assert!(all(&conn)?.is_empty());
        assert!(add(&conn, list, &t).is_err());
        Ok(())
    }

    #[test]
    fn names_are_told_apart() -> Result<()> {
        let conn = Database::memory()?;
        assert_eq!(free_name(&conn)?, "Playlist 1");
        let one = create(&conn, "Playlist 1")?;
        assert_eq!(free_name(&conn)?, "Playlist 2");
        assert!(create(&conn, "playlist 1").is_err());
        assert!(create(&conn, "  ").is_err());
        rename(&conn, one, "PLAYLIST 1")?; // its own name, written differently
        assert_eq!(all(&conn)?[0].name, "PLAYLIST 1");
        Ok(())
    }
}
