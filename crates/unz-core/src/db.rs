//! Opening the SQLite database, and its schema.
//!
//! The tables are exactly the ones the earlier Python version (SQLAlchemy)
//! created, so an existing `data/unz.db` opens unchanged. The app and the `unz`
//! command can use it at the same time (WAL mode lets one write while others read).

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result};
use chrono::{NaiveDateTime, Utc};
use rusqlite::Connection;

/// Where the database lives. Cheap to clone; every thread opens its own
/// [`Connection`], because a connection may only be used by one thread at a time.
#[derive(Debug, Clone)]
pub struct Database {
    path: PathBuf,
}

impl Database {
    /// Creates the file and the tables if they don't exist yet.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self> {
        let db = Database { path: path.into() };
        if let Some(dir) = db.path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let conn = db.connect()?;
        conn.execute_batch(SCHEMA).context("creating tables")?;
        add_missing_columns(&conn)?;
        Ok(db)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A new connection with the same settings the Python version uses.
    pub fn connect(&self) -> Result<Connection> {
        let conn = Connection::open(&self.path).with_context(|| format!("opening {}", self.path.display()))?;
        conn.busy_timeout(Duration::from_secs(15))?; // several threads write: wait, don't fail
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        Ok(conn)
    }

    /// An in-memory database for tests.
    #[cfg(test)]
    pub fn memory() -> Result<Connection> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        add_missing_columns(&conn)?;
        Ok(conn)
    }
}

/// The current time, as stored: UTC without a time zone (SQLite has none).
pub fn now() -> NaiveDateTime {
    Utc::now().naive_utc()
}

/// Timestamps are text like `2026-12-02 21:19:24.057573`, as SQLAlchemy writes them.
pub fn format_time(t: NaiveDateTime) -> String {
    t.format("%Y-%m-%d %H:%M:%S%.6f").to_string()
}

pub fn parse_time(text: &str) -> Option<NaiveDateTime> {
    NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S%.f").ok()
}

/// Columns added after the first release: (table, column, type and default).
/// Old database files get them through `ALTER TABLE`, as in the Python version.
const ADDED_COLUMNS: &[(&str, &str, &str)] = &[
    ("sources", "folder", "VARCHAR"),
    ("tracks", "force_download", "BOOLEAN DEFAULT 0"),
    ("tracks", "file_format", "VARCHAR"),
    ("tracks", "file_bitrate", "INTEGER"),
    ("tracks", "file_bit_depth", "INTEGER"),
    ("tracks", "file_sample_rate", "INTEGER"),
    ("tracks", "file_size", "INTEGER"),
    ("tracks", "file_duration_s", "FLOAT"),
    ("tracks", "file_tags", "TEXT"),
    ("tracks", "soulseek_user", "VARCHAR"),
    ("tracks", "soulseek_path", "VARCHAR"),
    ("tracks", "imported_at", "DATETIME"),
    ("source_items", "position", "INTEGER"),
    ("source_items", "meta", "TEXT"),
    // how the file sounds ("good", "transparent", "audible"), the hunt for a better
    // one ("upgrading", "recheck", "exhausted"), and "put it on sticks anyway"
    ("tracks", "quality_grade", "VARCHAR"),
    ("tracks", "quality_search", "VARCHAR"),
    ("tracks", "quality_accepted", "BOOLEAN DEFAULT 0"),
    ("downloads", "purpose", "VARCHAR"),
    ("file_analysis", "steep", "BOOLEAN"),
    // when the track's picture was made (see `artwork`)
    ("tracks", "art_at", "VARCHAR"),
    // when to ask again, if the picture's site couldn't be reached
    ("tracks", "art_retry_at", "VARCHAR"),
    // what the sound model heard (see `sound`)
    ("file_analysis", "sound_version", "INTEGER"),
    ("file_analysis", "styles", "TEXT"),
    ("file_analysis", "voice", "FLOAT"),
    ("file_analysis", "embedding", "BLOB"),
    // of a beat grid that isn't straight: the time of every bar (see `analysis::grid`)
    ("file_analysis", "grid_bends", "TEXT"),
    // acid, vocals, a hoover... and where (see `sound::ears`)
    ("file_analysis", "sounds", "TEXT"),
    // drum hits per second, for the energy
    ("file_analysis", "hits", "FLOAT"),
];

fn add_missing_columns(conn: &Connection) -> Result<()> {
    for (table, column, decl) in ADDED_COLUMNS {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
        let have = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !have.iter().any(|c| c == column) {
            conn.execute_batch(&format!("ALTER TABLE \"{table}\" ADD COLUMN \"{column}\" {decl}"))?;
            log::info!("db: added column {table}.{column}");
            if *column == "art_retry_at" {
                // before, a picture missed while offline was never asked for again: look
                // once more at all that have a link (those that have a picture are skipped)
                conn.execute(
                    "UPDATE tracks SET art_retry_at = art_at WHERE coalesce(artwork_url, '') != ''",
                    [],
                )?;
            }
        }
    }
    Ok(())
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS sources (
    id INTEGER NOT NULL,
    kind VARCHAR(17) NOT NULL,
    url VARCHAR NOT NULL,
    name VARCHAR,
    enabled BOOLEAN NOT NULL,
    last_synced_at DATETIME,
    created_at DATETIME NOT NULL,
    "folder" VARCHAR,
    PRIMARY KEY (id),
    UNIQUE (url)
);
CREATE TABLE IF NOT EXISTS tracks (
    id INTEGER NOT NULL,
    "key" VARCHAR NOT NULL,
    artist VARCHAR NOT NULL,
    title VARCHAR NOT NULL,
    mix VARCHAR,
    duration_s FLOAT,
    artwork_url VARCHAR,
    kind VARCHAR NOT NULL,
    status VARCHAR(12) NOT NULL,
    search_override VARCHAR,
    local_path VARCHAR,
    error TEXT,
    attempts INTEGER NOT NULL,
    next_attempt_at DATETIME,
    created_at DATETIME NOT NULL,
    updated_at DATETIME NOT NULL,
    "force_download" BOOLEAN DEFAULT 0,
    "file_format" VARCHAR,
    "file_bitrate" INTEGER,
    "file_bit_depth" INTEGER,
    "file_sample_rate" INTEGER,
    "file_size" INTEGER,
    "file_duration_s" FLOAT,
    "file_tags" TEXT,
    "soulseek_user" VARCHAR,
    "soulseek_path" VARCHAR,
    "imported_at" DATETIME,
    PRIMARY KEY (id)
);
CREATE UNIQUE INDEX IF NOT EXISTS ix_tracks_key ON tracks ("key");
CREATE INDEX IF NOT EXISTS ix_tracks_status ON tracks (status);
CREATE TABLE IF NOT EXISTS source_items (
    id INTEGER NOT NULL,
    source_id INTEGER NOT NULL,
    track_id INTEGER NOT NULL,
    external_id VARCHAR NOT NULL,
    source_url VARCHAR,
    raw_title VARCHAR,
    added_at DATETIME NOT NULL,
    removed_at DATETIME,
    "position" INTEGER,
    "meta" TEXT,
    PRIMARY KEY (id),
    UNIQUE (source_id, external_id),
    FOREIGN KEY(source_id) REFERENCES sources (id) ON DELETE CASCADE,
    FOREIGN KEY(track_id) REFERENCES tracks (id)
);
CREATE TABLE IF NOT EXISTS candidates (
    id INTEGER NOT NULL,
    track_id INTEGER NOT NULL,
    "query" VARCHAR NOT NULL,
    username VARCHAR NOT NULL,
    filename VARCHAR NOT NULL,
    size INTEGER NOT NULL,
    ext VARCHAR,
    bitrate INTEGER,
    bit_depth INTEGER,
    sample_rate INTEGER,
    length_s FLOAT,
    peer_free_slot BOOLEAN,
    peer_queue INTEGER,
    peer_speed INTEGER,
    score FLOAT NOT NULL,
    score_detail TEXT,
    reject_reason VARCHAR,
    failed BOOLEAN NOT NULL,
    fail_reason VARCHAR,
    created_at DATETIME NOT NULL,
    PRIMARY KEY (id),
    UNIQUE (track_id, username, filename),
    FOREIGN KEY(track_id) REFERENCES tracks (id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS ix_candidates_track_id ON candidates (track_id);
CREATE TABLE IF NOT EXISTS search_log (
    id INTEGER NOT NULL,
    track_id INTEGER,
    "query" VARCHAR NOT NULL,
    responses INTEGER NOT NULL,
    files INTEGER NOT NULL,
    created_at DATETIME NOT NULL,
    PRIMARY KEY (id),
    FOREIGN KEY(track_id) REFERENCES tracks (id) ON DELETE SET NULL
);
CREATE INDEX IF NOT EXISTS ix_search_log_created_at ON search_log (created_at);
CREATE TABLE IF NOT EXISTS downloads (
    id INTEGER NOT NULL,
    track_id INTEGER NOT NULL,
    candidate_id INTEGER NOT NULL,
    slskd_transfer_id VARCHAR,
    state VARCHAR(11) NOT NULL,
    slskd_state VARCHAR,
    progress FLOAT NOT NULL,
    last_progress_at DATETIME,
    error VARCHAR,
    started_at DATETIME NOT NULL,
    finished_at DATETIME,
    PRIMARY KEY (id),
    FOREIGN KEY(track_id) REFERENCES tracks (id) ON DELETE CASCADE,
    FOREIGN KEY(candidate_id) REFERENCES candidates (id) ON DELETE CASCADE
);
CREATE INDEX IF NOT EXISTS ix_downloads_track_id ON downloads (track_id);
CREATE TABLE IF NOT EXISTS library_files (
    id INTEGER NOT NULL,
    path VARCHAR NOT NULL,
    "key" VARCHAR NOT NULL,
    artist VARCHAR,
    title VARCHAR,
    mix VARCHAR,
    ext VARCHAR,
    duration_s FLOAT,
    bitrate INTEGER,
    bit_depth INTEGER,
    sample_rate INTEGER,
    size INTEGER NOT NULL,
    mtime FLOAT NOT NULL,
    tags TEXT,
    scanned_at DATETIME NOT NULL,
    PRIMARY KEY (id),
    UNIQUE (path)
);
CREATE INDEX IF NOT EXISTS ix_library_files_key ON library_files ("key");
CREATE TABLE IF NOT EXISTS file_analysis (
    path VARCHAR NOT NULL,
    size INTEGER NOT NULL,
    mtime FLOAT NOT NULL,
    version INTEGER NOT NULL,
    analyzed_at DATETIME NOT NULL,
    error TEXT,
    duration_s FLOAT,
    cutoff_hz FLOAT,
    quality VARCHAR,
    quality_note TEXT,
    bpm FLOAT,
    grid_offset_s FLOAT,
    "key" VARCHAR,
    energy INTEGER,
    loudness FLOAT,
    waveform BLOB,
    cues TEXT,
    PRIMARY KEY (path)
);
CREATE TABLE IF NOT EXISTS track_meta (
    track_id INTEGER NOT NULL,
    field VARCHAR NOT NULL,
    value TEXT NOT NULL,
    origin VARCHAR NOT NULL,
    status VARCHAR NOT NULL,
    updated_at DATETIME NOT NULL,
    PRIMARY KEY (track_id, field, origin),
    FOREIGN KEY(track_id) REFERENCES tracks (id)
);
CREATE TABLE IF NOT EXISTS lookup_cache (
    track_id INTEGER NOT NULL,
    service VARCHAR NOT NULL,
    fetched_at DATETIME NOT NULL,
    result TEXT,
    PRIMARY KEY (track_id, service)
);
CREATE TABLE IF NOT EXISTS sound_tags (
    name VARCHAR NOT NULL,
    created_at DATETIME NOT NULL,
    weights BLOB,
    threshold FLOAT,
    trained_at DATETIME,
    PRIMARY KEY (name)
);
CREATE TABLE IF NOT EXISTS track_sound_tags (
    track_id INTEGER NOT NULL,
    tag VARCHAR NOT NULL,
    origin VARCHAR NOT NULL,
    score FLOAT,
    updated_at DATETIME NOT NULL,
    PRIMARY KEY (track_id, tag)
);
CREATE INDEX IF NOT EXISTS ix_track_sound_tags_tag ON track_sound_tags (tag);
CREATE INDEX IF NOT EXISTS ix_tracks_local_path ON tracks (local_path);
CREATE TABLE IF NOT EXISTS analysis_queue (
    id INTEGER NOT NULL,
    path VARCHAR NOT NULL,
    PRIMARY KEY (id),
    UNIQUE (path)
);
CREATE TABLE IF NOT EXISTS playlists (
    id INTEGER NOT NULL,
    name VARCHAR NOT NULL,
    created_at DATETIME NOT NULL,
    PRIMARY KEY (id)
);
CREATE TABLE IF NOT EXISTS playlist_tracks (
    playlist_id INTEGER NOT NULL,
    track_id INTEGER NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (playlist_id, track_id),
    FOREIGN KEY(playlist_id) REFERENCES playlists (id) ON DELETE CASCADE,
    FOREIGN KEY(track_id) REFERENCES tracks (id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS app_settings (
    "key" VARCHAR NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY ("key")
);
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_round_trip_in_sqlalchemy_format() {
        let t = parse_time("2026-12-02 21:19:24.057573").unwrap();
        assert_eq!(format_time(t), "2026-12-02 21:19:24.057573");
        assert!(parse_time("2026-12-02 21:19:24").is_some());
    }

    #[test]
    fn old_files_get_new_columns() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("unz-db-test-{}", std::process::id()));
        let path = dir.join("old.db");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        // a database from before `folder` existed
        Connection::open(&path)?.execute_batch(
            "CREATE TABLE sources (id INTEGER NOT NULL, kind VARCHAR(17) NOT NULL, url VARCHAR NOT NULL,
             name VARCHAR, enabled BOOLEAN NOT NULL, last_synced_at DATETIME, created_at DATETIME NOT NULL,
             PRIMARY KEY (id), UNIQUE (url));",
        )?;
        // and one from before pictures were asked for again
        let before = dir.join("before.db");
        let conn = Database::open(&before)?.connect()?;
        let id = crate::testutil::rows::track(&conn, "Kesta", "Lowfield", None, None);
        conn.execute("UPDATE tracks SET artwork_url = 'https://x', art_at = '2026-01-01'", [])?;
        conn.execute_batch("ALTER TABLE tracks DROP COLUMN art_retry_at")?;
        assert_eq!(
            crate::artwork::next_without_art(&Database::open(&before)?.connect()?)?,
            Some(id)
        );
        let db = Database::open(&path)?;
        let conn = db.connect()?;
        conn.execute(
            "INSERT INTO sources (kind, url, enabled, created_at, folder) VALUES ('youtube', 'u', 1, 'x', 'f')",
            [],
        )?;
        let _ = std::fs::remove_dir_all(&dir); // Windows: not while the file is open
        Ok(())
    }
}
