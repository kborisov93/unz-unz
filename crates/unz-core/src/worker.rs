//! The background worker: now and then it syncs the sources and rescans the
//! library; every few seconds it searches one track and moves downloads along.
//!
//! Work that doesn't need Soulseek runs beside it, in *lanes*: threads that keep
//! going while there's work and sleep when there's none. Several analysis lanes
//! (tempo, key, the sound model: a couple of seconds of computing per file) work
//! on different files at once, and one lane fetches pictures and online tags at
//! the pace MusicBrainz allows. Before, all of it took turns with the searches,
//! one file per 10-second round, which left a big library waiting for days.
//!
//! Everything runs off the window's thread, so slow work never freezes it. The
//! window reads the state through `Worker::state()`.

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::NaiveDateTime;
use rusqlite::Connection;

use crate::analysis;
use crate::config::Settings;
use crate::db::{Database, now};
use crate::library_index;
use crate::own_playlists;
use crate::pipeline::Pipeline;
use crate::quality;
use crate::slskd::SlskdClient;
use crate::slskd_manager::SlskdManager;
use crate::sources::YtDlp;
use crate::sync::sync_all;
use crate::tagging::{self, online};

/// Minutes until the next sync. After one where no source could be read (the
/// app was opened before the network was there) it's sooner than usual: 10
/// minutes, then 20, 40... up to the usual time.
fn sync_interval(usual: u32, failed: u32) -> u32 {
    match failed {
        0 => usual,
        n => usual.min(10 << (n - 1).min(10)),
    }
}

/// What the worker is doing, for the window.
#[derive(Debug, Clone, Default)]
pub struct WorkerState {
    pub running: bool,
    pub downloads_paused: bool,
    pub sync_paused: bool,
    pub last_tick: Option<NaiveDateTime>,
    pub last_sync: Option<NaiveDateTime>,
    pub last_scan: Option<NaiveDateTime>,
    pub library_files: Option<usize>,
    pub last_error: Option<String>,
    /// The lanes' latest problems, by lane ("analysis 2", "pictures and tags").
    pub lane_errors: BTreeMap<String, String>,
    /// How many files are analysed at once.
    pub analysis_threads: usize,
    /// The files being analysed right now, by lane.
    pub analysing: BTreeMap<String, PathBuf>,
    /// When the last files were done, to tell how fast it goes.
    analysed_at: VecDeque<Instant>,
    /// Searches in the last 24 hours, and the most allowed (`search.daily_cap`).
    pub searches_today: Option<(u32, u32)>,
    /// What our slskd shares with others, as of its last scan.
    pub shared: Option<crate::slskd::Shared>,
}

/// How many finished files the speed is worked out from.
const PACE_OF: usize = 60;

impl WorkerState {
    /// Files analysed a minute lately; `None` until a few are done.
    pub fn pace(&self) -> Option<f64> {
        let (first, last) = (self.analysed_at.front()?, self.analysed_at.back()?);
        let minutes = last.duration_since(*first).as_secs_f64() / 60.0;
        (self.analysed_at.len() > 5 && minutes > 0.0).then(|| (self.analysed_at.len() - 1) as f64 / minutes)
    }

    fn analysed(&mut self) {
        let now = Instant::now();
        // after a pause it starts again: the time in between isn't the speed
        if self
            .analysed_at
            .back()
            .is_some_and(|t| t.elapsed() > Duration::from_secs(120))
        {
            self.analysed_at.clear();
        }
        self.analysed_at.push_back(now);
        if self.analysed_at.len() > PACE_OF {
            self.analysed_at.pop_front();
        }
    }

    /// The state without what changes all the time while files are analysed (that is
    /// shown apart), to tell whether anything else did.
    pub fn at_rest(&self) -> WorkerState {
        WorkerState {
            last_tick: None,
            analysing: BTreeMap::new(),
            analysed_at: VecDeque::new(),
            ..self.clone()
        }
    }

    /// Everything that went wrong lately, for the window; `None` if nothing.
    pub fn problems(&self) -> Option<String> {
        let all: Vec<&str> = self
            .last_error
            .iter()
            .map(String::as_str)
            .chain(self.lane_errors.values().map(String::as_str))
            .collect();
        (!all.is_empty()).then(|| all.join("; "))
    }
}

/// Lets the window stop the worker or wake it early.
#[derive(Default)]
struct Control {
    stop: Mutex<bool>,
    wake: Condvar,
    sync_requested: AtomicBool,
    scan_requested: AtomicBool,
}

impl Control {
    /// Sleeps for `d`, or less if someone calls `wake_up` or `stop`.
    fn sleep(&self, d: Duration) {
        let stopped = self.stop.lock().unwrap();
        if !*stopped {
            let _ = self.wake.wait_timeout(stopped, d).unwrap();
        }
    }

    fn stopped(&self) -> bool {
        *self.stop.lock().unwrap()
    }

    fn wake_up(&self) {
        self.wake.notify_all();
    }
}

pub struct Worker {
    state: Arc<Mutex<WorkerState>>,
    control: Arc<Control>,
    threads: Vec<JoinHandle<()>>,
}

impl Worker {
    /// Starts the worker thread. With a manager, searching and downloading wait
    /// until slskd is ready; syncing and scanning don't need it.
    pub fn spawn(db: Database, base: Settings, manager: Option<Arc<SlskdManager>>) -> Worker {
        let state = Arc::new(Mutex::new(WorkerState {
            running: true,
            ..Default::default()
        }));
        let control = Arc::new(Control::default());
        let mut threads = Vec::new();
        let analysis_threads = base.analysis.thread_count();
        state.lock().unwrap().analysis_threads = analysis_threads;
        for n in 1..=analysis_threads {
            let lane = Lane::new(format!("analysis {n}"), &db, &base, &state, &control);
            let desk = Desk {
                lane: lane.name.clone(),
                state: state.clone(),
            };
            threads.push(spawn(&lane.name.clone(), move || {
                lane.run(move |conn, settings, errors| analyse_one(conn, settings, &desk, errors))
            }));
        }
        let lane = Lane::new("pictures and tags".into(), &db, &base, &state, &control);
        threads.push(spawn("pictures and tags", move || {
            let web = online::UreqWeb::default();
            let mut tried = (None, None);
            lane.run(move |conn, settings, errors| look_up_one(conn, settings, &web, &mut tried, errors))
        }));
        {
            let (state, control) = (state.clone(), control.clone());
            threads.push(spawn("worker", move || run(db, base, manager, &state, &control)));
        }
        Worker {
            state,
            control,
            threads,
        }
    }

    pub fn state(&self) -> WorkerState {
        self.state.lock().unwrap().clone()
    }

    /// Sync all sources at the next chance, even if syncing is paused.
    pub fn request_sync(&self) {
        self.control.sync_requested.store(true, Ordering::Relaxed);
        self.control.wake_up();
    }

    pub fn request_scan(&self) {
        self.control.scan_requested.store(true, Ordering::Relaxed);
        self.control.wake_up();
    }

    /// Tick now instead of at the next interval (e.g. after you pick a file).
    pub fn wake_up(&self) {
        self.control.wake_up();
    }
}

impl Worker {
    /// Tells the threads to stop, without waiting for them.
    pub fn ask_to_stop(&self) {
        *self.control.stop.lock().unwrap() = true;
        self.control.wake_up();
    }

    /// Stops the threads for the program to end: waits for them at most
    /// `patience`. One in the middle of something long (a list being synced, a
    /// download of the sound model) is left behind, to end with the program; it
    /// can't be cut off while it writes a music file (`library::no_more_writing`),
    /// and SQLite undoes what a thread didn't finish. Nothing may write music
    /// files after this.
    pub fn stop_within(mut self, patience: Duration) {
        self.ask_to_stop();
        let threads = std::mem::take(&mut self.threads);
        let deadline = Instant::now() + patience;
        while threads.iter().any(|t| !t.is_finished()) {
            if Instant::now() >= deadline {
                log::info!("closing without waiting for the work in progress");
                crate::library::no_more_writing();
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Worker {
    /// Stops the thread and waits for it: at most until the current network call returns.
    fn drop(&mut self) {
        self.ask_to_stop();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn run(
    db: Database,
    base: Settings,
    manager: Option<Arc<SlskdManager>>,
    state: &Mutex<WorkerState>,
    control: &Arc<Control>,
) {
    let mut pipeline: Option<Pipeline<SlskdClient>> = None;
    let mut slskd_key = (String::new(), String::new());
    let (mut last_sync, mut last_scan): (Option<Instant>, Option<Instant>) = (None, None);
    // how often in a row no source could be read (offline?)
    let mut failed_syncs = 0;
    let mut tick_s = base.worker.tick_s;
    // the user's own playlists as they were written last
    let mut own_lists = None;
    // the library as of slskd's last share scan (files, newest id), and when that was
    let mut shared_library: Option<(i64, i64)> = None;
    let mut last_share_scan: Option<Instant> = None;

    while !control.stopped() {
        // Each step stands alone: an error or even a crash in one is logged and
        // shown in the window, and the others still run. (Before, one failing
        // step ended the round, and a crash ended the worker for good.)
        let mut errors: Vec<String> = Vec::new();
        let setup = step("reading the settings", &mut errors, || -> Result<Settings> {
            let settings = base.with_overrides(&db.connect()?)?; // changes in the app apply right away
            let key = (settings.slskd.url.clone(), settings.slskd.api_key.clone());
            if pipeline.is_none() || key != slskd_key {
                let client = SlskdClient::new(&key.0, &key.1);
                let (sleeper, stop) = (control.clone(), control.clone());
                pipeline = Some(
                    Pipeline::new(db.connect()?, client, settings.clone())
                        .with_sleep(move |d| sleeper.sleep(d))
                        .with_stop(move || stop.stopped()),
                );
                slskd_key = key;
                // this thread runs the searches, so none is in progress right now
                let recovered = pipeline.as_ref().unwrap().recover_interrupted_searches()?;
                if recovered > 0 {
                    log::info!("{recovered} interrupted searches queued again");
                }
            }
            Ok(settings)
        });
        if let (Some(settings), Some(pipe)) = (setup, pipeline.as_mut()) {
            tick_s = settings.worker.tick_s;
            pipe.settings = settings.clone();
            {
                let mut s = state.lock().unwrap();
                s.downloads_paused = settings.worker.downloads_paused;
                s.sync_paused = settings.worker.sync_paused;
            }
            let due = |last: Option<Instant>, minutes: u32| {
                last.is_none_or(|t| t.elapsed().as_secs() >= u64::from(minutes) * 60)
            };

            if control.scan_requested.swap(false, Ordering::Relaxed) || due(last_scan, settings.library.rescan_min) {
                last_scan = Some(Instant::now());
                step("scanning the library", &mut errors, || {
                    let mut dirs: Vec<PathBuf> = vec![settings.library_dir.clone()];
                    dirs.extend(settings.library.scan_dirs.iter().cloned());
                    let res = library_index::scan(pipe.conn_mut(), &dirs)?;
                    let mut s = state.lock().unwrap();
                    s.last_scan = Some(now());
                    s.library_files = Some(res.files);
                    if res.added + res.updated + res.removed > 0 {
                        log::info!(
                            "library scan: {} files ({} new, {} changed, {} gone)",
                            res.files,
                            res.added,
                            res.updated,
                            res.removed
                        );
                    }
                    for dir in &res.missing_dirs {
                        log::warn!("library scan: folder not found: {dir}");
                    }
                    Ok(())
                });
            }

            let interval = sync_interval(settings.worker.sync_interval_min, failed_syncs);
            let sync_due = !settings.worker.sync_paused && due(last_sync, interval);
            if control.sync_requested.swap(false, Ordering::Relaxed) || sync_due {
                last_sync = Some(Instant::now());
                failed_syncs += 1; // until one worked
                step("syncing the sources", &mut errors, || {
                    let yt_dlp = YtDlp::ensure()?;
                    let stopped = || control.stopped();
                    let outcomes = sync_all(pipe.conn_mut(), None, &yt_dlp, &settings.bandcamp, &stopped)?;
                    if outcomes.is_empty() || outcomes.iter().any(|o| o.result.is_ok()) {
                        failed_syncs = 0;
                    }
                    for outcome in outcomes {
                        match outcome.result {
                            Err(e) => log::warn!("sync {} failed: {e}", outcome.label),
                            Ok(r) if r.new_items > 0 => {
                                log::info!("sync {}: {} new items", outcome.label, r.new_items)
                            }
                            Ok(_) => {}
                        }
                    }
                    state.lock().unwrap().last_sync = Some(now());
                    pipe.playlists_dirty = true;
                    Ok(())
                });
            }

            let slskd_ready = manager.as_ref().is_none_or(|m| m.ready());
            step("downloads", &mut errors, || {
                if !slskd_ready {
                    pipe.mark_in_library(None)?;
                } else if !settings.worker.downloads_paused {
                    pipe.tick()?;
                } else {
                    pipe.poll_downloads()?; // paused: no new searches or downloads, but finish the running ones
                }
                Ok(())
            });
            // changed in the app or with `unz playlist`
            step("your playlists", &mut errors, || {
                let own = own_playlists::all(pipe.conn_mut())?;
                if own_lists.as_ref() != Some(&own) {
                    own_lists = Some(own);
                    pipe.playlists_dirty = true;
                }
                Ok(())
            });
            if pipe.playlists_dirty {
                step("writing the playlists", &mut errors, || pipe.write_playlists());
            }
            // slskd scans the shared folders only when asked: after new tracks
            // arrive, at most every 10 minutes (else others can't see them)
            if manager.as_ref().is_some_and(|m| m.ready()) {
                step("sharing", &mut errors, || {
                    let library: (i64, i64) = pipe.conn_mut().query_row(
                        "SELECT count(*), coalesce(max(id), 0) FROM library_files",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )?;
                    if shared_library != Some(library) && last_share_scan.is_none_or(|t| t.elapsed().as_secs() >= 600) {
                        pipe.client().rescan_shares()?;
                        log::debug!("asked slskd to rescan the shared folders");
                        (shared_library, last_share_scan) = (Some(library), Some(Instant::now()));
                    }
                    state.lock().unwrap().shared = Some(pipe.client().shared()?);
                    Ok(())
                });
            }
            if let Some((count, _)) = step("counting searches", &mut errors, || pipe.search_history()) {
                state.lock().unwrap().searches_today = Some((count, settings.search.daily_cap));
            }
        }

        {
            let mut s = state.lock().unwrap();
            s.last_tick = Some(now());
            s.last_error = (!errors.is_empty()).then(|| errors.join("; "));
        }
        control.sleep(Duration::from_secs_f64(tick_s.max(0.5)));
    }
    state.lock().unwrap().running = false;
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) -> JoinHandle<()> {
    thread::Builder::new()
        .name(format!("unz {name}"))
        .spawn(f)
        .expect("starting a worker thread")
}

/// A thread that does one kind of work over and over while there is some, and
/// sleeps a round (`worker.tick_s`) when there's none.
struct Lane {
    name: String,
    db: Database,
    base: Settings,
    state: Arc<Mutex<WorkerState>>,
    control: Arc<Control>,
}

impl Lane {
    fn new(
        name: String,
        db: &Database,
        base: &Settings,
        state: &Arc<Mutex<WorkerState>>,
        control: &Arc<Control>,
    ) -> Lane {
        Lane {
            name,
            db: db.clone(),
            base: base.clone(),
            state: state.clone(),
            control: control.clone(),
        }
    }

    /// `work` does one piece of work and says whether there was any.
    fn run(self, mut work: impl FnMut(&Connection, &Settings, &mut Vec<String>) -> bool) {
        let mut conn: Option<Connection> = None;
        while !self.control.stopped() {
            let mut errors = Vec::new();
            let mut busy = false;
            let ready = step("opening the database", &mut errors, || match conn.take() {
                Some(c) => Ok(c),
                None => self.db.connect(),
            });
            if let Some(c) = ready {
                // changes in the app apply right away
                if let Some(settings) = step("reading the settings", &mut errors, || self.base.with_overrides(&c)) {
                    busy = work(&c, &settings, &mut errors);
                }
                conn = Some(c);
            }
            {
                let mut s = self.state.lock().unwrap();
                if errors.is_empty() {
                    s.lane_errors.remove(&self.name);
                } else {
                    s.lane_errors.insert(self.name.clone(), errors.join("; "));
                }
            }
            if !busy {
                let tick = self.base.worker.tick_s.max(0.5);
                self.control.sleep(Duration::from_secs_f64(tick));
            }
        }
    }
}

/// Where a lane shows which file it's working on.
struct Desk {
    lane: String,
    state: Arc<Mutex<WorkerState>>,
}

impl Desk {
    /// Shows `path` until the answer is dropped.
    fn show(&self, path: &Path) -> Shown<'_> {
        let mut state = self.state.lock().unwrap();
        state.analysing.insert(self.lane.clone(), path.to_path_buf());
        Shown(self)
    }
}

struct Shown<'a>(&'a Desk);

impl Drop for Shown<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap_or_else(|e| e.into_inner());
        state.analysing.remove(&self.0.lane);
        state.analysed();
    }
}

/// Lets the sound model hear an analysed file. False if there's no model (it couldn't
/// be downloaded): the file then waits for it.
fn hear_one(conn: &Connection, settings: &Settings, path: &Path, errors: &mut Vec<String>) -> bool {
    let model = step("the sound model", errors, || {
        crate::sound::model::shared(settings).map(drop)
    });
    if model.is_none() {
        return false;
    }
    if step("the sound model", errors, || {
        crate::sound::process(conn, settings, path)
    })
    .is_none()
    {
        // don't stumble over the same file again and again
        let _ = crate::sound::mark_unheard(conn, path);
    }
    true
}

/// The analysis lane's work: one library file. First those the user asked for, then
/// (unless paused) those that need the spectrum check and the analysis, then those only
/// the sound model hasn't heard. False when there's nothing to do.
fn analyse_one(conn: &Connection, settings: &Settings, desk: &Desk, errors: &mut Vec<String>) -> bool {
    if let Some(path) = step("analysis", errors, || analysis::next_asked(conn)).flatten() {
        // another lane may have taken it a moment ago: then just look again
        let Some(_claim) = analysis::claim(&path) else {
            return true;
        };
        let _shown = desk.show(&path);
        // asked for, so it's done even if the analysis is off otherwise
        let mut settings = settings.clone();
        settings.analysis.enabled = true;
        analyse_file(conn, &settings, &path, errors);
        step("analysis", errors, || {
            analysis::take_back(conn, std::slice::from_ref(&path))
        });
        return true;
    }
    if settings.worker.analysis_paused {
        return false;
    }
    if (settings.quality.check_downloads || settings.analysis.enabled)
        && let Some(path) = step("analysis", errors, || analysis::next_unprocessed(conn, settings)).flatten()
    {
        let Some(_claim) = analysis::claim(&path) else {
            return true;
        };
        let _shown = desk.show(&path);
        analyse_file(conn, settings, &path, errors);
        return true;
    }
    // files analysed earlier, before the model (or this version of it) was there
    if settings.sound.enabled
        && let Some(path) = step("the sound model", errors, || crate::sound::next_unheard(conn)).flatten()
    {
        let Some(_claim) = analysis::claim(&path) else {
            return true;
        };
        let _shown = desk.show(&path);
        return hear_one(conn, settings, &path, errors);
    }
    false
}

/// The spectrum check, the analysis and the sound model on one file.
fn analyse_file(conn: &Connection, settings: &Settings, path: &Path, errors: &mut Vec<String>) {
    let done = step("analysis", errors, || {
        let done = analysis::process(conn, path, settings)?;
        if let Some(a) = &done.analysis
            && let Err(e) = tagging::write_analysis(conn, settings, path, a)
        {
            log::warn!("could not tag {}: {e:#}", path.display());
        }
        if let Some(report) = &done.quality {
            if report.verdict != quality::Verdict::Ok {
                log::info!("{}: {}", path.display(), report.note);
            }
            crate::pipeline::grade_file(conn, settings, path, report)?;
        }
        Ok(done.analysis.is_some())
    });
    match done {
        // at once, not after the whole library: that takes hours
        Some(true) if settings.sound.enabled => {
            hear_one(conn, settings, path, errors);
        }
        Some(_) => {}
        None => {
            // don't stumble over the same file again and again
            let _ = analysis::mark_failed(conn, path, errors.last().map_or("failed", |e| e));
        }
    }
}

/// The lookup lane's work: one track's picture and one track's online tags.
/// `tried` holds the last of each: one that comes straight back (the lookup
/// failed, e.g. offline) waits a round instead of being asked again at once.
fn look_up_one(
    conn: &Connection,
    settings: &Settings,
    web: &online::UreqWeb,
    tried: &mut (Option<i64>, Option<i64>),
    errors: &mut Vec<String>,
) -> bool {
    let mut busy = false;
    let picture = step("pictures", errors, || crate::artwork::next_without_art(conn)).flatten();
    if picture.is_some() && picture == tried.0 {
        tried.0 = None; // again next round
    } else if let Some(track_id) = picture {
        tried.0 = Some(track_id);
        busy = true;
        if let Some(Err(e)) = step("pictures", errors, || {
            Ok(crate::artwork::fill(conn, settings, web, track_id))
        }) {
            log::info!("picture for track {track_id}: {e:#}");
        }
    }
    if settings.tagging.online {
        let track = step("tags", errors, || online::next_untagged(conn)).flatten();
        if track.is_some() && track == tried.1 {
            tried.1 = None;
        } else if let Some(track_id) = track {
            tried.1 = Some(track_id);
            busy = true;
            step("tags", errors, || {
                let outcome = online::tag_track(conn, settings, web, track_id, false)?;
                for e in &outcome.errors {
                    log::info!("tagging track {track_id}: {e}");
                }
                Ok(())
            });
        }
    }
    busy
}

/// Runs one step of the worker's round. An error, or a crash (a panic) anywhere
/// inside, is logged and added to `errors` for the window; the round goes on.
fn step<T>(name: &str, errors: &mut Vec<String>, f: impl FnOnce() -> Result<T>) -> Option<T> {
    match crate::no_panic(f) {
        Ok(value) => Some(value),
        Err(e) => {
            let message = format!("{name}: {e:#}");
            log::warn!("worker: {message}");
            errors.push(message);
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config;

    #[test]
    fn the_worker_stops_promptly_and_reports_its_state() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("unz.db")).unwrap();
        let mut settings = Settings {
            library_dir: dir.path().join("lib"),
            ..Default::default()
        };
        settings.worker.sync_paused = true; // no yt-dlp or network in tests
        settings.worker.downloads_paused = true;
        settings.worker.tick_s = 60.0;
        let started = Instant::now();
        let worker = Worker::spawn(db, settings, None);
        // wait for the first tick
        while worker.state().last_tick.is_none() {
            assert!(started.elapsed() < Duration::from_secs(10), "no tick");
            thread::sleep(Duration::from_millis(10));
        }
        let state = worker.state();
        assert!(state.running && state.sync_paused && state.downloads_paused);
        assert_eq!(state.library_files, Some(0));
        drop(worker); // must not wait for the 60 s tick
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_failed_sync_is_tried_again_sooner() {
        let next: Vec<u32> = (0..8).map(|failed| sync_interval(360, failed)).collect();
        assert_eq!(next, [360, 10, 20, 40, 80, 160, 320, 360]);
        assert_eq!(sync_interval(5, 1), 5);
    }

    #[test]
    fn closing_waits_for_work_that_ends_soon() {
        let control = Arc::new(Control::default());
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let worker = Worker {
            state: Arc::default(),
            control: control.clone(),
            // a thread that's busy with something that can't be interrupted
            threads: vec![thread::spawn(move || {
                let _ = wait.recv();
            })],
        };
        let started = Instant::now();
        // (with work left at the end, see tests/closing.rs: it ends all writing, for other tests too)
        worker.ask_to_stop();
        assert!(control.stopped());
        release.send(()).unwrap();
        worker.stop_within(Duration::from_secs(30));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// How long the worker takes to analyse a folder of music and run the sound
    /// model on it. Not one of the normal tests: it needs music and the model.
    ///
    /// UNZ_BENCH_MUSIC=<folder> UNZ_BENCH_DATA=<folder with models/> [UNZ_BENCH_THREADS=n]
    /// cargo test --release -p unz-core analysis_pace -- --ignored --nocapture
    ///
    /// The analysis writes tags into the files: give it copies.
    #[test]
    #[ignore]
    fn analysis_pace() {
        let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
        let (music, data) = (
            PathBuf::from(var("UNZ_BENCH_MUSIC")),
            PathBuf::from(var("UNZ_BENCH_DATA")),
        );
        let db_path = data.join("bench.db");
        for ext in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{ext}", db_path.display()));
        }
        let mut settings = Settings {
            library_dir: music,
            db_path: db_path.clone(),
            ..Default::default()
        };
        settings.worker.sync_paused = true;
        settings.worker.downloads_paused = true;
        settings.worker.tick_s = 1.0;
        settings.tagging.online = false;
        settings.tagging.embed_source_art = false;
        settings.sound.write_genre = false;
        settings.analysis.threads = std::env::var("UNZ_BENCH_THREADS").map_or(0, |n| n.parse().unwrap());
        let db = Database::open(&db_path).unwrap();
        let conn = db.connect().unwrap();
        let started = Instant::now();
        let worker = Worker::spawn(db, settings, None);
        let threads = worker.state().analysis_threads;
        let count = |sql: &str| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        loop {
            thread::sleep(Duration::from_millis(250));
            let files = count("SELECT count(*) FROM library_files");
            let done = count(&format!(
                "SELECT count(*) FROM file_analysis WHERE error IS NOT NULL OR sound_version >= {}",
                crate::sound::VERSION
            ));
            if files > 0 && done >= files {
                let secs = started.elapsed().as_secs_f64();
                println!(
                    "{threads} analysis threads: {files} files in {secs:.1} s, {:.2} s a file",
                    secs / files as f64
                );
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(1800),
                "{done} of {files} after 30 min"
            );
        }
        assert!(worker.state().problems().is_none(), "{:?}", worker.state().problems());
    }

    /// Asked-for files are analysed while the analysis is paused; the others wait.
    #[test]
    fn a_paused_analysis_does_only_what_is_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("unz.db")).unwrap();
        let conn = db.connect().unwrap();
        let files: Vec<PathBuf> = ["one.wav", "two.wav"]
            .iter()
            .map(|n| crate::testutil::write(&dir.path().join("lib").join(n), &crate::testutil::minimal_wav()))
            .map(|p| dunce::canonicalize(p).unwrap())
            .collect();
        let mut settings = Settings {
            library_dir: dir.path().join("lib"),
            db_path: dir.path().join("unz.db"),
            ..Default::default()
        };
        settings.worker.sync_paused = true;
        settings.worker.downloads_paused = true;
        settings.worker.analysis_paused = true;
        settings.worker.tick_s = 0.5;
        settings.sound.enabled = false; // no model in tests
        settings.tagging.online = false;
        settings.analysis.threads = 1;
        analysis::ask(&conn, &files[1..]).unwrap();
        let worker = Worker::spawn(db, settings, None);
        let done = || -> Vec<String> {
            conn.prepare("SELECT path FROM file_analysis")
                .unwrap()
                .query_map([], |r| r.get(0))
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap()
        };
        let wait = |what: &str, ok: &dyn Fn() -> bool| {
            let started = Instant::now();
            while !ok() {
                assert!(started.elapsed() < Duration::from_secs(20), "{what}");
                thread::sleep(Duration::from_millis(20));
            }
        };
        wait("the file asked for", &|| analysis::asked(&conn).unwrap().is_empty());
        wait("the scan", &|| worker.state().library_files == Some(2));
        thread::sleep(Duration::from_millis(1200)); // two rounds: the other one waits
        assert_eq!(done(), [files[1].to_string_lossy()]);
        assert!(worker.state().analysing.is_empty());
        config::save(&conn, "worker.analysis_paused", false.into()).unwrap();
        wait("the other one, once it goes on", &|| done().len() == 2);
    }
}
