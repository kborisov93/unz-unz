//! Brings a source's current list into the database: new items become tracks
//! (or join an existing track with the same key), missing items are marked removed.

use std::collections::{HashMap, HashSet};

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, params};

use crate::config::BandcampSettings;
use crate::db::{format_time, now};
use crate::models::TrackStatus;
use crate::normalize::{Kind, parse};
use crate::sources::{Fetcher, YtDlp, fetcher_for};

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct SyncResult {
    pub source: String,
    pub listed: usize,
    pub new_items: usize,
    pub new_tracks: usize,
    pub skipped_sets: usize,
    pub reappeared: usize,
    pub removed: usize,
    /// New items whose details could not be fetched; retried next sync.
    pub unresolved: usize,
}

struct ExistingItem {
    id: i64,
    removed: bool,
}

/// Syncs one source with `fetcher`, in one transaction: if reading the list
/// fails, nothing changes.
pub fn sync_source(conn: &mut Connection, source_id: i64, fetcher: &dyn Fetcher) -> Result<SyncResult> {
    let (url, name): (String, Option<String>) =
        conn.query_row("SELECT url, name FROM sources WHERE id = ?1", [source_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    let mut existing: HashMap<String, ExistingItem> = HashMap::new();
    let mut with_meta: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, external_id, removed_at IS NOT NULL, meta IS NOT NULL FROM source_items WHERE source_id = ?1",
        )?;
        let mut rows = stmt.query([source_id])?;
        while let Some(r) = rows.next()? {
            let external_id: String = r.get(1)?;
            if r.get::<_, bool>(3)? {
                with_meta.insert(external_id.clone());
            }
            existing.insert(
                external_id,
                ExistingItem {
                    id: r.get(0)?,
                    removed: r.get(2)?,
                },
            );
        }
    }
    // items synced before metadata was kept are fetched in full once more, to fill it in
    let fetched = fetcher.fetch(&url, &with_meta)?;

    let tx = conn.transaction()?;
    let now = format_time(now());
    let mut name = name.filter(|n| !n.is_empty());
    if name.is_none() && fetched.name.is_some() {
        name = fetched.name.clone();
        tx.execute("UPDATE sources SET name = ?1 WHERE id = ?2", params![name, source_id])?;
    }
    let mut res = SyncResult {
        source: name.unwrap_or(url),
        listed: fetched.items.len(),
        ..Default::default()
    };
    let mut seen = HashSet::new();
    for (position, st) in fetched.items.iter().enumerate() {
        if !seen.insert(st.external_id.clone()) {
            continue; // listed twice (a playlist can hold the same video twice): the first place counts
        }
        let meta = serde_json::to_string(&st.meta)?;
        if let Some(item) = existing.get(&st.external_id) {
            tx.execute(
                "UPDATE source_items SET position = ?1 WHERE id = ?2",
                params![position as i64, item.id],
            )?;
            if st.resolved && st.raw_title.is_some() {
                tx.execute(
                    "UPDATE source_items SET meta = ?1, source_url = coalesce(?2, source_url) WHERE id = ?3",
                    params![meta, st.url, item.id],
                )?;
            }
            if item.removed {
                tx.execute("UPDATE source_items SET removed_at = NULL WHERE id = ?1", [item.id])?;
                res.reappeared += 1;
            }
            continue;
        }
        let Some(raw_title) = st.raw_title.as_deref().filter(|t| st.resolved && !t.is_empty()) else {
            res.unresolved += 1;
            continue;
        };

        let p = parse(
            raw_title,
            st.uploader.as_deref(),
            st.artist_hint.as_deref(),
            st.duration_s,
        );
        let key = p.key();
        let track_id: Option<i64> = tx
            .query_row("SELECT id FROM tracks WHERE key = ?1", [&key], |r| r.get(0))
            .optional()?;
        let track_id = match track_id {
            Some(id) => id,
            None => {
                let is_track = p.kind == Kind::Track;
                let status = if is_track {
                    TrackStatus::New
                } else {
                    TrackStatus::Ignored
                };
                tx.execute(
                    "INSERT INTO tracks (key, artist, title, mix, duration_s, artwork_url, kind, status, error,
                                         attempts, force_download, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, 0, ?10, ?10)",
                    params![
                        key,
                        p.artist,
                        p.title,
                        p.mix,
                        st.duration_s,
                        st.artwork_url,
                        p.kind.as_str(),
                        status.as_str(),
                        if is_track { None } else { p.reason.clone() },
                        now
                    ],
                )?;
                res.new_tracks += 1;
                if !is_track {
                    res.skipped_sets += 1;
                }
                tx.last_insert_rowid()
            }
        };
        tx.execute(
            "INSERT INTO source_items (source_id, track_id, external_id, source_url, raw_title, position, meta,
                                       added_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                source_id,
                track_id,
                st.external_id,
                st.url,
                raw_title,
                position as i64,
                meta,
                now
            ],
        )?;
        res.new_items += 1;
    }

    for (external_id, item) in &existing {
        if !seen.contains(external_id) && !item.removed {
            tx.execute(
                "UPDATE source_items SET removed_at = ?1 WHERE id = ?2",
                params![now, item.id],
            )?;
            res.removed += 1;
        }
    }
    tx.execute(
        "UPDATE sources SET last_synced_at = ?1 WHERE id = ?2",
        params![now, source_id],
    )?;
    tx.commit()?;
    Ok(res)
}

/// How syncing one source went.
#[derive(Debug, Clone)]
pub struct SourceOutcome {
    pub source_id: i64,
    pub label: String,
    pub result: Result<SyncResult, String>,
}

/// Syncs every enabled source (or just `only`), each on its own: one failing
/// source doesn't stop the others.
pub fn sync_all(
    conn: &mut Connection,
    only: Option<i64>,
    yt_dlp: &YtDlp,
    bandcamp: &BandcampSettings,
) -> Result<Vec<SourceOutcome>> {
    let sources: Vec<(i64, String, String)> = conn
        .prepare("SELECT id, kind, coalesce(nullif(name, ''), url) FROM sources WHERE (?1 IS NULL AND enabled = 1) OR id = ?1 ORDER BY id")?
        .query_map([only], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::new();
    for (id, kind, label) in sources {
        let result = crate::models::SourceKind::parse(&kind)
            .ok_or_else(|| anyhow::anyhow!("unknown source kind {kind}"))
            .and_then(|kind| fetcher_for(kind, yt_dlp, bandcamp))
            .and_then(|fetcher| sync_source(conn, id, fetcher.as_ref()));
        out.push(SourceOutcome {
            source_id: id,
            label: result.as_ref().map_or(label, |r| r.source.clone()),
            result: result.map_err(|e| format!("{e:#}")),
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;
    use crate::db::Database;
    use crate::sources::{FetchResult, SourceTrack};
    use crate::testutil::rows;

    /// Returns a fixed list; known items come back unresolved, like the real fetchers.
    struct FakeFetcher {
        items: Vec<SourceTrack>,
        known_seen: RefCell<Option<HashSet<String>>>,
    }

    impl FakeFetcher {
        fn new(items: Vec<SourceTrack>) -> Self {
            FakeFetcher {
                items,
                known_seen: RefCell::new(None),
            }
        }
    }

    impl Fetcher for FakeFetcher {
        fn fetch(&self, _url: &str, known: &HashSet<String>) -> Result<FetchResult> {
            *self.known_seen.borrow_mut() = Some(known.clone());
            let items = self
                .items
                .iter()
                .map(|i| {
                    if known.contains(&i.external_id) {
                        SourceTrack {
                            external_id: i.external_id.clone(),
                            url: i.url.clone(),
                            ..Default::default()
                        }
                    } else {
                        i.clone()
                    }
                })
                .collect();
            Ok(FetchResult {
                name: Some("My list".into()),
                items,
            })
        }
    }

    fn st(id: &str, title: &str, uploader: &str, duration: f64) -> SourceTrack {
        SourceTrack {
            external_id: id.into(),
            url: Some(format!("https://x/{id}")),
            raw_title: Some(title.into()),
            uploader: Some(uploader.into()),
            duration_s: Some(duration),
            resolved: true,
            ..Default::default()
        }
    }

    #[test]
    fn a_list_with_the_same_item_twice_syncs() {
        let mut conn = Database::memory().unwrap();
        let src = rows::source(&conn, "Twice");
        let fetcher = FakeFetcher::new(vec![
            st("y1", "Tomo Rell - Coldwater", "Uploader", 300.0),
            st("y2", "Kesta - Lowfield", "Uploader", 320.0),
            st("y1", "Tomo Rell - Coldwater", "Uploader", 300.0),
        ]);
        let r = sync_source(&mut conn, src, &fetcher).unwrap();
        assert_eq!((r.new_items, r.new_tracks), (2, 2));
        let position: i64 = conn
            .query_row("SELECT position FROM source_items WHERE external_id = 'y1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(position, 0, "the first place counts");
        // and again, with both already known
        let r = sync_source(&mut conn, src, &fetcher).unwrap();
        assert_eq!((r.new_items, r.removed), (0, 0));
    }

    #[test]
    fn creates_dedupes_ignores_sets_and_notices_removals() {
        let mut conn = Database::memory().unwrap();
        let yt = rows::source(&conn, "");
        let sc = rows::source(&conn, "Likes");
        conn.execute("UPDATE sources SET name = NULL WHERE id = ?1", [yt])
            .unwrap();

        let r = sync_source(
            &mut conn,
            yt,
            &FakeFetcher::new(vec![
                st("y1", "Tomo Rell - Coldwater (KESTA Edit) [Free DL]", "Uploader", 300.0),
                st("y2", "Some DJ live at Somewhere", "Uploader", 3600.0),
            ]),
        )
        .unwrap();
        assert_eq!((r.new_items, r.new_tracks, r.skipped_sets), (2, 2, 1));
        let name: String = conn
            .query_row("SELECT name FROM sources WHERE id = ?1", [yt], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "My list");

        // the same track from another source: a new item, no new track
        let r = sync_source(
            &mut conn,
            sc,
            &FakeFetcher::new(vec![st(
                "s1",
                "Premiere: Tomo Rell — Coldwater (KESTA Edit)",
                "label",
                300.0,
            )]),
        )
        .unwrap();
        assert_eq!((r.new_items, r.new_tracks), (1, 0));

        let (status, mix, items): (String, String, i64) = conn
            .query_row(
                "SELECT status, mix, (SELECT count(*) FROM source_items i WHERE i.track_id = t.id)
                 FROM tracks t WHERE title = 'Coldwater'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!((status.as_str(), mix.as_str(), items), ("new", "KESTA Edit", 2));
        let set: String = conn
            .query_row(
                "SELECT status FROM tracks WHERE title = 'Some DJ live at Somewhere'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(set, "ignored");

        // y2 left the playlist; y1 is still there and passed as known
        let f = FakeFetcher::new(vec![st("y1", "Tomo Rell - Coldwater (KESTA Edit)", "Uploader", 300.0)]);
        let r = sync_source(&mut conn, yt, &f).unwrap();
        assert_eq!(
            f.known_seen.borrow().clone().unwrap(),
            HashSet::from(["y1".to_string(), "y2".to_string()])
        );
        assert_eq!((r.new_items, r.removed), (0, 1));
        let removed: Option<String> = conn
            .query_row(
                "SELECT removed_at FROM source_items WHERE external_id = 'y2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(removed.is_some());

        // it comes back
        let r = sync_source(
            &mut conn,
            yt,
            &FakeFetcher::new(vec![
                st("y1", "Tomo Rell - Coldwater (KESTA Edit)", "Uploader", 300.0),
                st("y2", "Some DJ live at Somewhere", "Uploader", 3600.0),
            ]),
        )
        .unwrap();
        assert_eq!(r.reappeared, 1);
    }

    #[test]
    fn unresolved_new_items_wait_for_the_next_sync() {
        let mut conn = Database::memory().unwrap();
        let src = rows::source(&conn, "Likes");
        let mut item = st("s9", "", "", 0.0);
        item.raw_title = None;
        item.resolved = false;
        let r = sync_source(&mut conn, src, &FakeFetcher::new(vec![item])).unwrap();
        assert_eq!((r.unresolved, r.new_items), (1, 0));
    }
}
