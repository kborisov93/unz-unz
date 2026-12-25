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
use unz_core::analysis::{self, key::Key};
use unz_core::config::{self, Settings};
use unz_core::db::Database;
use unz_core::matcher::{AUDIO_EXTS, file_ext};
use unz_core::models::TrackStatus;
use unz_core::pipeline::Pipeline;
use unz_core::slskd::{SearchLimits, SlskdClient};
use unz_core::slskd_manager::SlskdManager;
use unz_core::sources::YtDlp;
use unz_core::tagging::{self, clean, online};
use unz_core::worker::Worker;
use unz_core::{actions, library_index, own_playlists, playlists, quality, rekordbox, store, sync};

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
    /// Write one .m3u8 per source into <library>/_playlists, in the source's order, and
    /// one for each of your own playlists.
    Playlists,
    /// Your own playlists: put tracks together, then `unz usb export --playlist`.
    #[command(subcommand)]
    Playlist(PlaylistCommand),
    /// Track counts by status.
    Status,
    /// Lets an AI assistant (e.g. Claude) look through the library and fix it:
    /// an MCP server on stdin and stdout. Add this program with the argument
    /// `mcp` to the assistant's MCP servers (see the README).
    Mcp,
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
    /// Analyze audio: BPM, beat grid, key, energy and cue points.
    Analyze {
        /// Files to analyze (results are only printed); nothing given: the library (results are stored).
        files: Vec<PathBuf>,
        /// Afterwards, compare the library results with the BPM and key tags already in the files.
        #[arg(long)]
        compare: bool,
    },
    /// Tags: BPM, key and energy from the analysis; album, label, year, genre and
    /// cover from MusicBrainz (and Discogs with a token); tidy artist/title tags and
    /// file names. Nothing chosen: all three. Only files in the download folder change.
    Tag {
        /// Write the stored analysis (BPM, key, energy).
        #[arg(long)]
        analysis: bool,
        /// Look tracks up online.
        #[arg(long)]
        online: bool,
        /// Tidy artist and title tags and file names (shows the changes; add --apply to make them).
        #[arg(long)]
        clean: bool,
        /// Make the --clean changes.
        #[arg(long)]
        apply: bool,
        /// Online: ask again, even if asked in the last 30 days.
        #[arg(long)]
        fresh: bool,
        /// Only these tracks (by number, see `unz tracks`).
        #[arg(long = "track")]
        tracks: Vec<i64>,
    },
    /// Write a rekordbox.xml (tracks with beat grid, key and cues; a playlist per source)
    /// for Rekordbox's "rekordbox xml" library.
    Rekordbox {
        /// Where to write it.
        #[arg(default_value = "data/rekordbox.xml")]
        path: PathBuf,
        /// Only these sources (by number, see `unz source list`).
        #[arg(long = "source")]
        sources: Vec<i64>,
        /// Only these of your own playlists (by number, see `unz playlist list`).
        #[arg(long = "playlist")]
        playlists: Vec<i64>,
    },
    /// Put the library on a USB stick for Pioneer players (no Rekordbox needed).
    #[command(subcommand)]
    Usb(UsbCommand),
    /// Make each track's picture (the file's cover, else the source's picture; a file
    /// without a cover gets that picture too). The worker does this by itself.
    Artwork,
    /// Look for a new version. The Windows download installs it (it then runs from
    /// the next start); builds from source say where to get it.
    Update {
        /// Install from a downloaded zip instead (its .sha256 file must sit next to it).
        #[arg(long)]
        zip: Option<PathBuf>,
    },
    /// Files that sound worse than they should, and the hunt for better versions.
    #[command(subcommand)]
    Quality(QualityCommand),
    /// What tracks sound like: styles, sounds in them (acid, vocals...), your own tags (a model listens).
    #[command(subcommand)]
    Sound(SoundCommand),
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
enum PlaylistCommand {
    /// Your playlists, by number.
    List,
    /// The tracks of a playlist, in order.
    Show {
        playlist: i64,
    },
    /// Make a new one.
    Create {
        name: String,
    },
    Rename {
        playlist: i64,
        name: String,
    },
    /// Delete a playlist (its tracks stay).
    Delete {
        playlist: i64,
    },
    /// Put tracks (by number, see `unz tracks`) or files of the library at the end.
    Add {
        playlist: i64,
        #[arg(required = true)]
        tracks: Vec<String>,
    },
    /// Take tracks out.
    Remove {
        playlist: i64,
        #[arg(required = true)]
        track_ids: Vec<i64>,
    },
}

#[derive(Subcommand)]
enum QualityCommand {
    /// Tracks whose file sounds bad, and those still looking for a better one.
    List,
    /// Search again for better versions (new people share files all the time).
    Retry {
        /// These tracks (by number).
        track_ids: Vec<i64>,
        /// Every flagged track.
        #[arg(long)]
        all_flagged: bool,
    },
    /// Put a flagged track on USB sticks anyway (the flag stays).
    Accept {
        track_ids: Vec<i64>,
        /// Take it back: keep it off sticks again.
        #[arg(long)]
        undo: bool,
    },
}

#[derive(Subcommand)]
enum SoundCommand {
    /// Let the model hear one file and print what it heard (stores nothing).
    Hear { file: PathBuf },
    /// Hear library files not heard yet (the worker does this by itself).
    Run {
        /// Stop after this many files.
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Your sound tags and how many examples each has.
    Tags,
    /// Learn every tag again from its examples, and suggest it anew.
    Train,
    /// Say a tag fits these tracks (or, with --no, that it doesn't).
    Tag {
        tag: String,
        track_ids: Vec<i64>,
        #[arg(long)]
        no: bool,
    },
    /// Tracks that sound like this one.
    Like {
        track_id: i64,
        #[arg(long, default_value_t = 10)]
        n: usize,
    },
}

#[derive(Subcommand)]
enum UsbCommand {
    /// Copy the music and write both Rekordbox libraries, analysis files and covers.
    Export {
        /// The stick (its root folder, e.g. /media/you/STICK or E:\).
        target: PathBuf,
        /// Only these sources (by number); default: every downloaded track.
        #[arg(long = "source")]
        sources: Vec<i64>,
        /// Only these of your own playlists (by number, see `unz playlist list`).
        #[arg(long = "playlist")]
        playlists: Vec<i64>,
        /// old: Device Library only (export.pdb); new: OneLibrary only; both (default).
        #[arg(long, default_value = "both")]
        format: String,
        /// The stick has a library Rekordbox made: move it aside (PIONEER.backup-...) and write ours.
        #[arg(long)]
        replace: bool,
    },
    /// Read a stick's libraries back and check every track's files.
    Check { target: PathBuf },
    /// List the drives that look like USB sticks.
    Drives,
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
    /// Only analysing the library's files (not part of "both").
    #[arg(long)]
    analysis: bool,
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
        Command::Mcp => {
            // stdout carries the protocol: anything else printed there would break it (logs go to stderr)
            unz_core::mcp::serve(&db, std::io::stdin().lock(), std::io::stdout().lock())?;
            Ok(0)
        }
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
        Command::Playlist(command) => playlist(&db.connect()?, command),
        Command::Analyze { files, compare } => analyze(&db, &s, files, compare),
        Command::Rekordbox {
            path,
            sources,
            playlists,
        } => {
            let export = rekordbox::collect(&db.connect()?, &s, &rekordbox::Selection { sources, playlists })?;
            rekordbox::xml::write(&export, &path)?;
            println!(
                "{}: {} tracks, {} playlists.",
                path.display(),
                export.tracks.len(),
                export.playlists.len()
            );
            Ok(0)
        }
        Command::Usb(UsbCommand::Export {
            target,
            sources,
            playlists,
            format,
            replace,
        }) => {
            let options = rekordbox::usb::UsbOptions {
                device_library: format != "new",
                one_library: format != "old",
                replace_foreign: replace,
            };
            let export = rekordbox::collect(&db.connect()?, &s, &rekordbox::Selection { sources, playlists })?;
            let mut last = String::new();
            let report = rekordbox::usb::export(&target, &export, &options, &mut |_, what| {
                if what != last && !what.starts_with("Copying") {
                    println!("{what}");
                    last = what.to_string();
                }
            })?;
            if let Some(backup) = &report.backup {
                println!("The stick's Rekordbox library was moved to {}.", backup.display());
            }
            for w in &report.warnings {
                println!("warning: {w}");
            }
            println!(
                "{} tracks, {} playlists: {} copied ({:.0} MB), {} already there, {} removed.",
                report.tracks,
                report.playlists,
                report.copied,
                report.bytes_copied as f64 / 1e6,
                report.kept,
                report.removed
            );
            if report.held_back > 0 {
                println!(
                    "{} low-quality tracks left off (see `unz quality list`; `unz quality accept` puts one on).",
                    report.held_back
                );
            }
            Ok(0)
        }
        Command::Quality(cmd) => quality_command(&db.connect()?, cmd),
        Command::Sound(cmd) => sound_command(&db.connect()?, &s, cmd),
        Command::Update { zip } => update(zip),
        Command::Artwork => {
            let conn = db.connect()?;
            let web = unz_core::tagging::online::UreqWeb::default();
            let (mut made, mut none) = (0, 0);
            while let Some(id) = unz_core::artwork::next_without_art(&conn)? {
                match unz_core::artwork::fill(&conn, &s, &web, id) {
                    Ok(Some(_)) => made += 1,
                    Ok(None) => none += 1,
                    Err(e) => {
                        none += 1;
                        println!("track {id}: {e:#}");
                    }
                }
            }
            println!("{made} pictures made, {none} tracks without one.");
            Ok(0)
        }
        Command::Usb(UsbCommand::Drives) => {
            let drives = rekordbox::usb::drives();
            if drives.is_empty() {
                println!("No USB drives found. You can still give a folder to `unz usb export`.");
            }
            for d in drives {
                println!(
                    "{}  {}  {:.1} of {:.1} GB free{}",
                    d.path.display(),
                    d.name,
                    d.free as f64 / 1e9,
                    d.total as f64 / 1e9,
                    if d.has_library {
                        "  (has a Rekordbox library)"
                    } else {
                        ""
                    }
                );
            }
            Ok(0)
        }
        Command::Usb(UsbCommand::Check { target }) => {
            let report = rekordbox::usb::check(&target)?;
            if let Some((tracks, playlists)) = report.device_library {
                println!("Device Library (export.pdb): {tracks} tracks, {playlists} playlists");
            }
            if let Some((tracks, playlists, cues)) = report.one_library {
                println!("OneLibrary (exportLibrary.db): {tracks} tracks, {playlists} playlists, {cues} cues");
            }
            println!(
                "{}",
                if report.ours {
                    "Written by unz-unz."
                } else {
                    "Written by Rekordbox (or another program)."
                }
            );
            for p in &report.problems {
                println!("problem: {p}");
            }
            Ok(if report.problems.is_empty() { 0 } else { 1 })
        }
        Command::Tag {
            analysis,
            online,
            clean,
            apply,
            fresh,
            tracks,
        } => {
            let all = !(analysis || online || clean);
            tag(
                &db,
                &s,
                all || analysis,
                all || online,
                all || clean,
                apply,
                fresh,
                &tracks,
            )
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
    let outcomes = sync::sync_all(&mut db.connect()?, only, &yt_dlp, &s.bandcamp, &|| false)?;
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
    manager.watch();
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
    worker.ask_to_stop();
    manager.shut_down(); // stops our slskd, and with it a search in progress
    worker.stop_within(Duration::from_secs(15)); // finishes its step
    Ok(0)
}

fn playlist(conn: &Connection, command: PlaylistCommand) -> Result<i32> {
    match command {
        PlaylistCommand::List => {
            for p in own_playlists::all(conn)? {
                println!("{:>4}  {} ({} tracks)", p.id, p.name, p.tracks.len());
            }
        }
        PlaylistCommand::Show { playlist } => {
            for (n, id) in own_playlists::tracks(conn, playlist)?.into_iter().enumerate() {
                if let Some(row) = store::track(conn, id)? {
                    let missing = if row.local_path.is_none() {
                        "  (no file yet)"
                    } else {
                        ""
                    };
                    println!("{:>3}. [{id}] {} - {}{missing}", n + 1, row.artist, row.full_title());
                }
            }
        }
        PlaylistCommand::Create { name } => {
            let id = own_playlists::create(conn, &name)?;
            println!("Playlist {id} made.");
        }
        PlaylistCommand::Rename { playlist, name } => own_playlists::rename(conn, playlist, &name)?,
        PlaylistCommand::Delete { playlist } => own_playlists::delete(conn, playlist)?,
        PlaylistCommand::Add { playlist, tracks } => {
            let mut ids = Vec::new();
            for t in &tracks {
                match t.parse::<i64>() {
                    Ok(id) if id > 0 && store::track(conn, id)?.is_some() => ids.push(id),
                    Ok(id) => bail!("there is no track {id}"),
                    Err(_) => {
                        let path = dunce::canonicalize(t).with_context(|| format!("there is no track or file {t}"))?;
                        library_index::add_file(conn, &path)?;
                        let file: i64 = conn.query_row(
                            "SELECT id FROM library_files WHERE path = ?1",
                            [path.to_string_lossy()],
                            |r| r.get(0),
                        )?;
                        ids.extend(store::as_tracks(conn, &[-file])?);
                    }
                }
            }
            println!("{} added.", own_playlists::add(conn, playlist, &ids)?);
        }
        PlaylistCommand::Remove { playlist, track_ids } => own_playlists::remove(conn, playlist, &track_ids)?,
    }
    Ok(0)
}

fn set_pause(conn: &Connection, paused: bool, what: PauseWhat) -> Result<i32> {
    let both = !what.sync && !what.downloads && !what.analysis;
    let mut done = vec![];
    if both || what.sync {
        config::save(conn, "worker.sync_paused", paused.into())?;
        done.push("syncing");
    }
    if both || what.downloads {
        config::save(conn, "worker.downloads_paused", paused.into())?;
        done.push("downloading");
    }
    if what.analysis {
        config::save(conn, "worker.analysis_paused", paused.into())?;
        done.push("analysing");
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

/// `unz update`: looks for a new version, and installs it where that's possible.
fn update(zip: Option<PathBuf>) -> Result<i32> {
    use unz_core::update;
    let dir = std::env::current_exe()?
        .parent()
        .context("where this program is")?
        .to_path_buf();
    if let Some(zip) = zip {
        let mut sha = zip.clone().into_os_string();
        sha.push(".sha256");
        update::replace(&std::fs::read(&zip)?, &std::fs::read_to_string(&sha)?, &dir)?;
        println!("Installed from {}; it runs from the next start.", zip.display());
        return Ok(0);
    }
    let Some(release) = update::check()? else {
        println!("unz-unz {} is the latest version.", update::VERSION);
        return Ok(0);
    };
    if !update::self_updating() {
        println!("Version {} is out: {}", release.version, release.page);
        return Ok(0);
    }
    println!("Getting version {}…", release.version);
    update::install(&release, &std::env::current_exe()?)?;
    println!("Version {} is installed; it runs from the next start.", release.version);
    Ok(0)
}

fn analyze(db: &Database, s: &Settings, files: Vec<PathBuf>, compare: bool) -> Result<i32> {
    let notation = s.analysis.key_notation;
    let key = |k: Option<Key>| k.map_or("-".into(), |k| k.written(notation));
    if !files.is_empty() {
        let mut rows = Vec::new();
        for path in &files {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            match analysis::analyze_file(path, &s.analysis) {
                Ok(a) => rows.push(vec![
                    name,
                    a.bpm().map_or("-".into(), |b| format!("{b:.2}")),
                    key(a.key),
                    a.energy.to_string(),
                    a.grid.as_ref().map_or("-".into(), |g| {
                        let bends = if g.bends.is_empty() { "" } else { ", bending" };
                        format!("{:.3}s{bends}", g.downbeat_s)
                    }),
                    a.cues
                        .iter()
                        .map(|c| match c.hot_letter() {
                            Some(l) => format!("{l} {}", clock(c.time_s)),
                            None => format!("{} {}", c.label, clock(c.time_s)),
                        })
                        .collect::<Vec<_>>()
                        .join(", "),
                ]),
                Err(e) => rows.push(vec![name, "error".into(), format!("{e:#}")]),
            }
        }
        table(&["file", "bpm", "key", "energy", "first 1", "cues"], rows);
        return Ok(0);
    }

    let conn = db.connect()?;
    let mut settings = s.clone();
    settings.analysis.enabled = true;
    let mut done = 0;
    let started = std::time::Instant::now();
    while let Some(path) = analysis::next_unprocessed(&conn, &settings)? {
        let result = analysis::process(&conn, &path, &settings)?;
        done += 1;
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        match result.analysis {
            Some(a) => println!(
                "{name}: {} BPM, {}, energy {}",
                a.bpm().map_or("-".into(), |b| format!("{b:.2}")),
                key(a.key),
                a.energy
            ),
            None => println!("{name}: could not be read"),
        }
    }
    println!("{done} analyzed in {:.0}s", started.elapsed().as_secs_f64());
    if compare {
        compare_with_tags(&conn)?;
    }
    Ok(0)
}

#[allow(clippy::too_many_arguments)]
fn tag(
    db: &Database,
    s: &Settings,
    analysis: bool,
    online: bool,
    clean: bool,
    apply: bool,
    fresh: bool,
    only: &[i64],
) -> Result<i32> {
    let conn = db.connect()?;
    if analysis {
        let mut settings = s.clone();
        settings.tagging.write_analysis = true;
        let (changed, seen) = tagging::write_stored_analysis(&conn, &settings)?;
        println!("Analysis: tags written in {changed} of {seen} analyzed files.");
    }
    if online {
        let mut settings = s.clone();
        settings.tagging.online = true;
        let web = online::UreqWeb::default();
        let ids: Vec<i64> = if only.is_empty() {
            let mut stmt = conn.prepare("SELECT id FROM tracks WHERE local_path IS NOT NULL ORDER BY artist, title")?;
            stmt.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?
        } else {
            only.to_vec()
        };
        let (mut matched, mut written) = (0, 0);
        for id in &ids {
            let Some(t) = store::track(&conn, *id)? else {
                eprintln!("no track #{id}");
                continue;
            };
            let outcome = online::tag_track(&conn, &settings, &web, *id, fresh)?;
            if !outcome.matched.is_empty() {
                matched += 1;
            }
            let w = &outcome.written;
            if !w.fields.is_empty() || w.cover {
                written += 1;
            }
            let mut what: Vec<String> = w.fields.iter().map(|f| f.label().to_lowercase()).collect();
            if w.cover {
                what.push("cover".into());
            }
            println!(
                "#{id} {} - {}: {}{}{}",
                t.artist,
                t.title,
                if outcome.matched.is_empty() {
                    "not found".into()
                } else {
                    outcome.matched.join(", ")
                },
                if what.is_empty() {
                    String::new()
                } else {
                    format!("; wrote {}", what.join(", "))
                },
                if w.kept.is_empty() {
                    String::new()
                } else {
                    format!(
                        "; kept the file's {}",
                        w.kept
                            .iter()
                            .map(|f| f.label().to_lowercase())
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                },
            );
            for e in outcome.errors {
                println!("    {e}");
            }
        }
        println!(
            "Online: {matched} of {} tracks found, {written} files changed.",
            ids.len()
        );
    }
    if clean {
        let mut proposals = clean::library_proposals(&conn, s)?;
        if !only.is_empty() {
            proposals.retain(|p| p.track_id.is_some_and(|id| only.contains(&id)));
        }
        for p in &proposals {
            println!("#{}", p.track_id.unwrap_or_default());
            if p.names.artist != p.old_artist {
                println!("    artist: {:?} -> {:?}", p.old_artist, p.names.artist);
            }
            if p.names.full_title() != p.old_title {
                println!("    title:  {:?} -> {:?}", p.old_title, p.names.full_title());
            }
            if let Some(name) = &p.new_name {
                println!(
                    "    file:   {} -> {name}",
                    p.path.file_name().unwrap_or_default().to_string_lossy()
                );
            }
            if apply {
                clean::apply(&conn, s, p)?;
            }
        }
        match (proposals.len(), apply) {
            (0, _) => println!("Names: nothing to tidy."),
            (n, true) => {
                if s.library.write_playlists {
                    playlists::write_all(&conn, &s.library_dir)?;
                }
                println!("Names: {n} files tidied.")
            }
            (n, false) => println!("Names: {n} files would change; run again with --apply to change them."),
        }
    }
    Ok(0)
}

/// How often our BPM and key agree with the ones already in the files' tags.
fn compare_with_tags(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT l.path, l.tags, a.bpm, a.key FROM library_files l JOIN file_analysis a ON a.path = l.path
         WHERE a.version > 0",
    )?;
    type Row = (String, Option<String>, Option<f64>, Option<String>); // path, tags, bpm, key
    let rows: Vec<Row> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let (mut bpm_n, mut bpm_ok, mut bpm_octave) = (0, 0, 0);
    let (mut key_n, mut key_ok, mut key_near) = (0, 0, 0);
    let mut misses = Vec::new();
    for (path, tags, bpm, our_key) in rows {
        let tags: serde_json::Map<String, serde_json::Value> =
            tags.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        let tag = |name: &str| tags.get(name).and_then(|v| v.as_str()).map(str::to_string);
        let name = Path::new(&path)
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if let (Some(theirs), Some(ours)) = (tag("bpm").and_then(|b| b.trim().parse::<f64>().ok()), bpm)
            && theirs > 0.0
        {
            bpm_n += 1;
            if (theirs - ours).abs() <= 0.5 {
                bpm_ok += 1;
            } else if (theirs * 2.0 - ours).abs() <= 1.0 || (theirs / 2.0 - ours).abs() <= 0.5 {
                bpm_octave += 1;
            } else {
                misses.push(format!("{name}: BPM {ours:.2}, tag says {theirs}"));
            }
        }
        if let (Some(theirs), Some(ours)) = (
            tag("initialkey").or(tag("key")).and_then(|k| Key::parse(&k)),
            our_key.as_deref().and_then(Key::parse),
        ) {
            key_n += 1;
            let (a, b) = (theirs.camelot_number() as i32, ours.camelot_number() as i32);
            if theirs == ours {
                key_ok += 1;
            } else if (a == b) || (a - b).rem_euclid(12) == 1 || (b - a).rem_euclid(12) == 1 {
                key_near += 1; // relative major/minor or a fifth away: mixes, but not the same
                misses.push(format!(
                    "{name}: key {}, tag says {} (close)",
                    ours.camelot(),
                    theirs.camelot()
                ));
            } else {
                misses.push(format!("{name}: key {}, tag says {}", ours.camelot(), theirs.camelot()));
            }
        }
    }
    let pct = |a: i32, n: i32| if n == 0 { 0.0 } else { 100.0 * a as f64 / n as f64 };
    for m in &misses {
        println!("  {m}");
    }
    println!(
        "BPM: {bpm_ok}/{bpm_n} within 0.5 ({:.0}%), {bpm_octave} at half or double",
        pct(bpm_ok, bpm_n)
    );
    println!(
        "Key: {key_ok}/{key_n} the same ({:.0}%), {key_near} a neighbour on the Camelot wheel",
        pct(key_ok, key_n)
    );
    Ok(())
}

fn clock(secs: f64) -> String {
    format!("{}:{:02}", (secs / 60.0) as u64, secs as u64 % 60)
}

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
                    unz_core::pipeline::grade_file(&conn, s, path, &report)?;
                }
                if pictures {
                    quality::save_spectrogram(&audio, &quality::spectrogram_path(&data_dir, path))?;
                }
                if report.verdict != quality::Verdict::Ok {
                    bad += 1;
                } else if problems {
                    continue;
                }
                let grade = report.grade(s.quality.audible_khz);
                rows.push(vec![
                    report.verdict.as_str().into(),
                    grade.as_str().into(),
                    name,
                    report.note,
                ]);
            }
            Err(e) => rows.push(vec!["error".into(), String::new(), name, format!("{e:#}")]),
        }
    }
    table(&["verdict", "sounds", "file", "note"], rows);
    println!("{} checked, {bad} suspect or fake", files.len());
    Ok(0)
}

/// Prints rows in aligned columns; very long cells are cut.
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

fn sound_command(conn: &rusqlite::Connection, s: &Settings, cmd: SoundCommand) -> Result<i32> {
    use unz_core::sound::{self, model, tags};
    let name = |id: i64| -> String {
        store::track(conn, id)
            .ok()
            .flatten()
            .map(|t| format!("{} – {}", t.artist, t.full_title()))
            .unwrap_or_else(|| format!("track {id}"))
    };
    match cmd {
        SoundCommand::Hear { file } => {
            let models = model::shared(s)?;
            let started = std::time::Instant::now();
            let audio = unz_core::decode::decode_mono(&file, None)?;
            let heard = sound::hear(&models, &audio)?;
            let mut order: Vec<usize> = (0..heard.styles.len()).collect();
            order.sort_by(|&a, &b| heard.styles[b].total_cmp(&heard.styles[a]));
            for &i in order.iter().take(8) {
                println!("{:5.3}  {}", heard.styles[i], sound::STYLE_NAMES[i]);
            }
            for s in &heard.sounds {
                let at = s.at_s.unwrap_or_default() as u64;
                println!("{:5.3}  {} (at {}:{:02})", s.sure, s.name, at / 60, at % 60);
            }
            println!("({:.1} s)", started.elapsed().as_secs_f64());
        }
        SoundCommand::Run { limit } => {
            let mut done = 0;
            while limit.is_none_or(|l| done < l)
                && let Some(path) = sound::next_unheard(conn)?
            {
                let heard = sound::process(conn, s, &path)?;
                let what = heard
                    .map(|h| {
                        let styles: Vec<String> = h.styles.iter().take(3).map(|(n, v)| format!("{n} {v:.2}")).collect();
                        let sounds = h.sounds.iter().map(|s| s.name.clone());
                        styles.into_iter().chain(sounds).collect::<Vec<_>>().join(", ")
                    })
                    .unwrap_or_else(|| "couldn't hear it".into());
                println!("{}: {what}", path.file_name().unwrap_or_default().to_string_lossy());
                done += 1;
            }
            println!("{done} files heard.");
        }
        SoundCommand::Tags => {
            let all = tags::all(conn)?;
            if all.is_empty() {
                println!("No sound tags yet: unz sound tag NAME TRACK...");
            }
            for t in all {
                println!(
                    "{:20} {} examples, {} no, {} suggested",
                    t.name, t.examples, t.nos, t.suggested
                );
            }
        }
        SoundCommand::Train => {
            for t in tags::all(conn)? {
                let n = tags::train(conn, &t.name)?;
                println!("{:20} {} examples -> {n} suggested", t.name, t.examples);
            }
        }
        SoundCommand::Tag { tag, track_ids, no } => {
            for id in &track_ids {
                tags::answer(conn, *id, &tag, !no)?;
            }
            let info = tags::all(conn)?
                .into_iter()
                .find(|t| t.name == tag.trim())
                .unwrap_or_default();
            println!(
                "{}: {} examples, {} suggested{}",
                info.name,
                info.examples,
                info.suggested,
                if info.examples < tags::MIN_EXAMPLES {
                    format!(" (suggestions start at {} examples)", tags::MIN_EXAMPLES)
                } else {
                    String::new()
                }
            );
        }
        SoundCommand::Like { track_id, n } => {
            println!("Like {}:", name(track_id));
            for (id, similarity) in tags::more_like_this(conn, track_id, n)? {
                println!("{similarity:5.3}  {:>4}  {}", id, name(id));
            }
        }
    }
    Ok(0)
}

fn quality_command(conn: &rusqlite::Connection, cmd: QualityCommand) -> Result<i32> {
    match cmd {
        QualityCommand::List => {
            let ids: Vec<i64> = conn
                .prepare(
                    "SELECT id FROM tracks WHERE quality_grade = 'audible' OR quality_search IN ('upgrading', 'recheck')
                     ORDER BY artist, title",
                )?
                .query_map([], |r| r.get(0))?
                .collect::<rusqlite::Result<_>>()?;
            if ids.is_empty() {
                println!("Nothing: every checked file sounds as it should.");
            }
            for id in ids {
                let Some(t) = unz_core::store::track(conn, id)? else {
                    continue;
                };
                let what = match t.quality_search.as_deref() {
                    Some("upgrading") => "trying other files",
                    Some("recheck") => "searching again",
                    _ if t.quality_accepted => "low quality, accepted",
                    _ => "low quality",
                };
                println!("{id:5}  {what:22}  {} - {}", t.artist, t.full_title());
            }
            Ok(0)
        }
        QualityCommand::Retry { track_ids, all_flagged } => {
            let mut ids = track_ids;
            if all_flagged {
                ids.extend(actions::flagged_tracks(conn)?);
            }
            if ids.is_empty() {
                bail!("give track numbers, or --all-flagged");
            }
            let n = actions::look_for_better(conn, &ids)?;
            println!("{n} tracks will be searched again (the worker does it: `unz run` or the app).");
            Ok(0)
        }
        QualityCommand::Accept { track_ids, undo } => {
            for id in &track_ids {
                actions::accept_quality(conn, *id, !undo)?;
            }
            println!(
                "{} tracks {}.",
                track_ids.len(),
                if undo {
                    "kept off sticks again"
                } else {
                    "will go on sticks"
                }
            );
            Ok(0)
        }
    }
}
