//! Settings, lowest priority first: built-in defaults, `config.toml` (or
//! `$UNZ_CONFIG`), `.env` and `UNZ_*` environment variables, then values
//! changed in the app (stored in the `app_settings` table).
//!
//! Every layer is merged into one JSON tree, and serde turns the tree into the
//! typed [`Settings`] struct at the end. Same files and variable names as the
//! earlier Python version: `UNZ_SLSKD__API_KEY` sets `slskd.api_key`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use rusqlite::{Connection, OptionalExtension as _};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub db_path: PathBuf,
    /// Where downloaded tracks are filed; per-source subfolders below it.
    pub library_dir: PathBuf,
    pub slskd: SlskdSettings,
    pub soulseek: SoulseekSettings,
    pub search: SearchSettings,
    #[serde(rename = "match")] // `match` is a Rust keyword, so the field has another name
    pub matching: MatchSettings,
    pub download: DownloadSettings,
    pub worker: WorkerSettings,
    pub library: LibrarySettings,
    pub bandcamp: BandcampSettings,
    pub quality: QualitySettings,
    pub analysis: AnalysisSettings,
    pub tagging: TaggingSettings,
    pub sound: SoundSettings,
    pub updates: UpdateSettings,
    pub usb: UsbSettings,
    pub ui: UiSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            db_path: "data/unz.db".into(),
            library_dir: "data/library".into(),
            slskd: SlskdSettings::default(),
            soulseek: SoulseekSettings::default(),
            search: SearchSettings::default(),
            matching: MatchSettings::default(),
            download: DownloadSettings::default(),
            worker: WorkerSettings::default(),
            library: LibrarySettings::default(),
            bandcamp: BandcampSettings::default(),
            quality: QualitySettings::default(),
            analysis: AnalysisSettings::default(),
            tagging: TaggingSettings::default(),
            sound: SoundSettings::default(),
            updates: UpdateSettings::default(),
            usb: UsbSettings::default(),
            ui: UiSettings::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SlskdMode {
    /// Use the slskd at `url` if one runs (e.g. Docker), else run our own.
    Auto,
    /// Always run our own.
    Managed,
    /// Never run our own; it must already be running.
    External,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SlskdSettings {
    pub url: String,
    /// Generated on first start when unz runs slskd itself.
    pub api_key: String,
    pub downloads_dir: PathBuf,
    pub mode: SlskdMode,
    /// The managed slskd's state folder.
    pub app_dir: PathBuf,
    /// The slskd release the managed mode downloads.
    pub version: String,
    /// The Soulseek port peers connect to; avoid Windows-reserved 50000-50459.
    pub listen_port: u16,
    /// The managed slskd's own web UI password (user "slskd"); generated.
    pub web_password: String,
}

impl Default for SlskdSettings {
    fn default() -> Self {
        SlskdSettings {
            url: "http://localhost:5030".into(),
            api_key: String::new(),
            downloads_dir: "data/slskd/downloads".into(),
            mode: SlskdMode::Auto,
            app_dir: "data/slskd".into(),
            version: "0.26.2".into(),
            listen_port: 2234,
            web_password: String::new(),
        }
    }
}

/// The Soulseek account the managed slskd logs in with.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SoulseekSettings {
    pub username: String,
    pub password: String,
    /// The folders others can browse and download from. Empty: the library
    /// (`library_dir`), wherever it is. See `Settings::shared_dirs`.
    pub shared_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchSettings {
    pub timeout_s: u32,
    pub response_limit: u32,
    pub file_limit: u32,
    /// Minimum seconds between searches (be nice to the network).
    pub min_gap_s: f64,
    /// Maximum searches per day.
    pub daily_cap: u32,
}

impl Default for SearchSettings {
    fn default() -> Self {
        SearchSettings {
            timeout_s: 15,
            response_limit: 100,
            file_limit: 10_000,
            min_gap_s: 10.0,
            daily_cap: 300,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MatchSettings {
    /// Download without asking at or above this score (0-100).
    pub auto_threshold: f64,
    /// Between this and `auto_threshold`: wait for a pick in the app.
    pub review_threshold: f64,
    /// Lossless formats to accept, all ranked the same. Rekordbox can't play ape or wv.
    pub lossless_formats: Vec<String>,
    /// Fall back to MP3 320 when there is no lossless copy.
    pub accept_mp3_320: bool,
    /// Also allow VBR V0 MP3s (~245-290 kbps).
    pub accept_mp3_v0: bool,
    /// Acceptable files stored per track.
    pub keep_candidates: usize,
    /// Rejected files stored per track, shown on the review page.
    pub keep_near_misses: usize,
    /// Back-off between searches for tracks not found.
    pub retry_days: Vec<u32>,
}

impl Default for MatchSettings {
    fn default() -> Self {
        MatchSettings {
            auto_threshold: 85.0,
            review_threshold: 60.0,
            lossless_formats: ["flac", "aiff", "wav", "alac"].map(String::from).to_vec(),
            accept_mp3_320: true,
            accept_mp3_v0: false,
            keep_candidates: 25,
            keep_near_misses: 15,
            retry_days: vec![1, 3, 7, 14, 30],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DownloadSettings {
    /// Downloads transferring at once.
    pub max_active: usize,
    /// Downloads waiting in other people's upload queues, on top of those: a peer
    /// that queues us doesn't hold up the others.
    pub max_waiting: usize,
    /// Give up on a peer that keeps us queued this long.
    pub queue_timeout_min: u32,
    /// Give up on a transfer that stops moving.
    pub stall_timeout_min: u32,
}

impl Default for DownloadSettings {
    fn default() -> Self {
        DownloadSettings {
            max_active: 5,
            max_waiting: 10,
            queue_timeout_min: 60,
            stall_timeout_min: 15,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkerSettings {
    /// Re-read sources every N minutes.
    pub sync_interval_min: u32,
    /// How often the worker checks downloads and starts work.
    pub tick_s: f64,
    /// Stop re-reading sources ("Sync now" still works).
    pub sync_paused: bool,
    /// No new searches or downloads (running ones still finish).
    pub downloads_paused: bool,
    /// No new files are analysed, except those asked for (`analysis::ask`).
    pub analysis_paused: bool,
}

impl Default for WorkerSettings {
    fn default() -> Self {
        WorkerSettings {
            sync_interval_min: 360,
            tick_s: 10.0,
            sync_paused: false,
            downloads_paused: false,
            analysis_paused: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LibrarySettings {
    /// Folders with music you already have; tracks found there are not downloaded again.
    pub scan_dirs: Vec<PathBuf>,
    pub skip_existing: bool,
    /// One .m3u8 per source in `<library_dir>/_playlists`.
    pub write_playlists: bool,
    pub rescan_min: u32,
}

impl Default for LibrarySettings {
    fn default() -> Self {
        LibrarySettings {
            scan_dirs: Vec::new(),
            skip_existing: true,
            write_playlists: true,
            rescan_min: 60,
        }
    }
}

impl LibrarySettings {
    /// The library itself plus the extra folders.
    pub fn dirs(&self, library_dir: &Path) -> Vec<PathBuf> {
        std::iter::once(library_dir.to_path_buf())
            .chain(self.scan_dirs.iter().cloned())
            .collect()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BandcampSettings {
    /// Netscape cookies.txt exported from a browser where bandcamp.com opens normally.
    pub cookies_file: Option<PathBuf>,
    /// Or read the browser profile directly: "firefox" or "firefox:/path/to/profile".
    pub cookies_from_browser: Option<String>,
    /// The browser's User-Agent; the bot-challenge cookie may be tied to it.
    pub user_agent: Option<String>,
}

/// The spectrum check of downloaded files (see `quality.rs`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct QualitySettings {
    /// Check each download and library file by its spectrum.
    pub check_downloads: bool,
    /// When a file sounds worse than it should, keep it but download the other
    /// candidates until a better one comes (off: keep it, only marked).
    #[serde(alias = "reject_fakes")]
    pub look_for_better: bool,
    /// Sound that stops below this (kHz) can be heard: the file is "low quality",
    /// and stays off USB sticks unless you accept it.
    pub audible_khz: f64,
    /// Also look for real lossless when a FLAC/WAV turns out to be made from a good
    /// MP3 (it sounds fine, so it is never flagged).
    pub prefer_real_lossless: bool,
}

impl Default for QualitySettings {
    fn default() -> Self {
        QualitySettings {
            check_downloads: true,
            look_for_better: true,
            audible_khz: 19.0,
            prefer_real_lossless: true,
        }
    }
}

/// How keys are written: "8A", "Am" or "8m".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum KeyNotation {
    #[default]
    Camelot,
    Musical,
    OpenKey,
}

/// BPM, key, energy, waveforms and cue points (see `analysis/`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AnalysisSettings {
    /// Analyze new downloads and library files in the background.
    pub enabled: bool,
    /// The BPM range most of your music is in: a track at 70 counts as 140.
    pub bpm_min: f64,
    pub bpm_max: f64,
    pub key_notation: KeyNotation,
    /// Files analysed at once (each also gets the sound model); 0: half the
    /// processor's cores, at most 4.
    pub threads: usize,
}

impl AnalysisSettings {
    /// How many analysis threads to run.
    pub fn thread_count(&self) -> usize {
        match self.threads {
            0 => std::thread::available_parallelism()
                .map_or(2, |n| n.get() / 2)
                .clamp(1, 4),
            n => n,
        }
    }
}

impl Default for AnalysisSettings {
    fn default() -> Self {
        AnalysisSettings {
            enabled: true,
            bpm_min: 85.0,
            bpm_max: 175.0,
            key_notation: KeyNotation::Camelot,
            threads: 0,
        }
    }
}

/// What gets written into the files' tags (see `tagging/`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TaggingSettings {
    /// BPM, key and energy from the analysis.
    pub write_analysis: bool,
    /// Look tracks up on MusicBrainz (and Discogs with a token) for album, label, year, genre, cover.
    pub online: bool,
    /// Replace tags that already have a value; off: only fill empty ones.
    pub overwrite: bool,
    /// A personal Discogs token (discogs.com → Settings → Developers) for genres and styles.
    pub discogs_token: String,
    /// A file without a cover gets the picture of the video or upload it came from.
    pub embed_source_art: bool,
}

impl Default for TaggingSettings {
    fn default() -> Self {
        TaggingSettings {
            write_analysis: true,
            online: true,
            overwrite: false,
            discogs_token: String::new(),
            embed_source_art: true,
        }
    }
}

/// The Rekordbox USB export.
/// The sound model: styles, vocals and the user's own sound tags (see `sound`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SoundSettings {
    /// Let the model hear the library (downloads it first, about 18 MB).
    pub enabled: bool,
    /// The style it hears replaces the genre in downloaded files.
    pub write_genre: bool,
}

impl Default for SoundSettings {
    fn default() -> Self {
        SoundSettings {
            enabled: true,
            write_genre: true,
        }
    }
}

/// New versions from the GitHub releases (see `update`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateSettings {
    /// Look for a new version once a day. The Windows download installs it
    /// itself; builds from source say that it's out.
    pub check: bool,
}

impl Default for UpdateSettings {
    fn default() -> Self {
        UpdateSettings { check: true }
    }
}

/// Where the downloadable app keeps its settings and library database, whatever
/// folder it was started from (a shortcut, or an assistant starting `unz mcp`):
/// a Mac app in `~/Library/Application Support/unz-unz`, the Windows download in
/// its own folder (`data` next to the programs). `None` for a build from source,
/// which uses the folder it's started in.
pub fn app_home() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    if crate::update::app_bundle(&exe).is_some() {
        let home = std::env::var_os("HOME")?;
        return Some(PathBuf::from(home).join("Library/Application Support/unz-unz"));
    }
    if cfg!(windows) && option_env!("UNZ_RELEASE_BUILD").is_some() {
        return exe.parent().map(Path::to_path_buf);
    }
    None
}

/// How the app looks: kept across restarts.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    /// Track table column widths in pixels, by column.
    pub track_columns: std::collections::BTreeMap<String, f32>,
    /// Track table columns the user switched off, by key ("energy", "note", ...).
    pub hidden_columns: Vec<String>,
    /// The track table: "list" (one line per track) or "waveforms" (artwork and waveform).
    pub track_view: String,
    /// The player: "mini" (a bar) or "deck" (artwork, waveform with the beat grid, details).
    pub player_view: String,
    /// The player's volume, 0 to 1; not set: full.
    pub volume: Option<f32>,
    /// The version that ran last, to show what's new after an update.
    pub seen_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UsbSettings {
    /// The drive (or folder) last exported to.
    pub target: Option<PathBuf>,
    /// The old Device Library (export.pdb): CDJ-2000NXS2, CDJ-3000, XDJ...
    pub device_library: bool,
    /// The new OneLibrary (exportLibrary.db): CDJ-3000X, XDJ-AZ, OPUS-QUAD, OMNIS-DUO.
    pub one_library: bool,
    /// The sources (by number) whose tracks go on the stick, each as a playlist.
    /// With no playlists either: every downloaded track, and all lists.
    pub sources: Vec<i64>,
    /// The user's own playlists (by number) that go on the stick.
    pub playlists: Vec<i64>,
}

impl Default for UsbSettings {
    fn default() -> Self {
        UsbSettings {
            target: None,
            device_library: true,
            one_library: true,
            sources: Vec::new(),
            playlists: Vec::new(),
        }
    }
}

/// Dotted paths the app may change; they are stored in `app_settings`.
pub const EDITABLE: &[&str] = &[
    "library_dir",
    "library.scan_dirs",
    "library.skip_existing",
    "library.write_playlists",
    "match.lossless_formats",
    "match.accept_mp3_320",
    "match.accept_mp3_v0",
    "match.auto_threshold",
    "match.review_threshold",
    "bandcamp.cookies_from_browser",
    "worker.sync_paused",
    "worker.downloads_paused",
    "worker.analysis_paused",
    "soulseek.username",
    "soulseek.password",
    "soulseek.shared_dirs",
    "slskd.api_key",
    "slskd.web_password",
    "quality.check_downloads",
    "quality.look_for_better",
    "quality.prefer_real_lossless",
    "analysis.enabled",
    "analysis.bpm_min",
    "analysis.bpm_max",
    "analysis.key_notation",
    "tagging.write_analysis",
    "tagging.online",
    "tagging.overwrite",
    "tagging.embed_source_art",
    "tagging.discogs_token",
    "usb.target",
    "usb.device_library",
    "usb.one_library",
    "usb.sources",
    "usb.playlists",
    "ui.track_columns",
    "ui.track_view",
    "ui.hidden_columns",
    "ui.player_view",
    "ui.volume",
    "ui.seen_version",
    "sound.enabled",
    "sound.write_genre",
    "updates.check",
];

/// Variables of a Docker slskd setup that mean the same as one of our settings.
const DOCKER_NAMES: &[(&str, &str)] = &[
    ("SLSKD_SLSK_USERNAME", "soulseek.username"),
    ("SLSKD_SLSK_PASSWORD", "soulseek.password"),
    ("SLSKD_SLSK_LISTEN_PORT", "slskd.listen_port"),
];

impl Settings {
    /// The folders shared on Soulseek: `soulseek.shared_dirs`, or the library.
    pub fn shared_dirs(&self) -> Vec<PathBuf> {
        if self.soulseek.shared_dirs.is_empty() {
            vec![crate::library::expand_home(&self.library_dir.to_string_lossy())]
        } else {
            self.soulseek.shared_dirs.clone()
        }
    }

    /// The folder with the database; caches (spectrograms...) go below it.
    pub fn data_dir(&self) -> PathBuf {
        self.db_path.parent().unwrap_or(Path::new(".")).to_path_buf()
    }

    /// Defaults, then `config.toml`, then `.env` and the environment.
    ///
    /// The files are looked for in the current folder, where the launchers and the
    /// Windows download start the program. A Mac app started from Finder starts in
    /// "/", so a program inside an `.app` moves to its own folder first (see
    /// `app_home`).
    pub fn load() -> Result<Settings> {
        if let Some(home) = app_home() {
            std::fs::create_dir_all(&home).with_context(|| format!("creating {}", home.display()))?;
            std::env::set_current_dir(&home).with_context(|| format!("opening {}", home.display()))?;
        }
        let config = std::env::var_os("UNZ_CONFIG")
            .map(PathBuf::from)
            .unwrap_or_else(|| "config.toml".into());
        let _ = dotenvy::dotenv(); // a missing .env is fine
        Settings::load_from(&config, std::env::vars())
    }

    /// The layers below the database, from a given config file and environment.
    pub fn load_from(config: &Path, env: impl IntoIterator<Item = (String, String)>) -> Result<Settings> {
        let mut tree = serde_json::to_value(Settings::default())?;
        if config.is_file() {
            let text = std::fs::read_to_string(config).with_context(|| format!("reading {}", config.display()))?;
            let file: toml::Table = toml::from_str(&text).with_context(|| format!("parsing {}", config.display()))?;
            merge(&mut tree, serde_json::to_value(file)?);
        }
        let env: Vec<(String, String)> = env.into_iter().collect();
        // the names Docker's slskd reads from the same .env; UNZ_* ones win
        for (name, value) in &env {
            if let Some((_, path)) = DOCKER_NAMES.iter().find(|(docker, _)| docker == name)
                && !value.is_empty()
            {
                let value = typed_like(lookup(&tree, path), value.clone());
                set_path(&mut tree, path, value);
            }
        }
        for (name, value) in env {
            let Some(path) = name.strip_prefix("UNZ_") else {
                continue;
            };
            let path = path.to_lowercase().replace("__", ".");
            if path == "config" {
                continue;
            }
            let value = typed_like(lookup(&tree, &path), value);
            set_path(&mut tree, &path, value);
        }
        serde_json::from_value(tree).context("invalid settings")
    }

    /// These settings with the values changed in the app on top.
    pub fn with_overrides(&self, conn: &Connection) -> Result<Settings> {
        let mut tree = serde_json::to_value(self)?;
        let mut stmt = conn.prepare("SELECT key, value FROM app_settings")?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
        for row in rows {
            let (key, value) = row?;
            if EDITABLE.contains(&key.as_str()) {
                set_path(&mut tree, &key, serde_json::from_str(&value)?);
            }
        }
        serde_json::from_value(tree).context("invalid settings in the database")
    }
}

/// Stores a value changed in the app, e.g. `save(conn, "worker.sync_paused", true.into())`.
pub fn save(conn: &Connection, key: &str, value: Value) -> Result<()> {
    if !EDITABLE.contains(&key) {
        bail!("{key} can't be changed from the app");
    }
    conn.execute(
        "INSERT INTO app_settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        (key, value.to_string()),
    )?;
    Ok(())
}

/// The stored value of one setting, if it was changed in the app.
pub fn stored(conn: &Connection, key: &str) -> Result<Option<Value>> {
    let text: Option<String> = conn
        .query_row("SELECT value FROM app_settings WHERE key = ?1", [key], |row| row.get(0))
        .optional()?;
    Ok(text.map(|t| serde_json::from_str(&t)).transpose()?)
}

/// Copies `layer` into `base`, recursing into objects so unrelated keys survive.
fn merge(base: &mut Value, layer: Value) {
    match (base, layer) {
        (Value::Object(base), Value::Object(layer)) => {
            for (key, value) in layer {
                merge(base.entry(key).or_insert(Value::Null), value);
            }
        }
        (base, layer) => *base = layer,
    }
}

fn lookup<'a>(tree: &'a Value, path: &str) -> Option<&'a Value> {
    path.split('.').try_fold(tree, |node, key| node.get(key))
}

fn set_path(tree: &mut Value, path: &str, value: Value) {
    let mut node = tree;
    for key in path.split('.') {
        if !node.is_object() {
            *node = Value::Object(Default::default());
        }
        node = node.as_object_mut().unwrap().entry(key).or_insert(Value::Null);
    }
    *node = value;
}

/// An environment variable is always text; read it as JSON where the setting
/// is a number, a switch or a list, and keep it as text where it is text.
fn typed_like(current: Option<&Value>, text: String) -> Value {
    match current {
        Some(Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_)) => {
            serde_json::from_str(&text).unwrap_or(Value::String(text))
        }
        _ => Value::String(text),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn defaults_match_the_python_version() {
        let s = Settings::load_from(Path::new("no-such-file.toml"), env(&[])).unwrap();
        assert_eq!(s.db_path, PathBuf::from("data/unz.db"));
        assert_eq!(s.matching.lossless_formats, ["flac", "aiff", "wav", "alac"]);
        assert_eq!(s.slskd.listen_port, 2234);
        assert_eq!(s.slskd.mode, SlskdMode::Auto);
    }

    #[test]
    fn file_then_environment() {
        let dir = std::env::temp_dir().join(format!("unz-config-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("config.toml");
        std::fs::write(
            &file,
            "library_dir = \"/music\"\n[match]\naccept_mp3_v0 = true\n[slskd]\nurl = \"http://x:1\"\n",
        )
        .unwrap();
        let s = Settings::load_from(
            &file,
            env(&[
                ("UNZ_SLSKD__URL", "http://y:2"),
                ("UNZ_SLSKD__API_KEY", "12345"),
                ("UNZ_WORKER__TICK_S", "3"),
                ("SLSKD_SLSK_USERNAME", "docker-name"),
                ("SLSKD_SLSK_LISTEN_PORT", "50300"),
                ("UNZ_SOULSEEK__USERNAME", "unz-name"),
                ("SLSKD_SLSK_PASSWORD", "pw"),
                ("HOME", "/h"),
            ]),
        )
        .unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(s.library_dir, PathBuf::from("/music"));
        assert!(s.matching.accept_mp3_v0);
        assert_eq!(s.slskd.url, "http://y:2");
        assert_eq!(s.slskd.api_key, "12345"); // stays text even though it looks like a number
        assert_eq!(s.worker.tick_s, 3.0);
        assert_eq!(s.search.timeout_s, 15); // untouched defaults survive the merge
        // Docker's names fill in, but UNZ_* ones win
        assert_eq!(
            (s.soulseek.username.as_str(), s.soulseek.password.as_str()),
            ("unz-name", "pw")
        );
        assert_eq!(s.slskd.listen_port, 50300);
    }

    #[test]
    fn app_values_override_and_only_editable_keys_save() {
        let conn = crate::db::Database::memory().unwrap();
        save(&conn, "worker.sync_paused", true.into()).unwrap();
        save(&conn, "match.lossless_formats", serde_json::json!(["flac"])).unwrap();
        assert!(save(&conn, "db_path", "x".into()).is_err());
        let s = Settings::default().with_overrides(&conn).unwrap();
        assert!(s.worker.sync_paused);
        assert_eq!(s.matching.lossless_formats, ["flac"]);
        assert_eq!(stored(&conn, "worker.sync_paused").unwrap(), Some(Value::Bool(true)));
    }
}
