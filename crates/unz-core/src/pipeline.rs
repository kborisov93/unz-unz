//! The track lifecycle: search -> pick -> download -> import.
//!
//! ```text
//! new / not_found (retry due) --search--> matched | needs_review | not_found
//! matched --start_downloads--> downloading --poll--> imported
//!                                          \-> (failed) next candidate, else needs_review / not_found
//! needs_review --pick (in the app)--> downloading
//! ```
//!
//! No transaction is held across a network call, so the app and the `unz`
//! command can share the SQLite file while this runs.

use std::collections::{HashMap, HashSet};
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
            lib_generation: None,
            lib_checked: HashSet::new(),
            playlists_dirty: false,
        }
    }

    pub fn with_sleep(mut self, sleep: impl Fn(Duration) + Send + 'static) -> Self {
        self.sleep = Box::new(sleep);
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
    fn search_history(&self) -> Result<(u32, Option<NaiveDateTime>)> {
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
            self.search_gate()?;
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
        let (mut ok, near): (Vec<Found>, Vec<Found>) = found
            .into_iter()
            .filter(|f| !failed.contains(&f.key()))
            .partition(Found::ok);
        ok.sort_by(|a, b| b.score.total_cmp(&a.score)); // stable: equal scores keep their order
        ok.truncate(m.keep_candidates);
        let near: Vec<Found> = near.into_iter().take(m.keep_near_misses).collect();

        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM candidates WHERE track_id = ?1 AND failed = 0", [track_id])?;
        let created = format_time(now());
        for f in ok.iter().chain(&near) {
            tx.execute(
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
            let active: i64 = self.conn.query_row(
                "SELECT count(*) FROM downloads WHERE state IN ('queued', 'in_progress')",
                [],
                |r| r.get(0),
            )?;
            if active as usize >= self.settings.download.max_active {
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
            let Some(track_id) = next else { return Ok(started) };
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

    /// Queues one specific candidate (also used when you pick a file in the app).
    pub fn download_candidate(&mut self, track_id: i64, candidate_id: i64) -> Result<bool> {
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
            "INSERT INTO downloads (track_id, candidate_id, state, progress, last_progress_at, started_at)
             VALUES (?1, ?2, 'queued', 0, ?3, ?3)",
            params![track_id, candidate_id, t],
        )?;
        update_status(&self.conn, track_id, TrackStatus::Downloading, None)?;
        log::info!("queued {} from {username}", short_name(&filename));
        Ok(true)
    }

    /// Checks every active download with slskd: imports finished ones, fails
    /// broken ones, and gives up on peers that queue us forever or stall.
    pub fn poll_downloads(&mut self) -> Result<PollResult> {
        let mut res = PollResult::default();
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
        if active.is_empty() {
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
                } else if self.import(download_id, tr)? {
                    res.imported += 1;
                    self.forget_transfer(tr); // keeps slskd's list tidy
                } else {
                    res.failed += 1;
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
        Ok(res)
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
        let (track_id, username, filename, size): (i64, String, String, i64) = self.conn.query_row(
            "SELECT d.track_id, c.username, c.filename, c.size FROM downloads d
             JOIN candidates c ON c.id = d.candidate_id WHERE d.id = ?1",
            [download_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let downloads_dir = &self.settings.slskd.downloads_dir;
        let Some(src) = find_download(downloads_dir, &filename, u64::try_from(size).ok()) else {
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

        let (artist, title, mix, forced): (String, String, Option<String>, bool) = self.conn.query_row(
            "SELECT artist, title, mix, coalesce(force_download, 0) FROM tracks WHERE id = ?1",
            [track_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;

        // is it really what it claims to be? ("Download anyway" keeps it whatever it is)
        let checked = if self.settings.quality.check_downloads {
            match quality::check_file(&src) {
                Ok(checked) => Some(checked),
                Err(e) => {
                    log::warn!("quality check failed for {}: {e:#}", src.display());
                    None
                }
            }
        } else {
            None
        };
        if let Some((report, _)) = &checked
            && report.verdict == quality::Verdict::Fake
            && self.settings.quality.reject_fakes
            && !forced
        {
            log::info!("rejected {}: {}", short_name(&filename), report.note);
            if let Err(e) = std::fs::remove_file(&src) {
                log::warn!("could not delete {}: {e}", src.display());
            }
            self.fail_download(download_id, &format!("fake: {}", report.note), Some(tr))?;
            return Ok(false);
        }
        // where it came from, oldest source first; the first source with a folder decides where it goes
        let items: Vec<(Option<String>, Option<String>)> = self
            .conn
            .prepare(
                "SELECT i.source_url, s.folder FROM source_items i JOIN sources s ON s.id = i.source_id
                 WHERE i.track_id = ?1 ORDER BY i.added_at, i.id",
            )?
            .query_map([track_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        let urls: Vec<String> = items
            .iter()
            .filter_map(|(url, _)| url.clone())
            .filter(|u| !u.is_empty())
            .collect();
        let folder = items
            .iter()
            .find_map(|(_, folder)| folder.clone().filter(|f| !f.is_empty()));
        let info = TagInfo {
            artist: &artist,
            title: &title,
            mix: mix.as_deref(),
            source_urls: &urls,
            track_id,
        };
        let dest = import_file(&src, &folder_for(&self.settings.library_dir, folder.as_deref()), &info)?;

        let t = format_time(now());
        self.conn.execute(
            "UPDATE downloads SET state = 'succeeded', finished_at = ?1, progress = 100, slskd_state = ?2
             WHERE id = ?3",
            params![t, tr.state, download_id],
        )?;
        self.conn.execute(
            "UPDATE tracks SET status = 'imported', local_path = ?1, error = NULL, soulseek_user = ?2,
                 soulseek_path = ?3, imported_at = ?4, updated_at = ?4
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
        library_index::add_file(&self.conn, &dest)?;
        if let Some((report, audio)) = checked {
            quality::store(&self.conn, &dest, &report)?;
            let picture = quality::spectrogram_path(&self.settings.data_dir(), &dest);
            if let Err(e) = quality::save_spectrogram(&audio, &picture) {
                log::warn!("spectrogram of {}: {e:#}", dest.display());
            }
        }
        self.playlists_dirty = true;
        log::info!("imported {}", dest.file_name().unwrap_or_default().to_string_lossy());
        Ok(true)
    }

    // ------------------------------------------------------------------- tick

    /// One worker step: progress downloads, start new ones, search one due track.
    pub fn tick(&mut self) -> Result<()> {
        self.mark_in_library(None)?;
        self.poll_downloads()?;
        self.start_downloads()?;
        if self.playlists_dirty {
            self.write_playlists()?;
        }
        if self.time_until_search_allowed()? == Some(Duration::ZERO)
            && let Some(&track_id) = self.due_track_ids(Some(1))?.first()
        {
            let status = self.search_track(track_id)?;
            log::info!("track {track_id} -> {status}");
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
    }

    impl Soulseek for FakeSlskd {
        fn search(&self, text: &str, _: &SearchLimits) -> Result<Vec<SearchResponse>> {
            self.searches.borrow_mut().push(text.into());
            Ok(self.results.get(text).cloned().unwrap_or_default())
        }
        fn enqueue_download(&self, username: &str, filename: &str, _: i64) -> Result<()> {
            if self.fail_enqueue_for.contains(username) {
                bail!("peer offline");
            }
            self.enqueued.borrow_mut().push((username.into(), filename.into()));
            Ok(())
        }
        fn downloads(&self) -> Result<Vec<Transfer>> {
            Ok(self.transfers.borrow().clone())
        }
        fn cancel_download(&self, _: &str, transfer_id: &str) -> Result<()> {
            self.cancelled.borrow_mut().push(transfer_id.into());
            self.transfers.borrow_mut().retain(|t| t.id != transfer_id);
            Ok(())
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
        let key = library_index::indexed_key(p.conn(), &std::fs::canonicalize(&dest).unwrap()).unwrap();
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

    #[test]
    fn a_fake_lossless_download_is_deleted_and_the_next_file_tried() {
        let fake = FakeSlskd::with(&[(
            "artist song",
            vec![
                resp("alice", GOOD, "flac", 300, true),
                resp("bob", SECOND, "mp3", 300, true),
            ],
        )]);
        let (mut p, tid, dir) = setup(fake);
        p.search_track(tid).unwrap();
        p.start_downloads().unwrap();
        // "FLAC" whose sound stops at 16 kHz: an MP3 in disguise
        let (folder, name) = crate::library::remote_parts(GOOD);
        let file = dir.path().join("downloads").join(folder).join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        let quiet: Vec<f32> = testutil::noise(44_100 * 3).iter().map(|x| x * 0.3).collect();
        crate::decode::write_wav(&file, 44_100, &testutil::brickwall(&quiet, 44_100.0, 16_000.0)).unwrap();

        p.client().set_state("alice", GOOD, "Completed, Succeeded", 100.0, "t1");
        assert_eq!(p.poll_downloads().unwrap().failed, 1);
        assert!(!file.exists(), "the fake is deleted");
        let reason: String = p
            .conn()
            .query_row("SELECT fail_reason FROM candidates WHERE username = 'alice'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(reason.starts_with("fake: cut at 16"), "{reason}");
        assert_eq!(status(&p, tid), TrackStatus::Matched);
        p.start_downloads().unwrap();
        assert_eq!(
            p.client().enqueued.borrow().last().unwrap(),
            &("bob".to_string(), SECOND.to_string())
        );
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
}
