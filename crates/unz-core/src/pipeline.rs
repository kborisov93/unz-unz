//! The track lifecycle: search -> pick -> download -> import.
//!
//! ```text
//! new / not_found (retry due) --search--> matched | needs_review | not_found
//! matched --start_downloads--> downloading --poll--> imported
//!                                          \-> (failed) next candidate, else needs_review / not_found
//! needs_review --pick (in the app)--> downloading
//! ```
//!
//! An imported file that sounds worse than it should (see `quality::Grade`) stays
//! in, and the track's `quality_search` becomes "upgrading": the other candidates
//! are downloaded one by one, and one that sounds better replaces the file. When
//! none are left it is "exhausted"; an audible one is then flagged and kept off
//! USB sticks until accepted. "recheck" asks for a fresh search first.
//!
//! No transaction is held across a network call, so the app and the `unz`
//! command can share the SQLite file while this runs.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::{NaiveDateTime, TimeDelta};
use rusqlite::{Connection, OptionalExtension, params};

use crate::config::Settings;
use crate::db::{format_time, now, parse_time};
use crate::library::{TagInfo, find_download, folder_for, import_file};
use crate::library_index::{self, LibraryMatcher, read_audio};
use crate::matcher::{Formats, Want, build_queries, rank};
use crate::models::{DownloadState, TrackStatus};
use crate::playlists;
use crate::quality;
use crate::slskd::{SearchFile, SearchLimits, SearchResponse, SlskdClient, Transfer};

/// What the pipeline needs from Soulseek. `SlskdClient` is the real one; the
/// tests use a fake that answers from a script.
pub trait Soulseek {
    fn search(&self, text: &str, limits: &SearchLimits) -> Result<Vec<SearchResponse>>;
    fn enqueue_download(&self, username: &str, filename: &str, size: i64) -> Result<()>;
    fn downloads(&self) -> Result<Vec<Transfer>>;
    fn cancel_download(&self, username: &str, transfer_id: &str) -> Result<()>;
    /// Can peers be reached at all? Asked when a request to one fails.
    fn online(&self) -> bool;
}

impl Soulseek for SlskdClient {
    fn search(&self, text: &str, limits: &SearchLimits) -> Result<Vec<SearchResponse>> {
        SlskdClient::search(self, text, limits)
    }
    fn enqueue_download(&self, username: &str, filename: &str, size: i64) -> Result<()> {
        SlskdClient::enqueue_download(self, username, &[(filename.to_string(), size)]).map(drop)
    }
    fn downloads(&self) -> Result<Vec<Transfer>> {
        SlskdClient::downloads(self, None)
    }
    fn cancel_download(&self, username: &str, transfer_id: &str) -> Result<()> {
        SlskdClient::cancel_download(self, username, transfer_id, true)
    }
    fn online(&self) -> bool {
        SlskdClient::online(self)
    }
}

/// Statuses where finding the track in the library makes searching or downloading it pointless.
const CHECK_LIBRARY: [TrackStatus; 5] = [
    TrackStatus::New,
    TrackStatus::NotFound,
    TrackStatus::Failed,
    TrackStatus::NeedsReview,
    TrackStatus::Matched,
];

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PollResult {
    pub active: usize,
    pub imported: usize,
    pub failed: usize,
}

/// A track to look for in the library.
struct WantedTrack {
    id: i64,
    artist: String,
    title: String,
    mix: Option<String>,
    duration_s: Option<f64>,
}

/// One scored file, kept after its search response is gone.
#[derive(Debug, Clone)]
struct Found {
    username: String,
    free_slot: bool,
    queue: i64,
    speed: i64,
    file: SearchFile,
    ext: String,
    score: f64,
    reject: Option<String>,
    detail: String,
    query: String,
}

impl Found {
    fn ok(&self) -> bool {
        self.reject.is_none()
    }
    fn key(&self) -> (String, String) {
        (self.username.clone(), self.file.filename.clone())
    }
}

pub struct Pipeline<S: Soulseek> {
    conn: Connection,
    client: S,
    pub settings: Settings,
    /// Waits between searches. The worker passes one that wakes up early when it's told to stop.
    sleep: Box<dyn Fn(Duration) + Send>,
    /// True once the app is closing: no new search is started then.
    stopped: Box<dyn Fn() -> bool + Send>,
    lib_generation: Option<(i64, Option<String>)>,
    lib_checked: HashSet<i64>,
    pub playlists_dirty: bool,
}

fn sql_list(statuses: &[TrackStatus]) -> String {
    statuses
        .iter()
        .map(|s| format!("'{}'", s.as_str()))
        .collect::<Vec<_>>()
        .join(", ")
}

fn short_name(remote: &str) -> String {
    remote.rsplit(['\\', '/']).next().unwrap_or(remote).to_string()
}

impl<S: Soulseek> Pipeline<S> {
    pub fn new(conn: Connection, client: S, settings: Settings) -> Self {
        Pipeline {
            conn,
            client,
            settings,
            sleep: Box::new(std::thread::sleep),
            stopped: Box::new(|| false),
            lib_generation: None,
            lib_checked: HashSet::new(),
            playlists_dirty: false,
        }
    }

    pub fn with_sleep(mut self, sleep: impl Fn(Duration) + Send + 'static) -> Self {
        self.sleep = Box::new(sleep);
        self
    }

    pub fn with_stop(mut self, stopped: impl Fn() -> bool + Send + 'static) -> Self {
        self.stopped = Box::new(stopped);
        self
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn conn_mut(&mut self) -> &mut Connection {
        &mut self.conn
    }

    pub fn client(&self) -> &S {
        &self.client
    }

    // ---------------------------------------------------------------- library

    /// Sets tracks that are already in the library (or a scan folder) to in_library.
    /// Each track is checked once per library change, so this is cheap to call often.
    pub fn mark_in_library(&mut self, track_ids: Option<&[i64]>) -> Result<usize> {
        if !self.settings.library.skip_existing {
            return Ok(0);
        }
        let generation = library_index::generation(&self.conn)?;
        if self.lib_generation.as_ref() != Some(&generation) {
            self.lib_generation = Some(generation.clone());
            self.lib_checked.clear();
        }
        if generation.0 == 0 {
            return Ok(0);
        }
        let sql = format!(
            "SELECT id, artist, title, mix, duration_s FROM tracks
             WHERE status IN ({}) AND force_download = 0 ORDER BY id",
            sql_list(&CHECK_LIBRARY)
        );
        let todo: Vec<WantedTrack> = self
            .conn
            .prepare(&sql)?
            .query_map([], |r| {
                Ok(WantedTrack {
                    id: r.get(0)?,
                    artist: r.get(1)?,
                    title: r.get(2)?,
                    mix: r.get(3)?,
                    duration_s: r.get(4)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
            .into_iter()
            .filter(|t| track_ids.is_none_or(|ids| ids.contains(&t.id)) && !self.lib_checked.contains(&t.id))
            .collect();
        if todo.is_empty() {
            return Ok(0);
        }
        let matcher = LibraryMatcher::load(&self.conn)?;
        let mut marked = 0;
        for WantedTrack {
            id,
            artist,
            title,
            mix,
            duration_s,
        } in todo
        {
            self.lib_checked.insert(id);
            if let Some(path) = matcher.find(&artist, &title, mix.as_deref(), duration_s) {
                self.conn.execute(
                    "UPDATE tracks SET status = 'in_library', local_path = ?1, error = NULL, updated_at = ?2
                     WHERE id = ?3",
                    params![path, format_time(now()), id],
                )?;
                marked += 1;
                log::info!("already in library: {artist} - {title}");
            }
        }
        if marked > 0 {
            self.playlists_dirty = true;
        }
        Ok(marked)
    }

    pub fn write_playlists(&mut self) -> Result<()> {
        if self.settings.library.write_playlists {
            playlists::write_all(&self.conn, &self.settings.library_dir)?;
        }
        self.playlists_dirty = false;
        Ok(())
    }

    // ----------------------------------------------------------------- search

    /// (searches in the last 24 hours, time of the last search)
    pub fn search_history(&self) -> Result<(u32, Option<NaiveDateTime>)> {
        let since = format_time(now() - TimeDelta::days(1));
        let (count, last): (u32, Option<String>) = self.conn.query_row(
            "SELECT (SELECT count(*) FROM search_log WHERE created_at >= ?1), (SELECT max(created_at) FROM search_log)",
            [since],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        Ok((count, last.as_deref().and_then(parse_time)))
    }

    /// `None` if the daily cap is reached, else how long to wait before the next search.
    pub fn time_until_search_allowed(&self) -> Result<Option<Duration>> {
        let (count, last) = self.search_history()?;
        if count >= self.settings.search.daily_cap {
            return Ok(None);
        }
        let Some(last) = last else {
            return Ok(Some(Duration::ZERO));
        };
        let since = (now() - last).as_seconds_f64();
        Ok(Some(Duration::from_secs_f64(
            (self.settings.search.min_gap_s - since).max(0.0),
        )))
    }

    /// Waits for the minimum gap between searches; refuses past the daily cap.
    fn search_gate(&self) -> Result<()> {
        match self.time_until_search_allowed()? {
            None => bail!("daily search cap reached ({}/24h)", self.settings.search.daily_cap),
            Some(wait) if !wait.is_zero() => (self.sleep)(wait),
            Some(_) => {}
        }
        Ok(())
    }

    /// Tracks waiting for a search: new ones, and failed ones whose retry is due.
    pub fn due_track_ids(&self, limit: Option<usize>) -> Result<Vec<i64>> {
        let sql = format!(
            "SELECT id FROM tracks
             WHERE status = 'new'
                OR (status IN ('not_found', 'failed') AND (next_attempt_at IS NULL OR next_attempt_at <= ?1))
             ORDER BY attempts, created_at LIMIT {}",
            limit.map_or(-1, |l| l as i64)
        );
        Ok(self
            .conn
            .prepare(&sql)?
            .query_map([format_time(now())], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Puts tracks left as "searching" back in the queue. A search only ends up
    /// like that when the app was closed in the middle of it, so call this at start,
    /// while no search can be running. Returns how many tracks it found.
    pub fn recover_interrupted_searches(&self) -> Result<usize> {
        Ok(self.conn.execute(
            "UPDATE tracks SET status = CASE WHEN attempts = 0 THEN 'new' ELSE 'not_found' END,
                 next_attempt_at = NULL, updated_at = ?1
             WHERE status = 'searching'",
            [format_time(now())],
        )?)
    }

    /// Searches Soulseek for one track, scores what comes back, keeps the best
    /// files as candidates, and returns the track's new status.
    pub fn search_track(&mut self, track_id: i64) -> Result<TrackStatus> {
        let (want, search_override) = self
            .conn
            .query_row(
                "SELECT artist, title, mix, duration_s, search_override FROM tracks WHERE id = ?1",
                [track_id],
                |r| {
                    let want = Want {
                        artist: r.get(0)?,
                        title: r.get(1)?,
                        mix: r.get(2)?,
                        duration_s: r.get(3)?,
                    };
                    Ok((want, r.get::<_, Option<String>>(4)?))
                },
            )
            .optional()?
            .with_context(|| format!("no track {track_id}"))?;
        let queries = build_queries(&want, search_override.as_deref());
        self.set_status(track_id, TrackStatus::Searching)?;
        let failed: HashSet<(String, String)> = self
            .conn
            .prepare("SELECT username, filename FROM candidates WHERE track_id = ?1 AND failed = 1")?
            .query_map([track_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;

        match self.run_queries(track_id, &want, &queries, &failed) {
            Ok(found) => self.store_candidates(track_id, found, &failed),
            Err(e) => {
                // don't leave it stuck in "searching"
                self.conn.execute(
                    "UPDATE tracks SET status = CASE WHEN attempts = 0 THEN 'new' ELSE 'not_found' END,
                         updated_at = ?1
                     WHERE id = ?2 AND status = 'searching'",
                    params![format_time(now()), track_id],
                )?;
                Err(e)
            }
        }
    }

    /// Runs the queries from most to least specific, stopping once a file scores
    /// high enough. Returns the best score per file, in the order first seen.
    fn run_queries(
        &self,
        track_id: i64,
        want: &Want,
        queries: &[String],
        failed: &HashSet<(String, String)>,
    ) -> Result<Vec<Found>> {
        let s = &self.settings;
        let limits = SearchLimits {
            timeout_s: s.search.timeout_s.into(),
            response_limit: s.search.response_limit,
            file_limit: s.search.file_limit,
            ..Default::default()
        };
        let formats = Formats::from_settings(&s.matching);
        let mut best: Vec<Found> = Vec::new();
        let mut index: HashMap<(String, String), usize> = HashMap::new();
        for query in queries {
            self.search_gate()?; // may wait a while
            if (self.stopped)() {
                bail!("the app is closing");
            }
            let responses = self.client.search(query, &limits)?;
            self.conn.execute(
                "INSERT INTO search_log (track_id, query, responses, files, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    track_id,
                    query,
                    responses.len() as i64,
                    responses.iter().map(|r| r.files.len() as i64).sum::<i64>(),
                    format_time(now())
                ],
            )?;
            for sc in rank(want, &responses, &formats) {
                let found = Found {
                    username: sc.response.username.clone(),
                    free_slot: sc.response.has_free_upload_slot,
                    queue: sc.response.queue_length,
                    speed: sc.response.upload_speed,
                    file: sc.file.clone(),
                    ext: sc.ext.clone(),
                    score: sc.score,
                    reject: sc.reject.clone(),
                    detail: serde_json::to_string(&sc.detail)?,
                    query: query.clone(),
                };
                match index.get(&found.key()) {
                    Some(&i) if found.score > best[i].score => best[i] = found,
                    Some(_) => {}
                    None => {
                        index.insert(found.key(), best.len());
                        best.push(found);
                    }
                }
            }
            let top = best
                .iter()
                .filter(|f| f.ok() && !failed.contains(&f.key()))
                .map(|f| f.score)
                .fold(0.0, f64::max);
            log::info!("search {query:?}: {} peers, best score {top:.0}", responses.len());
            if top >= s.matching.auto_threshold {
                break;
            }
        }
        Ok(best)
    }

    fn store_candidates(
        &mut self,
        track_id: i64,
        found: Vec<Found>,
        failed: &HashSet<(String, String)>,
    ) -> Result<TrackStatus> {
        let m = &self.settings.matching;
        // a file being downloaded right now keeps its row: the download belongs to it
        const ACTIVE: &str = "SELECT candidate_id FROM downloads
             WHERE state IN ('queued', 'in_progress') OR (state = 'cancelled' AND finished_at IS NULL)";
        let active: HashSet<(String, String)> = self
            .conn
            .prepare(&format!(
                "SELECT username, filename FROM candidates WHERE track_id = ?1 AND id IN ({ACTIVE})"
            ))?
            .query_map([track_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let (mut ok, near): (Vec<Found>, Vec<Found>) = found
            .into_iter()
            .filter(|f| !failed.contains(&f.key()) && !active.contains(&f.key()))
            .partition(Found::ok);
        ok.sort_by(|a, b| b.score.total_cmp(&a.score)); // stable: equal scores keep their order
        ok.truncate(m.keep_candidates);
        let near: Vec<Found> = near.into_iter().take(m.keep_near_misses).collect();

        let tx = self.conn.transaction()?;
        tx.execute(
            &format!("DELETE FROM candidates WHERE track_id = ?1 AND failed = 0 AND id NOT IN ({ACTIVE})"),
            [track_id],
        )?;
        let created = format_time(now());
        for f in ok.iter().chain(&near) {
            insert_candidate(&tx, track_id, f, &created)?;
        }
        let top = ok.first().map_or(0.0, |f| f.score);
        let status = if top >= m.auto_threshold {
            update_status(&tx, track_id, TrackStatus::Matched, None)?;
            TrackStatus::Matched
        } else if top >= m.review_threshold {
            update_status(
                &tx,
                track_id,
                TrackStatus::NeedsReview,
                Some(&format!("best match scored {top:.0}")),
            )?;
            TrackStatus::NeedsReview
        } else {
            let reason = if near.is_empty() {
                "no acceptable file found".to_string()
            } else {
                format!("no acceptable file ({} near misses)", near.len())
            };
            back_off(&tx, &self.settings, track_id, &reason)?;
            TrackStatus::NotFound
        };
        tx.commit()?;
        Ok(status)
    }

    fn set_status(&self, track_id: i64, status: TrackStatus) -> Result<()> {
        self.conn.execute(
            "UPDATE tracks SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![status.as_str(), format_time(now()), track_id],
        )?;
        Ok(())
    }

    // -------------------------------------------------------------- downloads

    /// Queues the best candidate of matched tracks, up to `max_active` at a time.
    pub fn start_downloads(&mut self) -> Result<usize> {
        let mut started = 0;
        loop {
            // A download waiting in the other side's upload queue ("Queued, Remotely")
            // may wait an hour; it shouldn't hold up the others. So those count
            // against their own limit, and the rest against `max_active`.
            let (waiting, active): (i64, i64) = self.conn.query_row(
                "SELECT coalesce(sum(slskd_state LIKE '%Remotely%'), 0),
                        coalesce(sum(slskd_state IS NULL OR slskd_state NOT LIKE '%Remotely%'), 0)
                 FROM downloads WHERE state IN ('queued', 'in_progress')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let d = &self.settings.download;
            // a new one might well end up waiting too, so it needs room in both
            if active as usize >= d.max_active || (waiting + active) as usize >= d.max_active + d.max_waiting {
                return Ok(started);
            }
            let next: Option<i64> = self
                .conn
                .query_row(
                    "SELECT id FROM tracks WHERE status = 'matched' ORDER BY updated_at LIMIT 1",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            let Some(track_id) = next else {
                // nothing new to get: try a better version of a track that is in
                let Some((track_id, grade)) = self.next_upgrade()? else {
                    return Ok(started);
                };
                match upgrade_candidate(&self.conn, &self.settings, track_id, grade)? {
                    None => settle_quality(&self.conn, &self.settings, track_id, grade)?,
                    Some(candidate_id) => {
                        if self.queue(track_id, candidate_id, Purpose::Upgrade)? {
                            started += 1;
                        }
                    }
                }
                continue;
            };
            match best_candidate(&self.conn, track_id, self.settings.matching.auto_threshold)? {
                None => after_failure(&self.conn, &self.settings, track_id)?,
                Some(candidate_id) => {
                    if self.download_candidate(track_id, candidate_id)? {
                        started += 1;
                    }
                }
            }
        }
    }

    /// A track with a file that's looking for a better version, with no download running.
    fn next_upgrade(&self) -> Result<Option<(i64, Option<quality::Grade>)>> {
        let row: Option<(i64, Option<String>)> = self
            .conn
            .query_row(
                "SELECT id, quality_grade FROM tracks t
                 WHERE quality_search = 'upgrading' AND status IN ('imported', 'in_library')
                   AND NOT EXISTS (SELECT 1 FROM downloads d
                                   WHERE d.track_id = t.id AND d.state IN ('queued', 'in_progress'))
                 ORDER BY updated_at LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row.map(|(id, grade)| (id, grade.as_deref().and_then(quality::Grade::parse))))
    }

    /// Queues one specific candidate (also used when you pick a file in the app).
    pub fn download_candidate(&mut self, track_id: i64, candidate_id: i64) -> Result<bool> {
        self.queue(track_id, candidate_id, Purpose::Get)
    }

    /// Queues a candidate; false if the peer can't be asked for it (it's marked
    /// failed then). An upgrade leaves the track as it is ("imported"): the
    /// file it has stays until a better one arrives.
    fn queue(&mut self, track_id: i64, candidate_id: i64, purpose: Purpose) -> Result<bool> {
        let (username, filename, size): (String, String, i64) = self
            .conn
            .query_row(
                "SELECT username, filename, size FROM candidates WHERE id = ?1 AND track_id = ?2",
                [candidate_id, track_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .with_context(|| format!("track {track_id} has no candidate {candidate_id}"))?;
        if let Err(e) = self.client.enqueue_download(&username, &filename, size) {
            // Is it this peer, or is Soulseek not there at all? Then the file is as good
            // as before: marking it (and the next, and the next...) failed would leave
            // every waiting track without files to try.
            if !self.client.online() {
                return Err(e.context("Soulseek can't be reached right now; downloads wait"));
            }
            log::warn!("enqueue failed for {filename} from {username}: {e:#}");
            let reason: String = format!("could not queue: {e:#}").chars().take(300).collect();
            self.conn.execute(
                "UPDATE candidates SET failed = 1, fail_reason = ?1 WHERE id = ?2",
                params![reason, candidate_id],
            )?;
            after_failure(&self.conn, &self.settings, track_id)?;
            return Ok(false);
        }
        let t = format_time(now());
        self.conn.execute(
            "INSERT INTO downloads (track_id, candidate_id, state, progress, last_progress_at, started_at, purpose)
             VALUES (?1, ?2, 'queued', 0, ?3, ?3, ?4)",
            params![track_id, candidate_id, t, purpose.as_str()],
        )?;
        match purpose {
            Purpose::Get => update_status(&self.conn, track_id, TrackStatus::Downloading, None)?,
            Purpose::Upgrade => {
                self.conn
                    .execute("UPDATE tracks SET updated_at = ?1 WHERE id = ?2", params![t, track_id])?;
            }
        }
        log::info!(
            "queued {} from {username} ({})",
            short_name(&filename),
            purpose.as_str()
        );
        Ok(true)
    }

    /// Tells slskd about downloads that were stopped in the app (see
    /// `actions::stop_downloads`), so it doesn't fetch files nobody waits for.
    fn cancel_stopped(&self, transfers: &HashMap<(String, String), Transfer>) -> Result<()> {
        let stopped: Vec<(i64, String, String)> = self
            .conn
            .prepare(
                "SELECT d.id, c.username, c.filename FROM downloads d JOIN candidates c ON c.id = d.candidate_id
                 WHERE d.state = 'cancelled' AND d.finished_at IS NULL",
            )?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, username, filename) in stopped {
            if let Some(tr) = transfers.get(&(username, filename))
                && let Err(e) = self.client.cancel_download(&tr.username, &tr.id)
            {
                log::warn!("cancel failed: {e:#}");
                continue; // again next time
            }
            self.conn.execute(
                "UPDATE downloads SET finished_at = ?1 WHERE id = ?2",
                params![format_time(now()), id],
            )?;
        }
        Ok(())
    }

    /// Checks every active download with slskd: imports finished ones, fails
    /// broken ones, and gives up on peers that queue us forever or stall.
    ///
    /// A finished one that can't be filed (its folder is on a drive that isn't
    /// there) stays and is tried again next time; the others go on. The first such
    /// error is returned at the end.
    pub fn poll_downloads(&mut self) -> Result<PollResult> {
        let mut res = PollResult::default();
        let mut problem: Option<anyhow::Error> = None;
        let active: Vec<(i64, String, String, NaiveDateTime)> = self
            .conn
            .prepare(
                "SELECT d.id, c.username, c.filename, d.started_at FROM downloads d
                 JOIN candidates c ON c.id = d.candidate_id
                 WHERE d.state IN ('queued', 'in_progress') ORDER BY d.id",
            )?
            .query_map([], |r| {
                let started: String = r.get(3)?;
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    parse_time(&started).unwrap_or_else(now),
                ))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let stopped: bool = self.conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM downloads WHERE state = 'cancelled' AND finished_at IS NULL)",
            [],
            |r| r.get(0),
        )?;
        if active.is_empty() && !stopped {
            return Ok(res);
        }

        // the newest transfer per (user, file)
        let mut latest: HashMap<(String, String), Transfer> = HashMap::new();
        let requested = |t: &Transfer| t.requested_at.map_or_else(now, |r| r.naive_utc());
        for tr in self.client.downloads()? {
            let key = (tr.username.clone(), tr.filename.clone());
            if latest.get(&key).is_none_or(|prev| requested(&tr) >= requested(prev)) {
                latest.insert(key, tr);
            }
        }
        if stopped {
            self.cancel_stopped(&latest)?;
        }

        let now = now();
        for (download_id, username, filename, started_at) in active {
            let tr = latest
                .get(&(username, filename))
                // an older transfer of the same file is not ours
                .filter(|tr| {
                    tr.requested_at
                        .is_none_or(|r| r.naive_utc() >= started_at - TimeDelta::minutes(1))
                });
            let Some(tr) = tr else {
                if now - started_at > TimeDelta::minutes(3) {
                    self.fail_download(download_id, "transfer disappeared from slskd", None)?;
                    res.failed += 1;
                } else {
                    res.active += 1;
                }
                continue;
            };

            if tr.is_complete() {
                if !tr.succeeded() {
                    self.fail_download(download_id, &tr.state, Some(tr))?;
                    self.forget_transfer(tr);
                    res.failed += 1;
                    continue;
                }
                match crate::no_panic(|| self.import(download_id, tr)) {
                    Ok(true) => {
                        res.imported += 1;
                        self.forget_transfer(tr); // keeps slskd's list tidy
                    }
                    Ok(false) => res.failed += 1,
                    Err(e) => {
                        let name = short_name(&tr.filename);
                        log::warn!("could not file {name}: {e:#}");
                        res.active += 1;
                        problem.get_or_insert(e.context(format!("filing {name}")));
                    }
                }
                continue;
            }

            // still going: record progress, and give up when queued or stalled too long
            let (progress, last_progress): (f64, Option<String>) = self.conn.query_row(
                "SELECT progress, coalesce(last_progress_at, started_at) FROM downloads WHERE id = ?1",
                [download_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            let mut last_progress = last_progress.as_deref().and_then(parse_time).unwrap_or(started_at);
            if tr.percent_complete > progress {
                last_progress = now;
            }
            let state = if tr.state == "InProgress" {
                DownloadState::InProgress
            } else {
                DownloadState::Queued
            };
            self.conn.execute(
                "UPDATE downloads SET slskd_transfer_id = ?1, slskd_state = ?2, state = ?3,
                     progress = max(progress, ?4), last_progress_at = ?5
                 WHERE id = ?6",
                params![
                    tr.id,
                    tr.state,
                    state.as_str(),
                    tr.percent_complete,
                    format_time(last_progress),
                    download_id
                ],
            )?;
            let queued = ["Queued", "Requested", "Initializing"]
                .iter()
                .any(|s| tr.state.contains(s));
            let d = &self.settings.download;
            let limit = if queued {
                d.queue_timeout_min
            } else {
                d.stall_timeout_min
            };
            if now - last_progress > TimeDelta::minutes(limit.into()) {
                let reason = format!("{} for over {limit} min", if queued { "queued" } else { "stalled" });
                if let Err(e) = self.client.cancel_download(&tr.username, &tr.id) {
                    log::warn!("cancel failed: {e:#}");
                }
                self.fail_download(download_id, &reason, Some(tr))?;
                res.failed += 1;
            } else {
                res.active += 1;
            }
        }
        problem.map_or(Ok(res), Err)
    }

    fn forget_transfer(&self, tr: &Transfer) {
        let _ = self.client.cancel_download(&tr.username, &tr.id);
    }

    fn fail_download(&self, download_id: i64, reason: &str, tr: Option<&Transfer>) -> Result<()> {
        let reason: String = reason.chars().take(300).collect();
        let (track_id, candidate_id, filename): (i64, i64, String) = self.conn.query_row(
            "SELECT d.track_id, d.candidate_id, c.filename FROM downloads d JOIN candidates c ON c.id = d.candidate_id
             WHERE d.id = ?1",
            [download_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )?;
        self.conn.execute(
            "UPDATE downloads SET state = 'failed', error = ?1, finished_at = ?2,
                 slskd_state = coalesce(?3, slskd_state)
             WHERE id = ?4",
            params![reason, format_time(now()), tr.map(|t| &t.state), download_id],
        )?;
        self.conn.execute(
            "UPDATE candidates SET failed = 1, fail_reason = ?1 WHERE id = ?2",
            params![reason, candidate_id],
        )?;
        log::info!("download failed ({reason}): {}", short_name(&filename));
        after_failure(&self.conn, &self.settings, track_id)
    }

    /// Moves a finished download into the library, tags it, and records what it is.
    fn import(&mut self, download_id: i64, tr: &Transfer) -> Result<bool> {
        let (track_id, username, filename, size, purpose): (i64, String, String, i64, Option<String>) =
            self.conn.query_row(
                "SELECT d.track_id, c.username, c.filename, c.size, d.purpose FROM downloads d
                 JOIN candidates c ON c.id = d.candidate_id WHERE d.id = ?1",
                [download_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
        let upgrade = purpose.as_deref() == Some(Purpose::Upgrade.as_str());
        let downloads_dir = &self.settings.slskd.downloads_dir;
        let found = find_download(downloads_dir, &filename, u64::try_from(size).ok());
        if upgrade && found.is_none() {
            // the file we have stays; try the next one
            self.fail_download(
                download_id,
                "slskd says done but the file is not in downloads_dir",
                Some(tr),
            )?;
            return Ok(false);
        }
        let Some(src) = found else {
            let error = "slskd says done but the file is not in downloads_dir";
            self.conn.execute(
                "UPDATE downloads SET state = 'failed', error = ?1 WHERE id = ?2",
                params![error, download_id],
            )?;
            let track_error = format!("{error} ({})", downloads_dir.display());
            update_status(&self.conn, track_id, TrackStatus::Downloaded, Some(&track_error))?;
            log::warn!("track {track_id}: {error}");
            return Ok(false);
        };

        #[allow(clippy::type_complexity)]
        let (artist, title, mix, forced, current, status): (
            String,
            String,
            Option<String>,
            bool,
            Option<String>,
            String,
        ) = self.conn.query_row(
            "SELECT artist, title, mix, coalesce(force_download, 0), local_path, status FROM tracks WHERE id = ?1",
            [track_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )?;

        // where it came from, oldest source first; the first source with a folder decides where it goes
        let items: Vec<(Option<String>, Option<String>)> = self
            .conn
            .prepare(
                "SELECT i.source_url, s.folder FROM source_items i JOIN sources s ON s.id = i.source_id
                 WHERE i.track_id = ?1 ORDER BY i.added_at, i.id",
            )?
            .query_map([track_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let folder = items
            .iter()
            .find_map(|(_, folder)| folder.clone().filter(|f| !f.is_empty()));
        let folder = folder_for(&self.settings.library_dir, folder.as_deref());
        // now, before the slow check: it's tried again every few seconds while the folder isn't there
        std::fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;

        // is it really what it claims to be? ("Download anyway" keeps it whatever it is)
        let checked = if self.settings.quality.check_downloads {
            match crate::no_panic(|| quality::check_file(&src)) {
                Ok(checked) => Some(checked),
                Err(e) => {
                    log::warn!("quality check failed for {}: {e:#}", src.display());
                    None
                }
            }
        } else {
            None
        };
        let audible_khz = self.settings.quality.audible_khz;
        let grade = checked
            .as_ref()
            .map(|(report, _)| (report.grade(audible_khz), report.cutoff_hz));
        let current = current.map(PathBuf::from).filter(|p| p.is_file());
        if upgrade {
            let old = match &current {
                Some(path) => quality::stored_grade(&self.conn, path, audible_khz)?,
                None => None,
            };
            let take = match (grade, old) {
                (Some(new), Some(old)) => quality::better(new, old),
                (Some(_), None) => current.is_none(), // the old file is gone: anything beats nothing
                (None, _) => false,
            };
            if !take {
                let note = checked
                    .as_ref()
                    .map_or("could not check it".into(), |(r, _)| r.note.clone());
                log::info!("not better than the file we have: {} ({note})", short_name(&filename));
                if let Err(e) = std::fs::remove_file(&src) {
                    log::warn!("could not delete {}: {e}", src.display());
                }
                self.fail_download(download_id, &format!("not better: {note}"), Some(tr))?;
                return Ok(false);
            }
        }
        let urls: Vec<String> = items
            .iter()
            .filter_map(|(url, _)| url.clone())
            .filter(|u| !u.is_empty())
            .collect();
        let info = TagInfo {
            artist: &artist,
            title: &title,
            mix: mix.as_deref(),
            source_urls: &urls,
            track_id,
        };
        let mut dest = import_file(&src, &folder, &info)?;
        // a file that was in the library before (not one we downloaded) stays there
        if upgrade
            && status == TrackStatus::Imported.as_str()
            && let Some(old) = &current
        {
            dest = self.retire(old, dest)?;
        }

        let t = format_time(now());
        self.conn.execute(
            "UPDATE downloads SET state = 'succeeded', finished_at = ?1, progress = 100, slskd_state = ?2
             WHERE id = ?3",
            params![t, tr.state, download_id],
        )?;
        self.conn.execute(
            "UPDATE tracks SET status = 'imported', local_path = ?1, error = NULL, soulseek_user = ?2,
                 soulseek_path = ?3, imported_at = ?4, updated_at = ?4, art_at = NULL
             WHERE id = ?5",
            params![dest.to_string_lossy(), username, filename, t, track_id],
        )?;
        if let Some(audio) = read_audio(&dest) {
            self.conn.execute(
                "UPDATE tracks SET file_format = ?1, file_bitrate = ?2, file_bit_depth = ?3, file_sample_rate = ?4,
                     file_size = ?5, file_duration_s = ?6, file_tags = ?7
                 WHERE id = ?8",
                params![
                    audio.codec,
                    audio.bitrate,
                    audio.bit_depth,
                    audio.sample_rate,
                    audio.size as i64,
                    audio.duration_s,
                    serde_json::to_string(&audio.tags)?,
                    track_id
                ],
            )?;
        }
        // the analysis threads leave it alone while it's analysed here, from the audio in hand
        // (if one has it already, under the old file's name, it just does the work twice)
        let _claim = crate::analysis::claim(&dest);
        library_index::add_file(&self.conn, &dest)?;
        if let Some((report, audio)) = checked {
            quality::store(&self.conn, &dest, &report)?;
            let picture = quality::spectrogram_path(&self.settings.data_dir(), &dest);
            if let Err(e) = quality::save_spectrogram(&audio, &picture) {
                log::warn!("spectrogram of {}: {e:#}", dest.display());
            }
            // tempo, key, cues... right away, from the audio we already have
            if let Err(e) = crate::analysis::analyze_decoded(&self.conn, &self.settings, &dest, &audio) {
                log::warn!("analysis of {}: {e:#}", dest.display());
            }
        }
        let grade = grade.map(|g| g.0);
        if let Some(g) = grade {
            self.conn.execute(
                "UPDATE tracks SET quality_grade = ?1 WHERE id = ?2",
                params![g.as_str(), track_id],
            )?;
        }
        if forced {
            // "Download anyway" means you want this one, whatever it sounds like
            self.conn
                .execute("UPDATE tracks SET quality_accepted = 1 WHERE id = ?1", [track_id])?;
        }
        settle_quality(&self.conn, &self.settings, track_id, grade)?;
        self.playlists_dirty = true;
        log::info!("imported {}", dest.file_name().unwrap_or_default().to_string_lossy());
        Ok(true)
    }

    /// The track's old file after a better one came in. Our own library files are
    /// deleted, and the new file takes the old one's name (and folder); a file from
    /// your own music folders stays where it is, the track just points elsewhere.
    fn retire(&self, old: &Path, new: PathBuf) -> Result<PathBuf> {
        let library = dunce::canonicalize(&self.settings.library_dir).ok();
        let ours = dunce::canonicalize(old)
            .ok()
            .zip(library)
            .is_some_and(|(o, lib)| o.starts_with(lib));
        if !ours {
            return Ok(new);
        }
        library_index::forget_file(&self.conn, old)?;
        let _writing = crate::library::writing();
        if let Err(e) = std::fs::remove_file(old) {
            log::warn!("could not delete the old {}: {e}", old.display());
            return Ok(new);
        }
        log::info!("replaced {}", old.display());
        let ext = new.extension().unwrap_or_default();
        let preferred = old.with_extension(ext);
        if preferred != new && !preferred.exists() && std::fs::rename(&new, &preferred).is_ok() {
            return Ok(preferred);
        }
        Ok(new)
    }

    /// Searches again for a track that is already in, to find better versions
    /// (new people share files all the time). Leaves its status and file alone;
    /// new files join its candidates. Returns how many were new.
    pub fn search_for_better(&mut self, track_id: i64) -> Result<usize> {
        let (want, search_override, grade): (Want, Option<String>, Option<String>) = self.conn.query_row(
            "SELECT artist, title, mix, duration_s, search_override, quality_grade FROM tracks WHERE id = ?1",
            [track_id],
            |r| {
                Ok((
                    Want {
                        artist: r.get(0)?,
                        title: r.get(1)?,
                        mix: r.get(2)?,
                        duration_s: r.get(3)?,
                    },
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )?;
        let queries = build_queries(&want, search_override.as_deref());
        let known: HashSet<(String, String)> = self
            .conn
            .prepare("SELECT username, filename FROM candidates WHERE track_id = ?1")?
            .query_map([track_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let failed: HashSet<(String, String)> = self
            .conn
            .prepare("SELECT username, filename FROM candidates WHERE track_id = ?1 AND failed = 1")?
            .query_map([track_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let found = self.run_queries(track_id, &want, &queries, &failed)?;
        let mut fresh: Vec<Found> = found
            .into_iter()
            .filter(|f| f.ok() && !known.contains(&f.key()))
            .collect();
        fresh.sort_by(|a, b| b.score.total_cmp(&a.score));
        fresh.truncate(self.settings.matching.keep_candidates);
        let created = format_time(now());
        for f in &fresh {
            insert_candidate(&self.conn, track_id, f, &created)?;
        }
        let grade = grade.as_deref().and_then(quality::Grade::parse);
        settle_quality(&self.conn, &self.settings, track_id, grade)?;
        log::info!(
            "track {track_id}: {} new files to try for a better version",
            fresh.len()
        );
        Ok(fresh.len())
    }

    /// A track whose user asked to look again for a better version.
    fn next_recheck(&self) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id FROM tracks WHERE quality_search = 'recheck' AND local_path IS NOT NULL
                 ORDER BY updated_at LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?)
    }

    // ------------------------------------------------------------------- tick

    /// One worker step: progress downloads, start new ones, search one due track.
    ///
    /// The parts don't depend on each other: when one fails (a finished download
    /// that can't be filed, a playlist that can't be written), the others still
    /// run, so one bad file doesn't stop all downloads. The first error is returned.
    pub fn tick(&mut self) -> Result<()> {
        let mut first: Option<anyhow::Error> = None;
        let mut keep = |r: Result<()>| {
            if let Err(e) = r {
                log::warn!("{e:#}");
                first.get_or_insert(e);
            }
        };
        keep(
            self.mark_in_library(None)
                .map(drop)
                .context("finding tracks in the library"),
        );
        keep(self.poll_downloads().map(drop).context("checking downloads"));
        keep(self.start_downloads().map(drop).context("starting downloads"));
        if self.playlists_dirty {
            keep(self.write_playlists().context("writing the playlists"));
        }
        keep(self.search_one().context("searching"));
        first.map_or(Ok(()), Err)
    }

    /// Searches one due track (or looks again for a better version of one).
    fn search_one(&mut self) -> Result<()> {
        if self.time_until_search_allowed()? == Some(Duration::ZERO)
            && let Some(&track_id) = self.due_track_ids(Some(1))?.first()
        {
            let status = self.search_track(track_id)?;
            log::info!("track {track_id} -> {status}");
            self.start_downloads()?;
        } else if self.time_until_search_allowed()? == Some(Duration::ZERO)
            && let Some(track_id) = self.next_recheck()?
        {
            self.search_for_better(track_id)?;
            self.start_downloads()?;
        }
        Ok(())
    }
}

/// The highest-scoring acceptable, not-yet-failed candidate at or above `min_score`.
fn best_candidate(conn: &Connection, track_id: i64, min_score: f64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM candidates
             WHERE track_id = ?1 AND reject_reason IS NULL AND failed = 0 AND score >= ?2
             ORDER BY score DESC LIMIT 1",
            params![track_id, min_score],
            |r| r.get(0),
        )
        .optional()?)
}

fn insert_candidate(conn: &Connection, track_id: i64, f: &Found, created: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO candidates (track_id, query, username, filename, size, ext, bitrate, bit_depth,
             sample_rate, length_s, peer_free_slot, peer_queue, peer_speed, score, score_detail,
             reject_reason, failed, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, 0, ?17)",
        params![
            track_id,
            f.query,
            f.username,
            f.file.filename,
            f.file.size,
            f.ext,
            f.file.bit_rate,
            f.file.bit_depth,
            f.file.sample_rate,
            f.file.length.map(|l| l as f64),
            f.free_slot,
            f.queue,
            f.speed,
            f.score,
            f.detail,
            f.reject,
            created,
        ],
    )?;
    Ok(())
}

/// Why a download was started: to get the track, or a better version of one we have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Get,
    Upgrade,
}

impl Purpose {
    fn as_str(self) -> &'static str {
        match self {
            Purpose::Get => "get",
            Purpose::Upgrade => "upgrade",
        }
    }
}

/// The next file worth trying for a better version: a confident match that
/// hasn't failed and isn't the file we have. For a fake lossless file only real
/// lossless is worth it; low-bitrate MP3s never are.
fn upgrade_candidate(
    conn: &Connection,
    settings: &Settings,
    track_id: i64,
    grade: Option<quality::Grade>,
) -> Result<Option<i64>> {
    let lossless_only = grade == Some(quality::Grade::Transparent);
    Ok(conn
        .query_row(
            "SELECT c.id FROM candidates c JOIN tracks t ON t.id = c.track_id
             WHERE c.track_id = ?1 AND c.reject_reason IS NULL AND c.failed = 0 AND c.score >= ?2
               AND NOT (c.username = coalesce(t.soulseek_user, '') AND c.filename = coalesce(t.soulseek_path, ''))
               AND NOT EXISTS (SELECT 1 FROM downloads d WHERE d.candidate_id = c.id AND d.state = 'succeeded')
               AND (NOT ?3 OR lower(coalesce(c.ext, '')) IN ('flac', 'wav', 'aiff', 'aif', 'alac', 'wv', 'ape'))
               AND NOT (lower(coalesce(c.ext, '')) IN ('mp3', 'm4a', 'aac', 'ogg', 'opus')
                        AND coalesce(c.bitrate, 320) < 256)
             ORDER BY c.score DESC LIMIT 1",
            params![track_id, settings.matching.auto_threshold, lossless_only],
            |r| r.get(0),
        )
        .optional()?)
}

/// Decides whether a track with a file keeps looking for a better one: an audible
/// loss always (unless "Download anyway" or the setting is off), a fake that sounds
/// fine only for real lossless. "upgrading" while there are files left to try,
/// "exhausted" after; nothing for a good file.
pub fn settle_quality(
    conn: &Connection,
    settings: &Settings,
    track_id: i64,
    grade: Option<quality::Grade>,
) -> Result<()> {
    let q = &settings.quality;
    let forced: bool = conn.query_row(
        "SELECT coalesce(force_download, 0) FROM tracks WHERE id = ?1",
        [track_id],
        |r| r.get(0),
    )?;
    let wanted = !forced
        && q.look_for_better
        && match grade {
            Some(quality::Grade::Audible) => true,
            Some(quality::Grade::Transparent) => q.prefer_real_lossless,
            _ => false,
        };
    let search = if !wanted {
        None
    } else if upgrade_candidate(conn, settings, track_id, grade)?.is_some() {
        Some("upgrading")
    } else {
        Some("exhausted")
    };
    conn.execute(
        "UPDATE tracks SET quality_search = ?1, updated_at = ?2 WHERE id = ?3",
        params![search, format_time(now()), track_id],
    )?;
    Ok(())
}

/// Records how a library file sounds on its track (the background check), and
/// starts looking for a better version when it should.
pub fn grade_file(conn: &Connection, settings: &Settings, path: &Path, report: &quality::Report) -> Result<()> {
    let Some(track_id) = crate::tagging::track_for_path(conn, path)? else {
        return Ok(());
    };
    let grade = report.grade(settings.quality.audible_khz);
    let (search, status): (Option<String>, String) = conn.query_row(
        "SELECT quality_search, status FROM tracks WHERE id = ?1",
        [track_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    conn.execute(
        "UPDATE tracks SET quality_grade = ?1 WHERE id = ?2",
        params![grade.as_str(), track_id],
    )?;
    // a hunt already going on (or asked for) carries on
    if !matches!(search.as_deref(), Some("upgrading" | "recheck")) {
        settle_quality(conn, settings, track_id, Some(grade))?;
        // a file you had already is replaced only when you ask ("Look for better")
        if status == TrackStatus::InLibrary.as_str() {
            conn.execute(
                "UPDATE tracks SET quality_search = 'exhausted' WHERE id = ?1 AND quality_search = 'upgrading'",
                [track_id],
            )?;
        }
    }
    Ok(())
}

fn update_status(conn: &Connection, track_id: i64, status: TrackStatus, error: Option<&str>) -> Result<()> {
    conn.execute(
        "UPDATE tracks SET status = ?1, error = ?2, updated_at = ?3 WHERE id = ?4",
        params![status.as_str(), error, format_time(now()), track_id],
    )?;
    Ok(())
}

/// Not found: try again after `retry_days[attempts]` days (the last value repeats).
fn back_off(conn: &Connection, settings: &Settings, track_id: i64, reason: &str) -> Result<()> {
    let attempts: i64 = conn.query_row("SELECT attempts FROM tracks WHERE id = ?1", [track_id], |r| r.get(0))?;
    let attempts = usize::try_from(attempts).unwrap_or(0);
    let days = &settings.matching.retry_days;
    let wait = days.get(attempts).or(days.last()).copied().unwrap_or(1);
    let t = now();
    conn.execute(
        "UPDATE tracks SET status = 'not_found', error = ?1, next_attempt_at = ?2, attempts = attempts + 1,
             updated_at = ?3
         WHERE id = ?4",
        params![
            reason,
            format_time(t + TimeDelta::days(wait.into())),
            format_time(t),
            track_id
        ],
    )?;
    Ok(())
}

/// A download failed (or none could start): move on to the next candidate if there is one.
fn after_failure(conn: &Connection, settings: &Settings, track_id: i64) -> Result<()> {
    let (status, grade): (String, Option<String>) = conn.query_row(
        "SELECT status, quality_grade FROM tracks WHERE id = ?1",
        [track_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if [TrackStatus::Imported, TrackStatus::InLibrary]
        .iter()
        .any(|s| s.as_str() == status)
    {
        // a better version failed; the file we have stays
        return settle_quality(
            conn,
            settings,
            track_id,
            grade.as_deref().and_then(quality::Grade::parse),
        );
    }
    let m = &settings.matching;
    if best_candidate(conn, track_id, m.auto_threshold)?.is_some() {
        conn.execute(
            "UPDATE tracks SET status = 'matched', updated_at = ?1 WHERE id = ?2",
            params![format_time(now()), track_id],
        )?;
    } else if best_candidate(conn, track_id, m.review_threshold)?.is_some() {
        update_status(
            conn,
            track_id,
            TrackStatus::NeedsReview,
            Some("the best files failed to download"),
        )?;
    } else {
        back_off(conn, settings, track_id, "all good files failed to download")?;
        conn.execute("UPDATE tracks SET status = 'failed' WHERE id = ?1", [track_id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::{Path, PathBuf};

    use chrono::Utc;

    use super::*;
    use crate::db::Database;
    use crate::testutil::{self, rows};

    /// A pretend slskd. Trait methods only get `&self`, so the parts that change
    /// live in `RefCell`s, which allow changes through a shared reference (checked
    /// while the program runs instead of by the compiler).
    #[derive(Default)]
    struct FakeSlskd {
        results: HashMap<String, Vec<SearchResponse>>,
        searches: RefCell<Vec<String>>,
        enqueued: RefCell<Vec<(String, String)>>,
        cancelled: RefCell<Vec<String>>,
        transfers: RefCell<Vec<Transfer>>,
        fail_enqueue_for: HashSet<String>,
        /// slskd doesn't answer, or isn't logged in.
        offline: std::cell::Cell<bool>,
        /// `downloads()` fails, as when slskd answers with an error.
        fail_downloads: std::cell::Cell<bool>,
    }

    impl Soulseek for FakeSlskd {
        fn search(&self, text: &str, _: &SearchLimits) -> Result<Vec<SearchResponse>> {
            self.searches.borrow_mut().push(text.into());
            Ok(self.results.get(text).cloned().unwrap_or_default())
        }
        fn enqueue_download(&self, username: &str, filename: &str, _: i64) -> Result<()> {
            if self.offline.get() {
                bail!("cannot reach slskd");
            }
            if self.fail_enqueue_for.contains(username) {
                bail!("peer offline");
            }
            self.enqueued.borrow_mut().push((username.into(), filename.into()));
            Ok(())
        }
        fn downloads(&self) -> Result<Vec<Transfer>> {
            if self.fail_downloads.get() {
                bail!("slskd: 500 Internal Server Error");
            }
            Ok(self.transfers.borrow().clone())
        }
        fn cancel_download(&self, _: &str, transfer_id: &str) -> Result<()> {
            self.cancelled.borrow_mut().push(transfer_id.into());
            self.transfers.borrow_mut().retain(|t| t.id != transfer_id);
            Ok(())
        }
        fn online(&self) -> bool {
            !self.offline.get()
        }
    }

    impl FakeSlskd {
        fn with(results: &[(&str, Vec<SearchResponse>)]) -> Self {
            FakeSlskd {
                results: results.iter().cloned().map(|(q, r)| (q.into(), r)).collect(),
                ..Default::default()
            }
        }

        fn set_state(&self, username: &str, filename: &str, state: &str, percent: f64, id: &str) {
            let mut transfers = self.transfers.borrow_mut();
            transfers.retain(|t| t.filename != filename);
            transfers.push(Transfer {
                id: id.into(),
                username: username.into(),
                filename: filename.into(),
                size: 1000,
                state: state.into(),
                percent_complete: percent,
                requested_at: Some(Utc::now()),
                ..Default::default()
            });
        }
    }

    fn resp(user: &str, filename: &str, ext: &str, length: i64, free_slot: bool) -> SearchResponse {
        SearchResponse {
            username: user.into(),
            files: vec![SearchFile {
                filename: filename.into(),
                size: 1000,
                extension: Some(ext.into()),
                bit_depth: (ext == "flac").then_some(16),
                bit_rate: (ext == "mp3").then_some(320),
                length: Some(length),
                ..Default::default()
            }],
            has_free_upload_slot: free_slot,
            upload_speed: 2_000_000,
            ..Default::default()
        }
    }

    const GOOD: &str = "@@a\\Music\\Artist - Album\\01 - Artist - Song.flac";
    const SECOND: &str = "@@b\\Music\\Album\\Artist - Song.mp3";
    const REMIX: &str = "@@c\\Music\\Artist - Song (Other Remix).flac";

    /// A pipeline over a fresh in-memory database with one track, "Artist - Song".
    fn setup(fake: FakeSlskd) -> (Pipeline<FakeSlskd>, i64, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let mut settings = Settings {
            library_dir: dir.path().join("library"),
            db_path: dir.path().join("unz.db"),
            ..Default::default()
        };
        settings.slskd.downloads_dir = dir.path().join("downloads");
        settings.search.min_gap_s = 0.0;
        settings.search.daily_cap = 100;
        let conn = Database::memory().unwrap();
        let track_id = rows::track(&conn, "Artist", "Song", None, Some(300.0));
        let pipeline = Pipeline::new(conn, fake, settings).with_sleep(|_| {});
        (pipeline, track_id, dir)
    }

    fn status(p: &Pipeline<FakeSlskd>, track_id: i64) -> TrackStatus {
        let text: String = p
            .conn()
            .query_row("SELECT status FROM tracks WHERE id = ?1", [track_id], |r| r.get(0))
            .unwrap();
        TrackStatus::parse(&text).unwrap()
    }

    /// Puts a file where slskd would: `<downloads>/<remote folder>/<name>`.
    fn downloaded(dir: &Path, remote: &str) -> PathBuf {
        let (folder, name) = crate::library::remote_parts(remote);
        testutil::write(
            &dir.join("downloads").join(folder).join(name),
            &testutil::minimal_flac(),
        )
    }

    #[test]
    fn search_download_import() {
        let fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("bob", SECOND, "mp3", 300, true),
                resp("carol", REMIX, "flac", 300, true),
            ],
        )]);
        let (mut p, tid, dir) = setup(fake);

        assert_eq!(p.search_track(tid).unwrap(), TrackStatus::Matched);
        let candidates: Vec<(String, Option<String>)> = p
            .conn()
            .prepare("SELECT username, reject_reason FROM candidates WHERE track_id = ?1 ORDER BY id")
            .unwrap()
            .query_map([tid], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        let accepted: HashSet<&str> = candidates
            .iter()
            .filter(|c| c.1.is_none())
            .map(|c| c.0.as_str())
            .collect();
        assert_eq!(accepted, HashSet::from(["alice", "bob"]));
        assert!(
            candidates
                .iter()
                .any(|(u, why)| u == "carol" && why.as_deref().unwrap().contains("remix"))
        );

        assert_eq!(p.start_downloads().unwrap(), 1);
        assert_eq!(*p.client().enqueued.borrow(), [("alice".to_string(), GOOD.to_string())]);

        p.client().set_state("alice", GOOD, "InProgress", 40.0, "t1");
        assert_eq!(p.poll_downloads().unwrap().active, 1);
        let state: String = p
            .conn()
            .query_row("SELECT state FROM downloads", [], |r| r.get(0))
            .unwrap();
        assert_eq!(state, "in_progress");

        let src = downloaded(dir.path(), GOOD);
        p.client().set_state("alice", GOOD, "Completed, Succeeded", 100.0, "t1");
        assert_eq!(p.poll_downloads().unwrap().imported, 1);
        assert_eq!(status(&p, tid), TrackStatus::Imported);
        let (local_path, format, depth, rate, user, remote, imported_at): (
            String,
            String,
            i64,
            i64,
            String,
            String,
            Option<String>,
        ) = p
            .conn()
            .query_row(
                "SELECT local_path, file_format, file_bit_depth, file_sample_rate, soulseek_user, soulseek_path,
                        imported_at FROM tracks WHERE id = ?1",
                [tid],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .unwrap();
        let dest = PathBuf::from(&local_path);
        assert_eq!(dest, dir.path().join("library/Artist - Song.flac"));
        assert!(dest.exists() && !src.exists() && !src.parent().unwrap().exists());
        let tags = read_audio(&dest).unwrap().tags;
        assert_eq!(
            (tags["artist"].as_str(), tags["unz_track_id"].clone()),
            ("Artist", tid.to_string())
        );
        assert_eq!(*p.client().cancelled.borrow(), ["t1"]); // removed from slskd's list
        assert_eq!((format.as_str(), depth, rate), ("flac", 16, 44100));
        assert_eq!((user.as_str(), remote.as_str()), ("alice", GOOD));
        assert!(imported_at.is_some());
        let key = library_index::indexed_key(p.conn(), &dunce::canonicalize(&dest).unwrap()).unwrap();
        assert_eq!(key.as_deref(), Some("artist|song|"));
    }

    #[test]
    fn searches_cut_off_by_closing_the_app_are_queued_again() {
        let (p, tid, _dir) = setup(FakeSlskd::with(&[]));
        let other = rows::track(p.conn(), "Other", "Tune", None, None);
        p.conn()
            .execute(
                "UPDATE tracks SET status = 'searching', attempts = 2, next_attempt_at = '2999-01-01 00:00:00.000000'
                 WHERE id = ?1",
                [other],
            )
            .unwrap();
        p.conn()
            .execute("UPDATE tracks SET status = 'searching' WHERE id = ?1", [tid])
            .unwrap();

        assert_eq!(p.recover_interrupted_searches().unwrap(), 2);
        assert_eq!(status(&p, tid), TrackStatus::New); // never searched before
        assert_eq!(status(&p, other), TrackStatus::NotFound);
        assert_eq!(p.due_track_ids(None).unwrap(), vec![tid, other]); // both due now
    }

    #[test]
    fn import_into_the_source_folder_and_its_playlist() {
        let fake = FakeSlskd::with(&[("artist song", vec![resp("alice", GOOD, "flac", 300, true)])]);
        let (mut p, tid, dir) = setup(fake);
        let src = rows::source(p.conn(), "Warm: ups");
        p.conn()
            .execute("UPDATE sources SET folder = 'Warmups/2026' WHERE id = ?1", [src])
            .unwrap();
        rows::item(p.conn(), src, tid, Some(0));

        p.search_track(tid).unwrap();
        p.start_downloads().unwrap();
        downloaded(dir.path(), GOOD);
        p.client().set_state("alice", GOOD, "Completed, Succeeded", 100.0, "t1");
        p.tick().unwrap();
        assert!(dir.path().join("library/Warmups/2026/Artist - Song.flac").exists());
        let m3u = std::fs::read_to_string(dir.path().join("library/_playlists/Warm- ups.m3u8")).unwrap();
        assert_eq!(m3u.lines().last(), Some("../Warmups/2026/Artist - Song.flac"));
    }

    #[test]
    fn downloads_waiting_in_a_peer_queue_leave_room_for_others() {
        let names = ["Song", "Tune", "Track", "Groove"];
        let results: Vec<(String, Vec<SearchResponse>)> = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let file = format!("@@u{i}\\Music\\Artist - Album\\01 - Artist - {n}.flac");
                (
                    format!("artist {}", n.to_lowercase()),
                    vec![resp(&format!("user{i}"), &file, "flac", 300, true)],
                )
            })
            .collect();
        let fake = FakeSlskd {
            results: results.into_iter().collect(),
            ..Default::default()
        };
        let (mut p, first, _dir) = setup(fake);
        p.settings.download.max_active = 2;
        p.settings.download.max_waiting = 1;
        let mut ids = vec![first];
        for n in &names[1..] {
            ids.push(rows::track(p.conn(), "Artist", n, None, Some(300.0)));
        }
        for id in &ids {
            p.search_track(*id).unwrap();
        }
        p.start_downloads().unwrap();
        assert_eq!(p.client().enqueued.borrow().len(), 2, "two at a time");

        // both peers put us in their queue: they wait, and one more may start
        let enqueued = p.client().enqueued.borrow().clone();
        for (n, (user, file)) in enqueued.iter().enumerate() {
            p.client()
                .set_state(user, file, "Queued, Remotely", 0.0, &format!("t{n}"));
        }
        p.poll_downloads().unwrap();
        p.start_downloads().unwrap();
        assert_eq!(
            p.client().enqueued.borrow().len(),
            3,
            "room for one more while two wait"
        );
        p.start_downloads().unwrap();
        assert_eq!(p.client().enqueued.borrow().len(), 3, "but no more than 2 + 1 in all");
    }

    #[test]
    fn a_failing_part_of_the_round_does_not_stop_the_rest() {
        const OTHER: &str = "@@d\\Music\\Other - Tune.flac";
        let fake = FakeSlskd::with(&[
            ("artist song", vec![resp("alice", GOOD, "flac", 300, true)]),
            ("other tune", vec![resp("dana", OTHER, "flac", 300, true)]),
        ]);
        let (mut p, _tid, _dir) = setup(fake);
        p.tick().unwrap(); // the first track: searched, its download started
        assert_eq!(p.client().enqueued.borrow().len(), 1);

        // slskd now fails to list the downloads; a new track comes in
        p.client().fail_downloads.set(true);
        rows::track(p.conn(), "Other", "Tune", None, Some(300.0));
        let err = p.tick().unwrap_err();
        assert!(format!("{err:#}").contains("checking downloads"), "{err:#}");
        // the rest of the round still happened: the new track was searched and its download started
        assert_eq!(
            p.client().searches.borrow().last().map(String::as_str),
            Some("other tune")
        );
        assert_eq!(p.client().enqueued.borrow().len(), 2);
    }

    #[test]
    fn a_failed_download_moves_on_to_the_next_candidate() {
        let fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("bob", SECOND, "mp3", 300, true),
            ],
        )]);
        let (mut p, tid, _dir) = setup(fake);
        p.search_track(tid).unwrap();
        p.start_downloads().unwrap();

        p.client().set_state("alice", GOOD, "Completed, Rejected", 0.0, "t1");
        assert_eq!(p.poll_downloads().unwrap().failed, 1);
        assert_eq!(status(&p, tid), TrackStatus::Matched);
        p.start_downloads().unwrap();
        assert_eq!(
            p.client().enqueued.borrow().last().unwrap(),
            &("bob".to_string(), SECOND.to_string())
        );

        // the second fails too: nothing left, so failed with a back-off
        p.client().set_state("bob", SECOND, "Completed, Errored", 0.0, "t2");
        p.poll_downloads().unwrap();
        assert_eq!(status(&p, tid), TrackStatus::Failed);
        let next: String = p
            .conn()
            .query_row("SELECT next_attempt_at FROM tracks", [], |r| r.get(0))
            .unwrap();
        assert!(next > format_time(now()));
        assert!(p.due_track_ids(None).unwrap().is_empty());
    }

    const OTHER: &str = "@@d\\Music\\Artist - Song.flac";

    /// Noise that stops at `cutoff_hz`, saved where slskd would put `remote`.
    fn downloaded_noise(dir: &Path, remote: &str, cutoff_hz: f64) -> PathBuf {
        let (folder, name) = crate::library::remote_parts(remote);
        let file = dir.join("downloads").join(folder).join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let quiet: Vec<f32> = testutil::noise(44_100 * 3).iter().map(|x| x * 0.3).collect();
        let audio = if cutoff_hz < 22_000.0 {
            testutil::brickwall(&quiet, 44_100.0, cutoff_hz)
        } else {
            quiet
        };
        crate::decode::write_wav(&file, 44_100, &audio).unwrap();
        file
    }

    fn quality_of(p: &Pipeline<FakeSlskd>, tid: i64) -> crate::models::Track {
        crate::store::track(p.conn(), tid).unwrap().unwrap()
    }

    /// Downloads whatever `start_downloads` queues next for `tid` as noise cut at
    /// `cutoff_hz`, and returns its remote name.
    fn finish_next(p: &mut Pipeline<FakeSlskd>, dir: &Path, cutoff_hz: f64, id: &str) -> String {
        p.start_downloads().unwrap();
        let (user, remote) = p.client().enqueued.borrow().last().unwrap().clone();
        downloaded_noise(dir, &remote, cutoff_hz);
        p.client().set_state(&user, &remote, "Completed, Succeeded", 100.0, id);
        p.poll_downloads().unwrap();
        remote
    }

    #[test]
    fn a_bad_sounding_download_is_kept_and_replaced_by_a_better_one() {
        let fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("dave", OTHER, "flac", 300, true),
            ],
        )]);
        let (mut p, tid, dir) = setup(fake);
        p.search_track(tid).unwrap();
        // the first file is a 128 kbps MP3 in disguise: kept, but the hunt goes on
        let first = finish_next(&mut p, dir.path(), 16_000.0, "t1");
        assert_eq!(status(&p, tid), TrackStatus::Imported);
        let t = quality_of(&p, tid);
        assert_eq!(t.quality_grade.as_deref(), Some("audible"));
        assert_eq!(t.quality_search.as_deref(), Some("upgrading"));
        assert!(!t.flagged() && t.held_back());
        let old = PathBuf::from(t.local_path.unwrap());
        assert!(old.exists());
        let analyzed: i64 = p
            .conn()
            .query_row("SELECT version FROM file_analysis", [], |r| r.get(0))
            .unwrap();
        assert!(analyzed > 0, "analyzed right after the download");

        // the next one has all the sound: it takes the old one's place
        let second = finish_next(&mut p, dir.path(), 30_000.0, "t2");
        assert_ne!(first, second);
        assert_eq!(status(&p, tid), TrackStatus::Imported);
        let t = quality_of(&p, tid);
        assert_eq!(t.quality_grade.as_deref(), Some("good"));
        assert_eq!(t.quality_search, None);
        assert_eq!(PathBuf::from(t.local_path.as_deref().unwrap()), old, "same name");
        assert_eq!(t.soulseek_path.as_deref(), Some(second.as_str()));
        let files: i64 = p
            .conn()
            .query_row("SELECT count(*) FROM library_files", [], |r| r.get(0))
            .unwrap();
        assert_eq!(files, 1);
        assert_eq!(std::fs::read_dir(old.parent().unwrap()).unwrap().count(), 1);
    }

    #[test]
    fn a_better_version_does_not_replace_a_file_you_had_already() {
        let fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("dave", OTHER, "flac", 300, true),
            ],
        )]);
        let (mut p, tid, dir) = setup(fake);
        p.search_track(tid).unwrap();
        finish_next(&mut p, dir.path(), 16_000.0, "t1");
        let mine = PathBuf::from(quality_of(&p, tid).local_path.unwrap());
        // as if it had been in the library before
        p.conn().execute("UPDATE tracks SET status = 'in_library'", []).unwrap();
        finish_next(&mut p, dir.path(), 30_000.0, "t2");
        let t = quality_of(&p, tid);
        assert_eq!(
            (status(&p, tid), t.quality_grade.as_deref()),
            (TrackStatus::Imported, Some("good"))
        );
        let better = PathBuf::from(t.local_path.unwrap());
        assert!(better != mine && better.exists() && mine.exists());
    }

    #[test]
    fn when_nothing_better_comes_the_best_file_stays_flagged() {
        let fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("dave", OTHER, "flac", 300, true),
            ],
        )]);
        let (mut p, tid, dir) = setup(fake);
        p.search_track(tid).unwrap();
        finish_next(&mut p, dir.path(), 17_500.0, "t1");
        let kept = quality_of(&p, tid).local_path.unwrap();
        // no better: deleted, the file we have stays
        let worse = finish_next(&mut p, dir.path(), 16_000.0, "t2");
        let (folder, name) = crate::library::remote_parts(&worse);
        assert!(!dir.path().join("downloads").join(folder).join(name).exists());
        let reason: String = p
            .conn()
            .query_row("SELECT fail_reason FROM candidates WHERE username = 'dave'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(reason.starts_with("not better"), "{reason}");
        let t = quality_of(&p, tid);
        assert_eq!(t.local_path.as_deref(), Some(kept.as_str()));
        assert_eq!(t.quality_search.as_deref(), Some("exhausted"));
        assert!(t.flagged() && t.held_back());
        assert_eq!(crate::actions::flagged_tracks(p.conn()).unwrap(), vec![tid]);

        // kept off sticks until accepted; the flag stays
        let export = crate::rekordbox::collect(p.conn(), &p.settings, &Default::default()).unwrap();
        assert_eq!(export.held_back, 1);
        crate::actions::accept_quality(p.conn(), tid, true).unwrap();
        let export = crate::rekordbox::collect(p.conn(), &p.settings, &Default::default()).unwrap();
        assert_eq!(export.held_back, 0);
        assert!(quality_of(&p, tid).flagged());
    }

    #[test]
    fn a_fake_you_cannot_hear_only_waits_for_real_lossless() {
        let fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("bob", SECOND, "mp3", 300, true),
            ],
        )]);
        let (mut p, tid, dir) = setup(fake);
        p.search_track(tid).unwrap();
        // a FLAC made from a 320 kbps MP3; the only other file is an MP3
        finish_next(&mut p, dir.path(), 19_600.0, "t1");
        let t = quality_of(&p, tid);
        assert_eq!(t.quality_grade.as_deref(), Some("transparent"));
        assert_eq!(t.quality_search.as_deref(), Some("exhausted"));
        assert!(!t.flagged() && !t.held_back());
        p.start_downloads().unwrap();
        assert_eq!(p.client().enqueued.borrow().len(), 1, "the MP3 isn't worth trying");
    }

    #[test]
    fn looking_again_finds_new_files_for_a_flagged_track() {
        let fake = FakeSlskd::with(&[("artist song", vec![resp("alice", GOOD, "flac", 300, true)])]);
        let (mut p, tid, dir) = setup(fake);
        p.search_track(tid).unwrap();
        finish_next(&mut p, dir.path(), 16_000.0, "t1");
        assert!(quality_of(&p, tid).flagged());

        // someone new shares it
        p.client.results.insert(
            "artist song".into(),
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("dave", OTHER, "flac", 300, true),
            ],
        );
        assert_eq!(crate::actions::look_for_better(p.conn(), &[tid]).unwrap(), 1);
        assert_eq!(quality_of(&p, tid).quality_search.as_deref(), Some("recheck"));
        p.tick().unwrap();
        assert_eq!(
            status(&p, tid),
            TrackStatus::Imported,
            "the file stays in while looking"
        );
        assert_eq!(
            p.client().enqueued.borrow().last().unwrap(),
            &("dave".to_string(), OTHER.to_string())
        );
    }

    #[test]
    fn download_anyway_accepts_whatever_comes() {
        let fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("dave", OTHER, "flac", 300, true),
            ],
        )]);
        let (mut p, tid, dir) = setup(fake);
        p.conn().execute("UPDATE tracks SET force_download = 1", []).unwrap();
        p.search_track(tid).unwrap();
        finish_next(&mut p, dir.path(), 16_000.0, "t1");
        let t = quality_of(&p, tid);
        assert_eq!(t.quality_search, None);
        assert!(t.quality_accepted && !t.held_back());
    }

    #[test]
    fn an_enqueue_error_tries_the_next_file() {
        let mut fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("bob", SECOND, "mp3", 300, true),
            ],
        )]);
        fake.fail_enqueue_for.insert("alice".into());
        let (mut p, tid, _dir) = setup(fake);
        p.search_track(tid).unwrap();
        assert_eq!(p.start_downloads().unwrap(), 1);
        assert_eq!(*p.client().enqueued.borrow(), [("bob".to_string(), SECOND.to_string())]);
    }

    #[test]
    fn queued_too_long_is_cancelled() {
        let fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("bob", SECOND, "mp3", 300, true),
            ],
        )]);
        let (mut p, tid, _dir) = setup(fake);
        p.search_track(tid).unwrap();
        p.start_downloads().unwrap();
        p.client().set_state("alice", GOOD, "Queued, Remotely", 0.0, "t1");
        let long_ago = now() - TimeDelta::minutes(i64::from(p.settings.download.queue_timeout_min) + 1);
        p.conn()
            .execute("UPDATE downloads SET last_progress_at = ?1", [format_time(long_ago)])
            .unwrap();
        assert_eq!(p.poll_downloads().unwrap().failed, 1);
        assert_eq!(*p.client().cancelled.borrow(), ["t1"]);
    }

    #[test]
    fn not_found_backs_off_and_retries_later() {
        let (mut p, tid, _dir) = setup(FakeSlskd::default());
        p.conn()
            .execute("UPDATE tracks SET title = 'Longer Title'", [])
            .unwrap();
        assert_eq!(p.search_track(tid).unwrap(), TrackStatus::NotFound);
        assert_eq!(*p.client().searches.borrow(), ["artist longer title", "longer title"]);
        assert!(p.due_track_ids(None).unwrap().is_empty());
        let past = format_time(now() - TimeDelta::seconds(1));
        p.conn()
            .execute("UPDATE tracks SET next_attempt_at = ?1", [past])
            .unwrap();
        assert_eq!(p.due_track_ids(None).unwrap(), [tid]);
    }

    #[test]
    fn a_low_score_goes_to_review() {
        // the right file, but 15 s longer, from a slow peer with no free slot: below the auto threshold
        let mut r = resp("slowpoke", SECOND, "mp3", 315, false);
        r.upload_speed = 1000;
        r.queue_length = 500;
        let (mut p, tid, _dir) = setup(FakeSlskd::with(&[("artist song", vec![r])]));
        assert_eq!(p.search_track(tid).unwrap(), TrackStatus::NeedsReview);
        assert_eq!(p.start_downloads().unwrap(), 0);
    }

    #[test]
    fn the_daily_cap_stops_searching_without_losing_the_track() {
        let (mut p, tid, _dir) = setup(FakeSlskd::default());
        p.settings.search.daily_cap = 1;
        p.conn()
            .execute("UPDATE tracks SET title = 'Longer Title'", [])
            .unwrap();
        let err = p.search_track(tid).unwrap_err(); // the first query is allowed, the second hits the cap
        assert!(err.to_string().contains("daily search cap"), "{err}");
        assert_eq!(*p.client().searches.borrow(), ["artist longer title"]);
        assert_eq!(status(&p, tid), TrackStatus::New); // not stuck in "searching"
        assert_eq!(p.time_until_search_allowed().unwrap(), None);
    }

    #[test]
    fn tracks_already_in_the_library_are_skipped() {
        let (mut p, _, dir) = setup(FakeSlskd::default());
        p.conn().execute("DELETE FROM tracks", []).unwrap();
        let collection = dir.path().join("collection");
        testutil::flac(&collection.join("Kesta - Lowfield.flac"), &[]);
        p.settings.library.scan_dirs = vec![collection.clone()];
        library_index::scan(&mut p.conn, &[p.settings.library_dir.clone(), collection]).unwrap();
        let have = rows::track(p.conn(), "Kesta", "Lowfield", None, None);
        let want = rows::track(p.conn(), "Kesta", "Other", None, None);
        let forced = rows::track(p.conn(), "Kesta", "Lowfield", Some("x"), None);
        p.conn()
            .execute("UPDATE tracks SET force_download = 1 WHERE id = ?1", [forced])
            .unwrap();

        assert_eq!(p.mark_in_library(None).unwrap(), 1);
        assert_eq!(p.mark_in_library(None).unwrap(), 0); // nothing changed: nothing re-checked
        assert_eq!(status(&p, have), TrackStatus::InLibrary);
        let path: String = p
            .conn()
            .query_row("SELECT local_path FROM tracks WHERE id = ?1", [have], |r| r.get(0))
            .unwrap();
        assert!(path.ends_with("Kesta - Lowfield.flac"));
        assert_eq!(status(&p, want), TrackStatus::New);
        assert!(
            p.due_track_ids(None)
                .unwrap()
                .iter()
                .all(|&id| status(&p, id) == TrackStatus::New)
        );

        p.settings.library.skip_existing = false;
        p.lib_generation = None;
        assert_eq!(p.mark_in_library(None).unwrap(), 0);
    }

    #[test]
    fn an_outage_costs_no_track_its_files() {
        let peers = (0..5)
            .map(|i| resp(&format!("u{i}"), GOOD, "flac", 300, true))
            .collect();
        let (mut p, tid, _dir) = setup(FakeSlskd::with(&[("artist song", peers)]));
        p.search_track(tid).unwrap();
        p.client().offline.set(true);
        for _ in 0..3 {
            assert!(p.start_downloads().is_err());
        }
        assert_eq!(status(&p, tid), TrackStatus::Matched);
        let failed: i64 = p
            .conn()
            .query_row("SELECT count(*) FROM candidates WHERE failed = 1", [], |r| r.get(0))
            .unwrap();
        assert_eq!(failed, 0);
        // back again: it just goes on
        p.client().offline.set(false);
        assert_eq!(p.start_downloads().unwrap(), 1);
    }

    #[test]
    fn searching_again_stops_the_running_download() {
        let fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("bob", SECOND, "mp3", 300, true),
            ],
        )]);
        let (mut p, tid, _dir) = setup(fake);
        p.search_track(tid).unwrap();
        p.start_downloads().unwrap();
        p.client().set_state("alice", GOOD, "InProgress", 40.0, "t1");
        p.poll_downloads().unwrap();

        crate::actions::search_again(p.conn(), tid, None).unwrap();
        assert_eq!(status(&p, tid), TrackStatus::New);
        p.search_track(tid).unwrap(); // finds alice's file again, but that one was given up
        p.poll_downloads().unwrap();
        assert_eq!(*p.client().cancelled.borrow(), ["t1"]);
        p.poll_downloads().unwrap();
        assert_eq!(p.client().cancelled.borrow().len(), 1, "told once");
        p.start_downloads().unwrap();
        let users: Vec<String> = p.client().enqueued.borrow().iter().map(|e| e.0.clone()).collect();
        assert_eq!(users, ["alice", "bob"]);
    }

    #[test]
    fn a_new_search_keeps_the_row_of_a_running_download() {
        let fake = FakeSlskd::with(&[("artist song", vec![resp("alice", GOOD, "flac", 300, true)])]);
        let (mut p, tid, dir) = setup(fake);
        p.search_track(tid).unwrap();
        p.start_downloads().unwrap();
        p.search_track(tid).unwrap();
        downloaded(dir.path(), GOOD);
        p.client().set_state("alice", GOOD, "Completed, Succeeded", 100.0, "t1");
        assert_eq!(p.poll_downloads().unwrap().imported, 1);
    }

    #[test]
    fn a_download_that_cannot_be_filed_does_not_hold_up_the_others() {
        const TUNE: &str = "@@b\\M\\Other - Tune.flac";
        let fake = FakeSlskd::with(&[
            ("artist song", vec![resp("alice", GOOD, "flac", 300, true)]),
            ("other tune", vec![resp("bob", TUNE, "flac", 300, true)]),
        ]);
        let (mut p, first, dir) = setup(fake);
        let second = rows::track(p.conn(), "Other", "Tune", None, Some(300.0));
        for id in [first, second] {
            p.search_track(id).unwrap();
        }
        p.start_downloads().unwrap();
        for (user, file, id) in [("alice", GOOD, "t1"), ("bob", TUNE, "t2")] {
            downloaded(dir.path(), file);
            p.client().set_state(user, file, "Completed, Succeeded", 100.0, id);
        }
        // the first one's folder can't be made: a file is in the way
        let src = rows::source(p.conn(), "Likes");
        rows::item(p.conn(), src, first, Some(0));
        let blocked = testutil::write(&dir.path().join("blocked"), b"x");
        p.conn()
            .execute(
                "UPDATE sources SET folder = ?1",
                [blocked.join("sub").to_str().unwrap()],
            )
            .unwrap();
        let error = p.poll_downloads().unwrap_err();
        assert!(format!("{error:#}").contains("Song.flac"), "{error:#}");
        assert_eq!(status(&p, second), TrackStatus::Imported);
        assert_eq!(status(&p, first), TrackStatus::Downloading);
        // once the folder can be made, it's filed too
        std::fs::remove_file(&blocked).unwrap();
        assert_eq!(p.poll_downloads().unwrap().imported, 1);
        assert_eq!(status(&p, first), TrackStatus::Imported);
    }

    #[test]
    fn a_better_version_of_a_file_you_had_already_leaves_yours_in_place() {
        let fake = FakeSlskd::with(&[("artist song", vec![resp("alice", GOOD, "flac", 300, true)])]);
        let (mut p, tid, dir) = setup(fake);
        let mine = testutil::write(&dir.path().join("library/mine.mp3"), &testutil::minimal_mp3());
        p.conn()
            .execute(
                "UPDATE tracks SET status = 'in_library', local_path = ?1, quality_grade = 'audible'",
                [mine.to_str().unwrap()],
            )
            .unwrap();
        crate::actions::look_for_better(p.conn(), &[tid]).unwrap();
        p.tick().unwrap(); // searches, and starts the download
        assert_eq!(p.client().enqueued.borrow().len(), 1);
        assert_eq!(status(&p, tid), TrackStatus::InLibrary);
        // it fails: yours is still the track's file
        p.client().set_state("alice", GOOD, "Completed, Errored", 0.0, "t1");
        p.poll_downloads().unwrap();
        assert_eq!(status(&p, tid), TrackStatus::InLibrary);
        assert!(mine.exists());
        let search: String = p
            .conn()
            .query_row("SELECT quality_search FROM tracks", [], |r| r.get(0))
            .unwrap();
        assert_eq!(search, "exhausted");
    }
}
