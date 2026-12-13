//! `unz`: the command line. Everything the app does, for scripts and terminals.
//!
//! Each command opens the same database as the app (`data/unz.db` by default), so
//! it can run while the app is open; the app sees the changes on its next refresh.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Args, Parser, Subcommand};
use rusqlite::Connection;
use unz_core::config::{self, Settings};
use unz_core::db::Database;
use unz_core::matcher::{AUDIO_EXTS, file_ext};
use unz_core::models::TrackStatus;
use unz_core::pipeline::Pipeline;
use unz_core::slskd::{SearchLimits, SlskdClient};
use unz_core::slskd_manager::SlskdManager;
use unz_core::sources::YtDlp;
use unz_core::worker::Worker;
use unz_core::{actions, library_index, playlists, quality, store, sync};

#[derive(Parser)]
#[command(name = "unz", version, about = "Sync music lists and fetch the tracks from Soulseek")]
struct Cli {
    /// More logging.
    #[arg(short, long, global = true)]
    verbose: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// The Soulseek client (slskd).
    #[command(subcommand)]
    Slskd(SlskdCommand),
    /// The lists to follow.
    #[command(subcommand)]
    Source(SourceCommand),
    /// Read every enabled source (or one) into the database.
    Sync {
        /// Only this source id.
        #[arg(long = "source")]
        source_id: Option<i64>,
    },
    /// Search Soulseek for tracks that are due (new, or not found and due for a retry).
    Search {
        /// Most tracks to search.
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Search these track ids.
        #[arg(short, long = "track")]
        tracks: Vec<i64>,
    },
    /// Start downloads for matched tracks and follow them.
    Download {
        /// Don't wait for them to finish.
        #[arg(long)]
        no_wait: bool,
    },
    /// Run the worker (sync, search, download, import) and slskd until Ctrl+C, without the window.
    Run,
    /// Pause syncing and/or searching and downloading (both by default). Kept across restarts.
    Pause(PauseWhat),
    /// Resume what `unz pause` stopped (both by default).
    Resume(PauseWhat),
    /// Index the library and the extra folders, then mark tracks you already have.
    Scan,
    /// Write one .m3u8 per source into <library>/_playlists, in the source's order.
    Playlists,
    /// Track counts by status.
    Status,
    /// List tracks, newest first.
    Tracks {
        /// Only this status (e.g. needs_review, not_found).
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Show the Soulseek files found for a track.
    Candidates {
        track_id: i64,
        /// Also show the files the matcher rejected.
        #[arg(long)]
        misses: bool,
    },
    /// Download a specific file for a track (e.g. after review).
    Pick { track_id: i64, candidate_id: i64 },
    /// Stop looking for these tracks.
    Ignore {
        #[arg(required = true)]
        track_ids: Vec<i64>,
    },
    /// Search a track again now, optionally with your own search words ("" = automatic again).
    Retry {
        track_id: i64,
        #[arg(long)]
        query: Option<String>,
    },
    /// Check audio files for fakes (e.g. a FLAC made from an MP3) by their spectrum.
    Check {
        /// Files to check; nothing given: every file in the library.
        files: Vec<PathBuf>,
        /// Also save a spectrogram picture of each file (data/cache/spectrograms).
        #[arg(long)]
        pictures: bool,
        /// Show only suspect and fake files.
        #[arg(long)]
        problems: bool,
    },
}

#[derive(Subcommand)]
enum SlskdCommand {
    /// Check that slskd answers, the API key works and it's logged in to Soulseek.
    Check,
    /// Run a raw Soulseek search and print the files found.
    Search {
        query: String,
        /// Most rows to print.
        #[arg(long, default_value_t = 25)]
        limit: usize,
        /// Include files that aren't audio.
        #[arg(long)]
        all: bool,
    },
}

#[derive(Subcommand)]
enum SourceCommand {
    /// Add a YouTube playlist/video, SoundCloud likes/set, or Bandcamp wishlist.
    Add {
        url: String,
        /// A name to show instead of the list's own.
        #[arg(long)]
        name: Option<String>,
    },
    /// List the sources.
    List,
    /// Remove a source (its tracks stay).
    Remove { source_id: i64 },
}

#[derive(Args)]
struct PauseWhat {
    /// Only syncing sources.
    #[arg(long)]
    sync: bool,
    /// Only searching and downloading.
    #[arg(long)]
    downloads: bool,
}

fn main() {
    let cli = Cli::parse();
    let level = if cli.verbose { "debug" } else { "info" };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or(format!("warn,unz_core={level}")))
        .format_timestamp(None)
        .format_target(false)
        .init();
    match run(cli.command) {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(1);
        }
    }
}

/// Settings from config.toml and the environment (the base for the worker), the
/// database, and the settings with the app's changes on top.
fn open() -> Result<(Settings, Database, Settings)> {
    let base = Settings::load()?;
    let db = Database::open(&base.db_path)?;
    let settings = base.with_overrides(&db.connect()?)?;
    Ok((base, db, settings))
}

fn client(s: &Settings) -> SlskdClient {
    SlskdClient::new(&s.slskd.url, &s.slskd.api_key)
}

fn pipeline(db: &Database, s: &Settings) -> Result<Pipeline<SlskdClient>> {
    Ok(Pipeline::new(db.connect()?, client(s), s.clone()))
}

fn run(command: Command) -> Result<i32> {
    let (base, db, s) = open()?;
    match command {
        Command::Slskd(SlskdCommand::Check) => slskd_check(&s),
        Command::Slskd(SlskdCommand::Search { query, limit, all }) => slskd_search(&s, &query, limit, all),
        Command::Source(cmd) => source(&db.connect()?, cmd),
        Command::Sync { source_id } => sync_sources(&db, &s, source_id),
        Command::Search { limit, tracks } => search(&db, &s, limit, tracks),
        Command::Download { no_wait } => download(&db, &s, !no_wait),
        Command::Run => run_worker(db, base),
        Command::Pause(what) => set_pause(&db.connect()?, true, what),
        Command::Resume(what) => set_pause(&db.connect()?, false, what),
        Command::Scan => scan(&db, &s),
        Command::Playlists => {
            for (path, n) in playlists::write_all(&db.connect()?, &s.library_dir)? {
                println!("{n:4} tracks  {}", path.display());
            }
            Ok(0)
        }
        Command::Status => status(&db.connect()?),
        Command::Tracks { status, limit } => tracks(&db.connect()?, status.as_deref(), limit),
        Command::Candidates { track_id, misses } => candidates(&db.connect()?, track_id, misses),
        Command::Pick { track_id, candidate_id } => {
            if pipeline(&db, &s)?.download_candidate(track_id, candidate_id)? {
                println!("Queued. Follow it with `unz download` or in the app.");
                Ok(0)
            } else {
                bail!("slskd didn't take that file (see above); try another")
            }
        }
        Command::Ignore { track_ids } => {
            let conn = db.connect()?;
            for id in &track_ids {
                actions::ignore(&conn, *id)?;
            }
            println!("Ignored {} track(s).", track_ids.len());
            Ok(0)
        }
        Command::Check {
            files,
            pictures,
            problems,
        } => check(&db, &s, files, pictures, problems),
        Command::Retry { track_id, query } => {
            let conn = db.connect()?;
            if store::track(&conn, track_id)?.is_none() {
                bail!("no track #{track_id}");
            }
            actions::search_again(&conn, track_id, query.as_deref())?;
            println!("Track #{track_id} will be searched again.");
            Ok(0)
        }
    }
}

// ------------------------------------------------------------------ slskd

fn slskd_check(s: &Settings) -> Result<i32> {
    let info = client(s)
        .application()
        .with_context(|| format!("asking slskd at {}", s.slskd.url))?;
    let version = info["version"]["full"]
        .as_str()
        .or(info["version"]["current"].as_str())
        .unwrap_or("?");
    let server = &info["server"];
    println!("slskd {version} at {}", s.slskd.url);
    println!(
        "Soulseek server: {}  user: {}",
        server["state"].as_str().unwrap_or("?"),
        info["user"]["username"].as_str().unwrap_or("?")
    );
    if server["isLoggedIn"].as_bool() == Some(true) {
        println!("OK: logged in to Soulseek");
        Ok(0)
    } else {
        println!("slskd is up but not logged in to Soulseek; check the account in the app's Settings");
        Ok(2)
    }
}

fn slskd_search(s: &Settings, query: &str, limit: usize, all: bool) -> Result<i32> {
    let limits = SearchLimits {
        timeout_s: s.search.timeout_s.into(),
        response_limit: s.search.response_limit,
        file_limit: s.search.file_limit,
        ..Default::default()
    };
    eprintln!("Searching Soulseek for {query}…");
    let responses = client(s).search(query, &limits)?;
    let mut rows: Vec<_> = responses
        .iter()
        .flat_map(|r| r.files.iter().map(move |f| (r, f, file_ext(f))))
        .filter(|(_, _, ext)| all || AUDIO_EXTS.contains(&ext.as_str()))
        .collect();
    rows.sort_by_key(|(r, _, _)| (!r.has_free_upload_slot, r.queue_length, -r.upload_speed));
    println!("{} files from {} peers", rows.len(), responses.len());
    let lines = rows.iter().take(limit).map(|(r, f, ext)| {
        let path = f.filename.replace('\\', "/");
        let short = path
            .rsplitn(3, '/')
            .take(2)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("/");
        let quality = match (f.bit_rate, f.bit_depth, f.sample_rate) {
            (Some(kbps), _, _) => kbps.to_string(),
            (None, Some(bits), Some(rate)) => format!("{bits}/{}k", rate / 1000),
            _ => String::new(),
        };
        vec![
            r.username.clone(),
            short,
            ext.clone(),
            quality,
            dur(f.length.map(|l| l as f64)),
            format!("{:.1}", f.size as f64 / 1e6),
            if r.has_free_upload_slot { "yes" } else { "no" }.into(),
            r.queue_length.to_string(),
            (r.upload_speed / 1024).to_string(),
        ]
    });
    table(
        &["user", "file", "fmt", "kbps", "len", "MB", "slot", "queue", "KB/s"],
        lines,
    );
    Ok(0)
}

// ------------------------------------------------------------------ sources

fn source(conn: &Connection, cmd: SourceCommand) -> Result<i32> {
    match cmd {
        SourceCommand::Add { url, name } => {
            let before = store::sources(conn)?.len();
            let id = actions::add_source(conn, &url)?;
            if store::sources(conn)?.len() == before {
                bail!("already added (#{id}): {url}");
            }
            if let Some(name) = name {
                conn.execute(
                    "UPDATE sources SET name = ?1 WHERE id = ?2",
                    rusqlite::params![name, id],
                )?;
            }
            println!("Added source #{id}. Read it with `unz sync`.");
        }
        SourceCommand::List => {
            let rows = store::sources(conn)?.into_iter().map(|row| {
                let s = row.source;
                vec![
                    s.id.to_string(),
                    s.kind.as_str().into(),
                    s.name.unwrap_or_default(),
                    row.tracks.to_string(),
                    row.have.to_string(),
                    s.last_synced_at
                        .map_or("never".into(), |t| t.format("%Y-%m-%d %H:%M").to_string()),
                    if s.enabled { "" } else { "paused" }.into(),
                    s.url,
                ]
            });
            table(&["id", "kind", "name", "tracks", "have", "last sync", "", "url"], rows);
        }
        SourceCommand::Remove { source_id } => {
            if !store::sources(conn)?.iter().any(|r| r.source.id == source_id) {
                bail!("no source #{source_id}");
            }
            actions::delete_source(conn, source_id)?;
            println!("Removed source #{source_id}; its tracks stay.");
        }
    }
    Ok(0)
}

fn sync_sources(db: &Database, s: &Settings, only: Option<i64>) -> Result<i32> {
    let yt_dlp = YtDlp::ensure()?;
    eprintln!("Syncing…");
    let outcomes = sync::sync_all(&mut db.connect()?, only, &yt_dlp, &s.bandcamp)?;
    if outcomes.is_empty() {
        bail!("no sources; add one with: unz source add <url>");
    }
    let mut failed = false;
    for o in outcomes {
        match o.result {
            Err(e) => {
                println!("✗ {}: {e}", o.label);
                failed = true;
            }
            Ok(r) => {
                let mut extra = vec![];
                if r.skipped_sets > 0 {
                    extra.push(format!("{} sets/releases ignored", r.skipped_sets));
                }
                if r.removed > 0 {
                    extra.push(format!("{} removed", r.removed));
                }
                if r.reappeared > 0 {
                    extra.push(format!("{} back", r.reappeared));
                }
                if r.unresolved > 0 {
                    extra.push(format!("{} unreadable, retried next sync", r.unresolved));
                }
                let extra = if extra.is_empty() {
                    String::new()
                } else {
                    format!("; {}", extra.join(", "))
                };
                println!(
                    "✓ {}: {} listed, {} new ({} new tracks){extra}",
                    o.label, r.listed, r.new_items, r.new_tracks
                );
            }
        }
    }
    if s.library.write_playlists {
        playlists::write_all(&db.connect()?, &s.library_dir)?;
    }
    Ok(if failed { 1 } else { 0 })
}

// ------------------------------------------------------------------ pipeline

fn search(db: &Database, s: &Settings, limit: usize, tracks: Vec<i64>) -> Result<i32> {
    let mut p = pipeline(db, s)?;
    let only = (!tracks.is_empty()).then_some(tracks.as_slice());
    let marked = p.mark_in_library(only)?;
    if marked > 0 {
        println!("{marked} track(s) already in the library, skipped (see: unz tracks --status in_library)");
    }
    let ids = if tracks.is_empty() {
        p.due_track_ids(Some(limit))?
    } else {
        tracks.clone()
    };
    if ids.is_empty() {
        println!("Nothing to search.");
        return Ok(0);
    }
    for (i, id) in ids.iter().enumerate() {
        let Some(t) = store::track(p.conn(), *id)? else {
            println!("no track #{id}");
            continue;
        };
        let label = format!("{} - {}", t.artist, t.full_title());
        eprintln!("[{}/{}] {label}", i + 1, ids.len());
        match p.search_track(*id) {
            Ok(status) => println!("{:12} #{id} {label}", status.as_str()),
            Err(e) if format!("{e}").contains("daily search cap") => {
                println!("{e}");
                break;
            }
            Err(e) => return Err(e),
        }
    }
    Ok(0)
}

fn download(db: &Database, s: &Settings, wait: bool) -> Result<i32> {
    let mut p = pipeline(db, s)?;
    p.mark_in_library(None)?;
    println!("Started {} download(s).", p.start_downloads()?);
    if wait {
        loop {
            let r = p.poll_downloads()?;
            p.start_downloads()?;
            if r.imported > 0 || r.failed > 0 {
                println!("imported {}, failed {}", r.imported, r.failed);
            }
            let now = actions::now_playing(p.conn())?;
            if now.downloads.is_empty() {
                break;
            }
            let line: Vec<String> = now
                .downloads
                .iter()
                .map(|d| {
                    let name: String = d.label.chars().take(30).collect();
                    format!(
                        "{name} {} {:.0}%",
                        d.slskd_state.as_deref().unwrap_or("queued"),
                        d.progress
                    )
                })
                .collect();
            eprintln!("{}", line.join(" | "));
            std::thread::sleep(Duration::from_secs(3));
        }
        println!("No active downloads.");
    }
    if s.library.write_playlists {
        p.write_playlists()?;
    }
    Ok(0)
}

fn run_worker(db: Database, base: Settings) -> Result<i32> {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    ctrlc::set_handler(move || flag.store(true, Ordering::Relaxed)).context("catching Ctrl+C")?;
    let manager = SlskdManager::new(db.clone(), base.clone());
    let starting = manager.clone();
    std::thread::spawn(move || starting.run());
    let worker = Worker::spawn(db, base, Some(manager.clone()));
    println!("Running; press Ctrl+C to stop.");
    let mut last = String::new();
    while !stop.load(Ordering::Relaxed) {
        let state = manager.state();
        let line = format!("Soulseek: {}", state.message);
        if line != last {
            println!("{line}");
            last = line;
        }
        std::thread::sleep(Duration::from_millis(300));
    }
    println!("Stopping…");
    drop(worker); // finishes its step first
    drop(manager); // stops our slskd
    Ok(0)
}

fn set_pause(conn: &Connection, paused: bool, what: PauseWhat) -> Result<i32> {
    let both = !what.sync && !what.downloads;
    let mut done = vec![];
    if both || what.sync {
        config::save(conn, "worker.sync_paused", paused.into())?;
        done.push("syncing");
    }
    if both || what.downloads {
        config::save(conn, "worker.downloads_paused", paused.into())?;
        done.push("downloading");
    }
    println!(
        "{} {} (a running app or `unz run` picks it up within seconds)",
        done.join(" and "),
        if paused { "paused" } else { "resumed" }
    );
    Ok(0)
}

// ------------------------------------------------------------------ library

fn scan(db: &Database, s: &Settings) -> Result<i32> {
    let dirs = s.library.dirs(&s.library_dir);
    let names: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    eprintln!("Scanning {}…", names.join(", "));
    let r = library_index::scan(&mut db.connect()?, &dirs)?;
    println!(
        "{} audio files: {} new, {} changed, {} gone",
        r.files, r.added, r.updated, r.removed
    );
    for d in r.missing_dirs {
        println!("folder not found: {d}");
    }
    let n = pipeline(db, s)?.mark_in_library(None)?;
    println!(
        "{n} wanted track(s) are already in the library{}",
        if n > 0 { " (now: in_library)" } else { "" }
    );
    Ok(0)
}

// ------------------------------------------------------------------ tracks

fn status(conn: &Connection) -> Result<i32> {
    let counts = store::status_counts(conn)?;
    let total: i64 = counts.iter().map(|(_, n)| n).sum();
    let rows = TrackStatus::ALL
        .iter()
        .filter_map(|st| {
            counts
                .iter()
                .find(|(s, n)| s == st && *n > 0)
                .map(|(_, n)| vec![st.as_str().to_string(), n.to_string()])
        })
        .chain([vec!["total".into(), total.to_string()]]);
    table(&["status", "tracks"], rows);
    Ok(0)
}

fn tracks(conn: &Connection, status: Option<&str>, limit: usize) -> Result<i32> {
    let wanted = match status {
        Some(text) => Some(TrackStatus::parse(text).with_context(|| {
            let names: Vec<&str> = TrackStatus::ALL.iter().map(|s| s.as_str()).collect();
            format!("unknown status {text:?}; one of: {}", names.join(", "))
        })?),
        None => None,
    };
    let mut all = store::tracks(conn)?;
    all.sort_by_key(|r| std::cmp::Reverse(r.track.id));
    let rows = all
        .into_iter()
        .filter(|r| wanted.is_none_or(|w| r.track.status == w))
        .take(limit)
        .map(|r| {
            let t = r.track;
            vec![
                t.id.to_string(),
                t.status.as_str().into(),
                t.artist,
                t.title,
                t.mix.unwrap_or_default(),
                dur(t.duration_s),
                t.error.unwrap_or_default(),
            ]
        });
    table(&["id", "status", "artist", "title", "mix", "len", "note"], rows);
    Ok(0)
}

fn candidates(conn: &Connection, track_id: i64, misses: bool) -> Result<i32> {
    let detail = actions::track_detail(conn, track_id)?.with_context(|| format!("no track #{track_id}"))?;
    let t = &detail.track;
    println!(
        "#{} {} - {}  {}  [{}]",
        t.id,
        t.artist,
        t.full_title(),
        dur(t.duration_s),
        t.status.as_str()
    );
    let mut list: Vec<&actions::CandidateRow> = detail.good.iter().chain(&detail.failed).collect();
    if misses {
        list.extend(&detail.misses);
    }
    list.sort_by(|a, b| b.score.total_cmp(&a.score));
    let rows = list.into_iter().map(|c| {
        let path = c.filename.replace('\\', "/");
        let tail: String = path
            .chars()
            .rev()
            .take(70)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        let note = if c.failed {
            c.fail_reason.clone()
        } else {
            c.reject_reason.clone()
        };
        vec![
            c.id.to_string(),
            format!("{:.0}", c.score),
            tail,
            c.quality(),
            dur(c.length_s),
            format!(
                "{} {}",
                c.username,
                if c.peer_free_slot {
                    "slot".into()
                } else {
                    format!("q{}", c.peer_queue)
                }
            ),
            note.unwrap_or_default(),
        ]
    });
    table(&["id", "score", "file", "fmt", "len", "peer", "note"], rows);
    Ok(0)
}

// ------------------------------------------------------------------ output

/// 383.4 -> "6:23".
fn dur(seconds: Option<f64>) -> String {
    match seconds {
        Some(s) if s > 0.0 => format!("{}:{:02}", (s / 60.0) as u64, (s % 60.0) as u64),
        _ => String::new(),
    }
}

/// Prints rows in aligned columns; very long cells are cut.
fn check(db: &Database, s: &Settings, files: Vec<PathBuf>, pictures: bool, problems: bool) -> Result<i32> {
    let conn = db.connect()?;
    let from_library = files.is_empty();
    let files = if from_library {
        let mut stmt = conn.prepare("SELECT path FROM library_files ORDER BY path")?;
        let paths = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        paths.into_iter().map(PathBuf::from).collect()
    } else {
        files
    };
    let data_dir = s.db_path.parent().unwrap_or(Path::new(".")).to_path_buf();
    let mut rows = Vec::new();
    let mut bad = 0;
    for path in &files {
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match quality::check_file(path) {
            Ok((report, audio)) => {
                if from_library {
                    quality::store(&conn, path, &report)?;
                }
                if pictures {
                    quality::save_spectrogram(&audio, &quality::spectrogram_path(&data_dir, path))?;
                }
                if report.verdict != quality::Verdict::Ok {
                    bad += 1;
                } else if problems {
                    continue;
                }
                rows.push(vec![report.verdict.as_str().into(), name, report.note]);
            }
            Err(e) => rows.push(vec!["error".into(), name, format!("{e:#}")]),
        }
    }
    table(&["verdict", "file", "note"], rows);
    println!("{} checked, {bad} suspect or fake", files.len());
    Ok(0)
}

fn table(headers: &[&str], rows: impl IntoIterator<Item = Vec<String>>) {
    const MAX: usize = 60;
    let cut = |s: &str| -> String {
        if s.chars().count() > MAX {
            s.chars().take(MAX - 1).chain(['…']).collect()
        } else {
            s.to_string()
        }
    };
    let rows: Vec<Vec<String>> = rows.into_iter().map(|r| r.iter().map(|c| cut(c)).collect()).collect();
    let mut widths: Vec<usize> = headers.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |cells: Vec<String>| {
        let padded: Vec<String> = cells.iter().zip(&widths).map(|(c, w)| format!("{c:w$}")).collect();
        println!("{}", padded.join("  ").trim_end());
    };
    line(headers.iter().map(|h| h.to_string()).collect());
    for row in rows {
        line(row);
    }
}
