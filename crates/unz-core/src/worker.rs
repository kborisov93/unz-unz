//! The background worker: now and then it syncs the sources and rescans the
//! library; every few seconds it searches one track and moves downloads along.
//!
//! It runs on its own thread, so slow network calls never freeze the window.
//! The window reads its state through `Worker::state()`.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::NaiveDateTime;

use crate::analysis;
use crate::config::Settings;
use crate::db::{Database, now};
use crate::library_index;
use crate::pipeline::Pipeline;
use crate::quality;
use crate::slskd::SlskdClient;
use crate::slskd_manager::SlskdManager;
use crate::sources::YtDlp;
use crate::sync::sync_all;
use crate::tagging::{self, online};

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
    thread: Option<JoinHandle<()>>,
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
        let thread = {
            let (state, control) = (state.clone(), control.clone());
            thread::Builder::new()
                .name("unz-worker".into())
                .spawn(move || run(db, base, manager, &state, &control))
                .expect("starting the worker thread")
        };
        Worker {
            state,
            control,
            thread: Some(thread),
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

impl Drop for Worker {
    /// Stops the thread and waits for it: at most until the current network call returns.
    fn drop(&mut self) {
        *self.control.stop.lock().unwrap() = true;
        self.control.wake_up();
        if let Some(thread) = self.thread.take() {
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
    let web = online::UreqWeb::default();
    let mut pipeline: Option<Pipeline<SlskdClient>> = None;
    let mut slskd_key = (String::new(), String::new());
    let (mut last_sync, mut last_scan): (Option<Instant>, Option<Instant>) = (None, None);
    let mut tick_s = base.worker.tick_s;

    while !control.stopped() {
        let result = (|| -> Result<()> {
            let settings = base.with_overrides(&db.connect()?)?; // changes in the app apply right away
            tick_s = settings.worker.tick_s;
            let key = (settings.slskd.url.clone(), settings.slskd.api_key.clone());
            if pipeline.is_none() || key != slskd_key {
                let client = SlskdClient::new(&key.0, &key.1);
                let sleeper = control.clone();
                pipeline =
                    Some(Pipeline::new(db.connect()?, client, settings.clone()).with_sleep(move |d| sleeper.sleep(d)));
                slskd_key = key;
                // this thread runs the searches, so none is in progress right now
                let recovered = pipeline.as_ref().unwrap().recover_interrupted_searches()?;
                if recovered > 0 {
                    log::info!("{recovered} interrupted searches queued again");
                }
            }
            let pipe = pipeline.as_mut().unwrap();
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
            }

            let sync_due = !settings.worker.sync_paused && due(last_sync, settings.worker.sync_interval_min);
            if control.sync_requested.swap(false, Ordering::Relaxed) || sync_due {
                last_sync = Some(Instant::now());
                let yt_dlp = YtDlp::ensure()?;
                for outcome in sync_all(pipe.conn_mut(), None, &yt_dlp, &settings.bandcamp)? {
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
            }

            let slskd_ready = manager.as_ref().is_none_or(|m| m.ready());
            if !slskd_ready {
                pipe.mark_in_library(None)?;
            } else if !settings.worker.downloads_paused {
                pipe.tick()?;
            } else {
                pipe.poll_downloads()?; // paused: no new searches or downloads, but finish the running ones
            }
            if pipe.playlists_dirty {
                pipe.write_playlists()?;
            }
            // one library file per tick: the spectrum check and the analysis
            if (settings.quality.check_downloads || settings.analysis.enabled)
                && let Some(path) = analysis::next_unprocessed(pipe.conn(), &settings)?
            {
                let done = analysis::process(pipe.conn(), &path, &settings)?;
                if let Some(a) = &done.analysis
                    && let Err(e) = tagging::write_analysis(pipe.conn(), &settings, &path, a)
                {
                    log::warn!("could not tag {}: {e:#}", path.display());
                }
                if let Some(report) = &done.quality {
                    if report.verdict != quality::Verdict::Ok {
                        log::info!("{}: {}", path.display(), report.note);
                    }
                    crate::pipeline::grade_file(pipe.conn(), &settings, &path, report)?;
                }
            }
            // one file a tick for the sound model, once the analysis is through
            else if settings.sound.enabled
                && let Some(path) = crate::sound::next_unheard(pipe.conn())?
                && let Err(e) = crate::sound::process(pipe.conn(), &settings, &path)
            {
                log::warn!("sound model on {}: {e:#}", path.display());
            }
            // one track picture per tick
            if let Some(track_id) = crate::artwork::next_without_art(pipe.conn())?
                && let Err(e) = crate::artwork::fill(pipe.conn(), &settings, &web, track_id)
            {
                log::info!("picture for track {track_id}: {e:#}");
            }
            // one online lookup per tick (MusicBrainz allows one request a second)
            if settings.tagging.online
                && let Some(track_id) = online::next_untagged(pipe.conn())?
            {
                let outcome = online::tag_track(pipe.conn(), &settings, &web, track_id, false)?;
                for e in &outcome.errors {
                    log::info!("tagging track {track_id}: {e}");
                }
            }
            Ok(())
        })();

        {
            let mut s = state.lock().unwrap();
            s.last_tick = Some(now());
            match result {
                Ok(()) => s.last_error = None,
                Err(e) => {
                    let message = format!("{e:#}");
                    log::warn!("worker: {message}");
                    s.last_error = Some(message);
                }
            }
        }
        control.sleep(Duration::from_secs_f64(tick_s.max(0.5)));
    }
    state.lock().unwrap().running = false;
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
