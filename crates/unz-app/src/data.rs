//! The app's shared state: the latest snapshot of the database, the worker and
//! slskd, and the changes the pages make.
//!
//! One `Entity<AppData>` is created at start. A background task re-reads the
//! database every few seconds and pages that `observe` the entity redraw when it
//! changes. Changes run on a background thread too (see [`AppData::run`]), so a
//! slow disk or network never freezes the window.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use gpui_kit::component::{ActiveTheme as _, Theme};
use gpui_kit::*;
use unz_core::actions::{self, Now, SettingsForm};
use unz_core::analysis::{self, Progress};
use unz_core::config::{self, Settings};
use unz_core::db::Database;
use unz_core::models::{Track, TrackStatus};
use unz_core::own_playlists::{self, OwnPlaylist};
use unz_core::pipeline::Pipeline;
use unz_core::slskd::SlskdClient;
use unz_core::slskd_manager::{ManagerState, SlskdManager};
use unz_core::store::{self, SourceRow, TrackRow};
use unz_core::worker::{Worker, WorkerState};

const REFRESH: Duration = Duration::from_secs(3);
/// How long a "Saved" style message stays up.
const NOTICE_FOR: Duration = Duration::from_secs(6);

/// How long closing the app waits for the work in progress.
const CLOSE_WITHIN: Duration = Duration::from_secs(3);

/// Everything the pages show, read in one go.
#[derive(Clone, Default)]
pub struct Snapshot {
    /// Shared, not copied: the track table and the overview read the same list.
    pub tracks: Arc<Vec<TrackRow>>,
    /// Where in `tracks` a track is, by its number.
    places: Arc<HashMap<i64, usize>>,
    /// Every music file of the library: the tracks above that have a file, and the files
    /// that aren't tracks (see `store::other_files`). Only read while a page shows them
    /// (`AppData::show_library`): there can be thousands.
    pub files: Arc<Vec<TrackRow>>,
    /// The user's own playlists.
    pub playlists: Arc<Vec<OwnPlaylist>>,
    pub counts: Vec<(TrackStatus, i64)>,
    pub sources: Vec<SourceRow>,
    /// `config.toml` and the environment, with the values changed in the app on top.
    pub settings: Settings,
    pub sync_paused: bool,
    pub downloads_paused: bool,
    pub analysis_paused: bool,
    /// How far the analysis is; shown through `AppData::activity`.
    progress: Progress,
    /// Searches and downloads in flight.
    pub now: Now,
    /// Files in the library index, and how many of each type.
    pub library: (i64, Vec<(String, i64)>),
    /// Only when the app runs the worker itself (see `Engine`).
    pub worker: Option<WorkerState>,
    pub slskd: Option<ManagerState>,
    /// Track pictures the worker made (see `unz_core::artwork`), by track id.
    pub art: Arc<HashMap<i64, PathBuf>>,
    /// A fingerprint of everything above, to skip telling the pages about a
    /// refresh that changed nothing (see `fingerprint`).
    stamp: u64,
}

/// A hash of what the pages show. Every few seconds the database is read again;
/// most of the time nothing changed, and redrawing the list, re-reading the open
/// track and so on for nothing makes the player's waveform stutter. This part is
/// worked out in the background: with a big library it's a lot of text.
fn fingerprint(s: &Snapshot) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    // `Debug` prints every field, so a new field can't be forgotten here
    format!(
        "{:?}{:?}{:?}{:?}{}{}{}{:?}{:?}{:?}{:?}",
        s.tracks,
        s.counts,
        s.sources,
        s.settings,
        s.sync_paused,
        s.downloads_paused,
        s.analysis_paused,
        s.now,
        s.library,
        s.files,
        s.playlists,
    )
    .hash(&mut h);
    let mut art: Vec<_> = s.art.iter().collect();
    art.sort();
    art.hash(&mut h);
    h.finish()
}

/// The same with the worker's and slskd's state, which only this app knows.
fn with_engine(stamp: u64, s: &Snapshot) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    stamp.hash(&mut h);
    // the time of the last tick changes on every tick and isn't worth a redraw
    format!("{:?}{:?}", s.worker.as_ref().map(WorkerState::at_rest), s.slskd).hash(&mut h);
    h.finish()
}

/// How far the analysis is. Apart from the snapshot: it changes every few seconds
/// for hours, and only the few places that show it should be drawn again for it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Activity {
    pub progress: Progress,
    pub paused: bool,
    /// Analysis or the sound model is on (else only what's asked for is analysed).
    pub automatic: bool,
    /// The files being analysed right now.
    pub analysing: Vec<String>,
    /// Minutes until all is done, at the speed of the last files.
    pub minutes_left: Option<u64>,
    asked: HashMap<String, usize>,
}

/// Where a file is with its analysis.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileState {
    /// There is no file (yet).
    None,
    Analysing,
    /// Asked for: the how-manieth in the row.
    Next(usize),
    Waiting,
    Done,
    Failed(String),
}

impl Activity {
    fn of(s: &Snapshot) -> Activity {
        let progress = s.progress.clone();
        let text = |p: &PathBuf| p.to_string_lossy().into_owned();
        let analysing: Vec<String> = s.worker.iter().flat_map(|w| w.analysing.values()).map(text).collect();
        let paused = s.analysis_paused;
        let left = progress.waiting.max(0) as f64;
        let pace = s.worker.as_ref().and_then(WorkerState::pace);
        Activity {
            minutes_left: pace.filter(|_| !paused && left > 0.0).map(|p| (left / p).ceil() as u64),
            paused,
            automatic: s.settings.analysis.enabled || s.settings.sound.enabled || s.settings.quality.check_downloads,
            analysing,
            asked: progress
                .asked
                .iter()
                .enumerate()
                .map(|(i, p)| (text(p), i + 1))
                .collect(),
            progress,
        }
    }

    /// How many files are done.
    pub fn done(&self) -> i64 {
        (self.progress.files - self.progress.waiting).max(0)
    }

    pub fn state_of(&self, row: &TrackRow, settings: &Settings) -> FileState {
        let Some(path) = &row.track.local_path else {
            return FileState::None;
        };
        if self.analysing.contains(path) {
            FileState::Analysing
        } else if let Some(n) = self.asked.get(path) {
            FileState::Next(*n)
        } else if let Some(e) = &row.file.error {
            FileState::Failed(e.clone())
        } else if row.file.version >= analysis::VERSION
            && (!settings.sound.enabled || row.file.sound_version >= unz_core::sound::VERSION)
        {
            FileState::Done
        } else {
            FileState::Waiting
        }
    }
}

impl Snapshot {
    /// A track, or a file of the library, by the number of its row.
    pub fn row(&self, id: i64) -> Option<&TrackRow> {
        match self.places.get(&id) {
            Some(&i) => self.tracks.get(i),
            None => self.files.iter().find(|r| r.track.id == id),
        }
    }

    /// The tracks of the lists that are followed: without files of the library that are
    /// only there because they're in a playlist or were opened.
    pub fn wanted(&self) -> impl Iterator<Item = &TrackRow> {
        self.tracks.iter().filter(|r| r.track.kind != store::FILE_KIND)
    }

    /// The track's picture: the one made for it, else its source's link.
    pub fn picture(&self, track: &Track) -> Option<ImageSource> {
        match self.art.get(&track.id) {
            Some(path) => Some(path.clone().into()),
            None => track
                .artwork_url
                .clone()
                .filter(|u| !u.is_empty())
                .map(|u| SharedUri::from(u).into()),
        }
    }
}

/// The pictures in `data/cache/art`, by track id (`12.jpg`).
fn pictures(settings: &Settings) -> HashMap<i64, PathBuf> {
    let dir = unz_core::artwork::path(&settings.data_dir(), 0);
    let Some(dir) = dir.parent().and_then(|d| std::fs::canonicalize(d).ok()) else {
        return HashMap::new();
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return HashMap::new();
    };
    entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let id = path.file_stem()?.to_str()?.parse().ok()?;
            Some((id, path))
        })
        .collect()
}

/// The worker and slskd, run by this app.
///
/// `UNZ_RUST_WORKER=0` leaves them off, to look at a database without touching it.
struct Engine {
    worker: Worker,
    manager: Arc<SlskdManager>,
}

impl Engine {
    fn wanted() -> bool {
        !cfg!(test) && std::env::var("UNZ_RUST_WORKER").map_or(true, |v| v != "0")
    }

    fn start(db: &Database, base: &Settings) -> Engine {
        let manager = SlskdManager::new(db.clone(), base.clone());
        manager.watch();
        let worker = Worker::spawn(db.clone(), base.clone(), Some(manager.clone()));
        Engine { worker, manager }
    }

    /// Stops both because the app closes. This runs on the window's thread, so it
    /// waits only a moment for work in progress. slskd goes first: that also ends
    /// a search the worker is waiting for (which costs the track nothing).
    fn stop(self) {
        self.worker.ask_to_stop();
        self.manager.shut_down();
        self.worker.stop_within(CLOSE_WITHIN);
    }
}

/// Running, paused, or only one of syncing and downloading paused.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WorkState {
    Running,
    Paused,
    PartlyPaused,
}

impl Snapshot {
    pub fn work_state(&self) -> WorkState {
        match (self.sync_paused, self.downloads_paused) {
            (false, false) => WorkState::Running,
            (true, true) => WorkState::Paused,
            _ => WorkState::PartlyPaused,
        }
    }

    pub fn count(&self, status: TrackStatus) -> i64 {
        self.counts.iter().find(|(s, _)| *s == status).map_or(0, |(_, n)| *n)
    }
}

/// What can be paused.
#[derive(Clone, Copy)]
pub enum Pause {
    Sync,
    Downloads,
    Analysis,
}

pub struct AppData {
    db: Database,
    /// Settings from config.toml and the environment; values changed in the
    /// app are read from the database on every refresh.
    base: Settings,
    snapshot: Snapshot,
    activity: Entity<Activity>,
    /// A page shows every file of the library (see `Snapshot::files`).
    show_library: bool,
    loaded: bool,
    /// The last error, shown in the window until dismissed or the next success.
    error: Option<SharedString>,
    /// A short confirmation ("Saved."), shown for a few seconds.
    notice: Option<(SharedString, Instant)>,
    engine: Option<Engine>,
    /// The USB page is writing to or reading a stick: not the moment to restart.
    pub stick_busy: bool,
    _refresh: Task<()>,
    _quit: Subscription,
}

/// Reads everything; runs on a background thread, so it opens its own connection.
fn load(db: &Database, base: &Settings, whole_library: bool) -> Result<Snapshot> {
    let conn = db.connect()?;
    let settings = base.with_overrides(&conn)?;
    let tracks = store::tracks(&conn)?;
    let mut files = Vec::new();
    if whole_library {
        files = store::other_files(&conn, &tracks)?;
        let mut paths = HashSet::new();
        files.extend(
            tracks
                .iter()
                .filter(|r| r.track.local_path.as_ref().is_some_and(|p| paths.insert(p.clone())))
                .cloned(),
        );
        files.sort_by_cached_key(|r| (r.track.artist.to_lowercase(), r.track.title.to_lowercase(), r.track.id));
    }
    let mut snapshot = Snapshot {
        places: Arc::new(tracks.iter().enumerate().map(|(i, r)| (r.track.id, i)).collect()),
        tracks: Arc::new(tracks),
        files: Arc::new(files),
        playlists: Arc::new(own_playlists::all(&conn)?),
        progress: analysis::progress(&conn, &settings)?,
        counts: store::status_counts(&conn)?,
        sources: store::sources(&conn)?,
        sync_paused: settings.worker.sync_paused,
        downloads_paused: settings.worker.downloads_paused,
        analysis_paused: settings.worker.analysis_paused,
        now: actions::now_playing(&conn)?,
        library: actions::library_stats(&conn)?,
        art: Arc::new(pictures(&settings)),
        stamp: 0,
        settings,
        worker: None,
        slskd: None,
    };
    snapshot.stamp = fingerprint(&snapshot);
    Ok(snapshot)
}

impl AppData {
    pub fn new(base: Settings, db: Database, cx: &mut Context<Self>) -> Self {
        // `this` is a weak handle: the loop ends by itself once the entity is gone
        let refresh = cx.spawn(async move |this, cx| {
            loop {
                let Ok(()) = this.update(cx, |data, cx| data.reload(cx)) else {
                    break;
                };
                cx.background_executor().timer(REFRESH).await;
            }
        });
        let engine = Engine::wanted().then(|| Engine::start(&db, &base));
        // stop the worker and our slskd when the app quits
        let quit = cx.on_app_quit(|data, _| {
            if let Some(engine) = data.engine.take() {
                engine.stop();
            }
            async {}
        });
        // the saved settings now, not after the first load: pages read their
        // remembered layout (column widths, player size) when they're made
        let settings = db
            .connect()
            .and_then(|c| base.with_overrides(&c))
            .unwrap_or_else(|_| base.clone());
        AppData {
            db,
            base,
            snapshot: Snapshot {
                settings,
                ..Snapshot::default()
            },
            activity: cx.new(|_| Activity::default()),
            show_library: false,
            loaded: false,
            error: None,
            notice: None,
            engine,
            stick_busy: false,
            _refresh: refresh,
            _quit: quit,
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    pub fn settings(&self) -> &Settings {
        &self.snapshot.settings
    }

    /// How far the analysis is; observe it to follow along.
    pub fn activity(&self) -> Entity<Activity> {
        self.activity.clone()
    }

    /// Reads every file of the library from now on, or no longer.
    pub fn show_library(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.show_library != show {
            self.show_library = show;
            self.reload(cx);
        }
    }

    pub fn db(&self) -> &Database {
        &self.db
    }

    pub fn loaded(&self) -> bool {
        self.loaded
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    pub fn notice(&self) -> Option<&SharedString> {
        self.notice
            .as_ref()
            .filter(|(_, at)| at.elapsed() < NOTICE_FOR)
            .map(|(text, _)| text)
    }

    pub fn dismiss_error(&mut self, cx: &mut Context<Self>) {
        self.error = None;
        cx.notify();
    }

    /// Re-reads the database in the background, then tells observers.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        let (db, base) = (self.db.clone(), self.base.clone());
        let whole_library = self.show_library;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { load(&db, &base, whole_library) })
                .await;
            this.update(cx, |data, cx| {
                match result {
                    // asked for before the library was wanted: the next one has it
                    Ok(_) if whole_library != data.show_library => return,
                    Ok(mut snapshot) => {
                        if let Some(engine) = &data.engine {
                            snapshot.worker = Some(engine.worker.state());
                            snapshot.slskd = Some(engine.manager.state());
                        }
                        snapshot.stamp = with_engine(snapshot.stamp, &snapshot);
                        let activity = Activity::of(&snapshot);
                        data.activity.update(cx, |a, cx| {
                            if *a != activity {
                                *a = activity;
                                cx.notify();
                            }
                        });
                        let same = data.loaded && data.error.is_none() && snapshot.stamp == data.snapshot.stamp;
                        data.snapshot = snapshot;
                        data.loaded = true;
                        if same {
                            return; // nothing new: leave the pages alone
                        }
                    }
                    // keep showing the last good data
                    Err(e) => data.error = Some(format!("Couldn't read the database: {e:#}").into()),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Runs a change on a background thread with its own database connection and
    /// the current settings, then refreshes everything. A returned text is shown
    /// as a confirmation; an error is shown until dismissed.
    pub fn run(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&Database, &Settings) -> Result<Option<String>> + Send + 'static,
    ) {
        let (db, settings) = (self.db.clone(), self.snapshot.settings.clone());
        cx.spawn(async move |this, cx| {
            let result = cx.background_spawn(async move { change(&db, &settings) }).await;
            this.update(cx, |data, cx| {
                match result {
                    Ok(Some(text)) => {
                        data.notice = Some((text.into(), Instant::now()));
                        data.error = None;
                    }
                    Ok(None) => data.error = None,
                    Err(e) => data.error = Some(format!("{e:#}").into()),
                }
                if let Some(engine) = &data.engine {
                    engine.worker.wake_up(); // act on the change now, not at the next tick
                }
                data.reload(cx);
            })
            .ok();
        })
        .detach();
    }

    /// A change that only touches the database, e.g. `data.change(cx, move |c| actions::ignore(c, id))`.
    pub fn change(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&rusqlite::Connection) -> Result<()> + Send + 'static,
    ) {
        self.run(cx, move |db, _| {
            change(&db.connect()?)?;
            Ok(None)
        });
    }

    /// The big header button: pause everything, or resume everything if
    /// anything is paused. Stored where the worker reads it.
    pub fn toggle_work(&mut self, cx: &mut Context<Self>) {
        let pause = self.snapshot.work_state() == WorkState::Running;
        // show it right away instead of waiting for the save and the refresh
        self.snapshot.sync_paused = pause;
        self.snapshot.downloads_paused = pause;
        log::info!(
            "{}",
            if pause {
                "everything paused"
            } else {
                "everything running"
            }
        );
        self.change(cx, move |conn| {
            config::save(conn, "worker.sync_paused", pause.into())?;
            config::save(conn, "worker.downloads_paused", pause.into())
        });
    }

    /// Pauses or resumes one of syncing and downloading.
    pub fn toggle_pause(&mut self, which: Pause, cx: &mut Context<Self>) {
        let (key, what, paused) = match which {
            Pause::Sync => ("worker.sync_paused", "syncing sources", !self.snapshot.sync_paused),
            Pause::Downloads => (
                "worker.downloads_paused",
                "searching and downloading",
                !self.snapshot.downloads_paused,
            ),
            Pause::Analysis => ("worker.analysis_paused", "analysing", !self.snapshot.analysis_paused),
        };
        match which {
            Pause::Sync => self.snapshot.sync_paused = paused,
            Pause::Downloads => self.snapshot.downloads_paused = paused,
            Pause::Analysis => {
                self.snapshot.analysis_paused = paused;
                self.activity.update(cx, |a, cx| {
                    a.paused = paused;
                    cx.notify();
                });
            }
        }
        log::info!("{what} {}", if paused { "paused" } else { "resumed" });
        self.change(cx, move |conn| config::save(conn, key, paused.into()));
    }

    /// Analyses the files of these rows next, in this order (again, if they were before).
    pub fn analyse_next(&mut self, ids: &[i64], cx: &mut Context<Self>) {
        let paths = self.paths(ids);
        let without = ids.len() - paths.len();
        self.run(cx, move |db, _| {
            analysis::ask(&db.connect()?, &paths)?;
            let mut text = match paths.len() {
                1 => "This track is analysed next.".to_owned(),
                n => format!("These {n} tracks are analysed next."),
            };
            if without > 0 {
                text += &format!(" {without} without a file left out.");
            }
            Ok(Some(text))
        });
    }

    /// Takes them off the list again.
    pub fn analyse_later(&mut self, ids: &[i64], cx: &mut Context<Self>) {
        let paths = self.paths(ids);
        self.change(cx, move |conn| analysis::take_back(conn, &paths));
    }

    /// Takes everything off the list of files asked for.
    pub fn forget_asked(&mut self, cx: &mut Context<Self>) {
        self.change(cx, |conn| analysis::take_back(conn, &analysis::asked(conn)?));
    }

    fn paths(&self, ids: &[i64]) -> Vec<PathBuf> {
        ids.iter()
            .filter_map(|id| self.snapshot.row(*id)?.track.local_path.clone())
            .map(PathBuf::from)
            .collect()
    }

    /// Puts rows (tracks, or files of the library) into a playlist; `None`: a new one.
    pub fn add_to_playlist(&mut self, playlist: Option<i64>, ids: Vec<i64>, cx: &mut Context<Self>) {
        self.run(cx, move |db, _| {
            let conn = db.connect()?;
            let tracks = store::as_tracks(&conn, &ids)?;
            let playlist = match playlist {
                Some(id) => id,
                None => own_playlists::create(&conn, &own_playlists::free_name(&conn)?)?,
            };
            let added = own_playlists::add(&conn, playlist, &tracks)?;
            let name = own_playlists::all(&conn)?
                .into_iter()
                .find(|p| p.id == playlist)
                .map(|p| p.name)
                .unwrap_or_default();
            let there = tracks.len() - added;
            Ok(Some(match (added, there) {
                (0, 1) => format!("It's already in \"{name}\"."),
                (0, _) => format!("They're already in \"{name}\"."),
                (n, 0) => format!("{n} added to \"{name}\"."),
                (n, m) => format!("{n} added to \"{name}\", {m} were in it already."),
            }))
        });
    }

    /// Sync every source now, even if syncing is paused.
    pub fn sync_now(&mut self, cx: &mut Context<Self>) {
        if let Some(engine) = &self.engine {
            log::info!("sync requested");
            engine.worker.request_sync();
            self.notice = Some(("Syncing all sources…".into(), Instant::now()));
            cx.notify();
        }
    }

    pub fn scan_now(&mut self, cx: &mut Context<Self>) {
        if let Some(engine) = &self.engine {
            log::info!("library scan requested");
            engine.worker.request_scan();
            self.notice = Some(("Scanning the library…".into(), Instant::now()));
            cx.notify();
        }
    }

    pub fn runs_worker(&self) -> bool {
        self.engine.is_some() || cfg!(test) // the tests look at the pages as they normally are
    }

    /// Downloads this file for this track now (e.g. after review).
    pub fn pick(&mut self, track_id: i64, candidate_id: i64, cx: &mut Context<Self>) {
        self.run(cx, move |db, settings| {
            let client = SlskdClient::new(&settings.slskd.url, &settings.slskd.api_key);
            let mut pipeline = Pipeline::new(db.connect()?, client, settings.clone());
            if pipeline.download_candidate(track_id, candidate_id)? {
                Ok(Some("Download queued.".into()))
            } else {
                anyhow::bail!("slskd didn't accept the download; it's marked failed, try another file")
            }
        });
    }

    pub fn write_playlists(&mut self, cx: &mut Context<Self>) {
        self.run(cx, |db, settings| {
            let written = unz_core::playlists::write_all(&db.connect()?, &settings.library_dir)?;
            Ok(Some(format!("Wrote {} playlists.", written.len())))
        });
    }

    /// Saves the settings page; restarts our slskd if it shares other folders now,
    /// and rescans the library.
    pub fn save_settings(&mut self, form: SettingsForm, cx: &mut Context<Self>) {
        let manager = self.engine.as_ref().map(|e| e.manager.clone());
        let worker_runs = self.engine.is_some();
        self.run(cx, move |db, settings| {
            let saved = actions::save_settings(&db.connect()?, settings, &form)?;
            if saved.shares_changed
                && let Some(manager) = manager
            {
                std::thread::spawn(move || {
                    if let Err(e) = manager.restart() {
                        log::warn!("restarting slskd: {e:#}");
                    }
                });
            }
            log::info!("settings saved");
            Ok(Some(if worker_runs {
                "Saved. The worker uses the new settings from its next step, and rescans the library.".into()
            } else {
                "Saved.".into()
            }))
        });
        if let Some(engine) = &self.engine {
            engine.worker.request_scan();
        }
    }

    /// Saves the Soulseek account (and maybe the download folder), then (re)starts slskd.
    pub fn save_setup(&mut self, username: String, password: String, library: String, cx: &mut Context<Self>) {
        let manager = self.engine.as_ref().map(|e| e.manager.clone());
        self.run(cx, move |db, settings| {
            actions::save_setup(&db.connect()?, settings, &username, &password, &library)?;
            log::info!("Soulseek account saved; (re)starting the Soulseek client");
            if let Some(manager) = manager {
                std::thread::spawn(move || {
                    if let Err(e) = manager.restart() {
                        log::warn!("restarting slskd: {e:#}");
                    }
                });
            }
            Ok(Some("Saved. Connecting to Soulseek…".into()))
        });
    }
}

/// The colours of a status chip: (background, text), from the theme.
pub fn status_colors(status: TrackStatus, theme: &Theme) -> (Hsla, Hsla) {
    let (fg, alpha) = match status {
        TrackStatus::Imported | TrackStatus::Matched => (theme.green, 0.16),
        TrackStatus::InLibrary => (theme.cyan, 0.16),
        TrackStatus::NeedsReview => (theme.yellow, 0.18),
        TrackStatus::NotFound | TrackStatus::Failed => (theme.red, 0.16),
        TrackStatus::Searching | TrackStatus::Downloading | TrackStatus::Downloaded => (theme.blue, 0.18),
        TrackStatus::New | TrackStatus::Ignored => (theme.muted_foreground, 0.12),
    };
    (fg.opacity(alpha), fg)
}

/// A small coloured label for a status.
pub fn status_chip(status: TrackStatus, cx: &App) -> Div {
    let (bg, fg) = status_colors(status, cx.theme());
    div()
        .px_2()
        .py(px(1.))
        .rounded(px(4.))
        .text_xs()
        .bg(bg)
        .text_color(fg)
        .child(status.label())
}

/// A small label for a fake or suspect file; nothing for a good one.
/// A small label for how the file sounds; nothing when it's fine.
pub fn quality_chip(t: &unz_core::models::Track, cx: &App) -> Option<Div> {
    let theme = cx.theme();
    let (fg, label) = if t.upgrading() {
        (theme.yellow, "finding better")
    } else {
        match t.quality_grade.as_deref()? {
            "audible" if t.quality_accepted => (theme.yellow, "low · on USB"),
            "audible" => (theme.red, "low quality"),
            "transparent" => (theme.muted_foreground, "from MP3"),
            _ => return None,
        }
    };
    Some(
        div()
            .px_1()
            .rounded(px(4.))
            .text_xs()
            .whitespace_nowrap()
            .bg(fg.opacity(0.16))
            .text_color(fg)
            .child(label),
    )
}

/// "5s ago", "3m ago", "in 2h", "never".
pub fn ago(at: Option<chrono::NaiveDateTime>) -> String {
    let Some(at) = at else {
        return "never".into();
    };
    let secs = (unz_core::db::now() - at).num_seconds();
    let n = secs.unsigned_abs();
    let text = match n {
        0..60 => format!("{n}s"),
        60..3600 => format!("{}m", n / 60),
        3600..86400 => format!("{}h", n / 3600),
        _ => format!("{}d", n / 86400),
    };
    if secs < 0 {
        format!("in {text}")
    } else {
        format!("{text} ago")
    }
}

/// 383.4 -> "6:23".
pub fn duration(seconds: Option<f64>) -> String {
    match seconds {
        Some(s) if s > 0.0 => format!("{}:{:02}", (s / 60.0) as u64, (s % 60.0) as u64),
        _ => String::new(),
    }
}

/// A time stored in UTC, shown in the computer's time zone.
pub fn local_time(at: Option<chrono::NaiveDateTime>, format: &str) -> String {
    at.map(|t| t.and_utc().with_timezone(&chrono::Local).format(format).to_string())
        .unwrap_or_default()
}

/// 12_345_678 -> "12.3 MB".
pub fn size(bytes: Option<i64>) -> String {
    match bytes {
        Some(b) if b > 0 => format!("{:.1} MB", b as f64 / 1e6),
        _ => String::new(),
    }
}
