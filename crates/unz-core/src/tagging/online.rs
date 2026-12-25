//! Album, label, year, genre, ISRC, catalog number and cover art from the
//! internet, and from what the source (Bandcamp) already told us.
//!
//! - **MusicBrainz**: the open music database. We search for the recording by
//!   artist and title, accept it only if the names match closely and the length
//!   is within a few seconds of the file (a DJ's extended mix is not the radio
//!   edit), then read the best release of it: an official single/EP/album by
//!   the artist, before compilations and DJ mixes. Its rules: at most one request
//!   a second, and a User-Agent naming the program (`unz-unz/<version>`, nothing
//!   about you).
//! - **Cover Art Archive**: the covers that go with MusicBrainz releases.
//! - **Discogs**, only with your own token (Settings): better genres and styles
//!   for electronic music than MusicBrainz has.
//! - **Bandcamp**: label, album and release year from the wishlist entry.
//!
//! Answers are cached per track for 30 days (`lookup_cache`), misses included.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use chrono::TimeDelta;
use regex::Regex;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Changes, Field, Written};
use crate::config::Settings;
use crate::db::{format_time, now};
use crate::fuzz::token_set_ratio;
use crate::normalize::{FEAT_RE, fold};

pub const CACHE_DAYS: i64 = 30;
/// A failed lookup (network, server busy) is tried again after this long.
const RETRY_DAYS: i64 = 1;
pub const USER_AGENT: &str = concat!("unz-unz/", env!("CARGO_PKG_VERSION"));

/// What one place knows about a track.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Meta {
    pub album: Option<String>,
    pub album_artist: Option<String>,
    pub label: Option<String>,
    pub catalog_number: Option<String>,
    pub year: Option<String>,
    pub genre: Option<String>,
    pub isrc: Option<String>,
    pub cover_url: Option<String>,
    /// A link to the release on the site.
    pub link: Option<String>,
}

impl Meta {
    pub fn fields(&self) -> Vec<(Field, String)> {
        [
            (Field::Album, &self.album),
            (Field::AlbumArtist, &self.album_artist),
            (Field::Label, &self.label),
            (Field::CatalogNumber, &self.catalog_number),
            (Field::Year, &self.year),
            (Field::Genre, &self.genre),
            (Field::Isrc, &self.isrc),
        ]
        .into_iter()
        .filter_map(|(f, v)| Some((f, v.clone()?.trim().to_string())).filter(|(_, v)| !v.is_empty()))
        .collect()
    }
}

/// The track we look for.
#[derive(Debug, Clone)]
pub struct Want {
    pub artist: String,
    pub title: String,
    pub mix: Option<String>,
    pub duration_s: Option<f64>,
}

impl Want {
    fn full_title(&self) -> String {
        match &self.mix {
            Some(mix) => format!("{} ({mix})", self.title),
            None => self.title.clone(),
        }
    }
    /// The main artist, without featured ones.
    fn main_artist(&self) -> String {
        FEAT_RE.replace_all(&self.artist, "").trim().to_string()
    }
}

// ---------------------------------------------------------------- the web

/// Fetching URLs; tests answer from fixtures instead.
pub trait Web {
    /// The body, or `None` for "not found".
    fn get(&self, url: &str) -> Result<Option<Vec<u8>>>;
}

pub struct UreqWeb {
    agent: ureq::Agent,
}

impl Default for UreqWeb {
    fn default() -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        UreqWeb { agent }
    }
}

/// MusicBrainz allows one request a second (from everyone running this program
/// on one machine, so it's process-wide).
static MUSICBRAINZ_GATE: Mutex<Option<Instant>> = Mutex::new(None);

impl Web for UreqWeb {
    fn get(&self, url: &str) -> Result<Option<Vec<u8>>> {
        for attempt in 0..5 {
            if url.starts_with("https://musicbrainz.org/") {
                let mut last = MUSICBRAINZ_GATE.lock().unwrap();
                let gap = Duration::from_millis(1100);
                if let Some(at) = *last
                    && at.elapsed() < gap
                {
                    std::thread::sleep(gap - at.elapsed());
                }
                *last = Some(Instant::now());
            }
            let mut response = self.agent.get(url).header("User-Agent", USER_AGENT).call()?;
            let status = response.status().as_u16();
            match status {
                404 => return Ok(None),
                // busy: MusicBrainz says so with 503, Discogs with 429
                503 | 429 if attempt < 4 => {
                    std::thread::sleep(Duration::from_secs(2 << attempt));
                    continue;
                }
                s if s >= 400 => bail!("{} answered {s}", host(url)),
                _ => {}
            }
            return Ok(Some(response.body_mut().with_config().limit(20 << 20).read_to_vec()?));
        }
        bail!("{} is busy", host(url))
    }
}

fn host(url: &str) -> &str {
    url.split('/').nth(2).unwrap_or(url)
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn get_json(web: &dyn Web, url: &str) -> Result<Option<Value>> {
    match web.get(url)? {
        Some(body) => Ok(Some(serde_json::from_slice(&body)?)),
        None => Ok(None),
    }
}

fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key)?
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn credit(v: &Value) -> String {
    v.get("artist-credit")
        .and_then(Value::as_array)
        .map(|parts| {
            parts
                .iter()
                .map(|p| {
                    format!(
                        "{}{}",
                        text(p, "name").unwrap_or_default(),
                        p["joinphrase"].as_str().unwrap_or("")
                    )
                })
                .collect::<String>()
        })
        .unwrap_or_default()
}

fn year_of(date: &str) -> Option<String> {
    static YEAR: std::sync::LazyLock<Regex> = std::sync::LazyLock::new(|| Regex::new(r"\b(19|20)\d{2}\b").unwrap());
    YEAR.find(date).map(|m| m.as_str().to_string())
}

/// "french house" → "French House".
fn title_case(text: &str) -> String {
    text.split(' ')
        .map(|w| {
            let mut c = w.chars();
            c.next()
                .map(|f| f.to_uppercase().chain(c).collect())
                .unwrap_or_default()
        })
        .collect::<Vec<String>>()
        .join(" ")
}

// ---------------------------------------------------------------- MusicBrainz

/// Lucene needs quotes and backslashes escaped inside a phrase.
fn phrase(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The recording that is this track, and the release to take details from.
#[derive(Debug, Clone, PartialEq)]
pub struct Pick {
    pub recording: String,
    pub release: String,
    pub isrc: Option<String>,
}

/// How good a release is to take album, label and cover from.
fn release_rank(release: &Value) -> (i32, String) {
    let mut rank = 0;
    if release["status"].as_str() == Some("Official") {
        rank += 4;
    }
    let group = &release["release-group"];
    let secondary: Vec<&str> = group["secondary-types"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if secondary.is_empty() {
        rank += 3; // not a compilation, DJ mix, live or remix album
    }
    if matches!(group["primary-type"].as_str(), Some("Single" | "EP" | "Album")) {
        rank += 1;
    }
    if fold(&credit(release)) == "various artists" {
        rank -= 2;
    }
    // earlier is better: the original release, not a reissue
    let date = text(release, "date").unwrap_or_else(|| "9999".into());
    (rank, date)
}

/// Chooses from a recording search: the names must match, the length must be
/// within 4 s when both are known, then the best release wins.
pub fn pick_recording(search: &Value, want: &Want) -> Option<Pick> {
    let want_title = fold(&want.full_title());
    let want_artist = fold(&want.main_artist());
    // (length matches, release rank, earlier date)
    type Rank = (bool, i32, std::cmp::Reverse<String>);
    let mut best: Option<(Rank, Pick)> = None;
    for rec in search["recordings"].as_array()? {
        if rec["score"].as_i64().unwrap_or(0) < 70 {
            continue;
        }
        let title = fold(&text(rec, "title").unwrap_or_default());
        let artist = fold(&credit(rec));
        // the mix must match too: "Lowfield" is not "Lowfield (Fen Moss Remix)"
        if token_set_ratio(&title, &want_title) < 90.0
            || token_set_ratio(&want_title, &title) < 90.0
            || title
                .split_whitespace()
                .count()
                .abs_diff(want_title.split_whitespace().count())
                > 1
            || token_set_ratio(&artist, &want_artist) < 85.0
        {
            continue;
        }
        let length = rec["length"].as_f64().map(|ms| ms / 1000.0);
        let length_known = match (length, want.duration_s) {
            (Some(l), Some(d)) if (l - d).abs() > 4.0 => continue,
            (Some(_), Some(_)) => true,
            _ => false,
        };
        let Some(release) = rec["releases"].as_array().and_then(|rs| {
            rs.iter().max_by_key(|r| {
                let (rank, date) = release_rank(r);
                (rank, std::cmp::Reverse(date))
            })
        }) else {
            continue;
        };
        let (rank, date) = release_rank(release);
        let key = (length_known, rank, std::cmp::Reverse(date));
        let pick = Pick {
            recording: text(rec, "id")?,
            release: text(release, "id")?,
            isrc: rec["isrcs"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .map(str::to_string),
        };
        if best.as_ref().is_none_or(|(k, _)| key > *k) {
            best = Some((key, pick));
        }
    }
    best.map(|(_, p)| p)
}

/// Album, label, year, genre and cover from a release lookup.
pub fn read_release(release: &Value) -> Meta {
    let labels = release["label-info"].as_array();
    let label_info = labels.and_then(|l| l.first());
    let label = label_info
        .and_then(|l| text(&l["label"], "name"))
        .filter(|n| !n.eq_ignore_ascii_case("[no label]"));
    let catalog_number = label_info
        .and_then(|l| text(l, "catalog-number"))
        .filter(|n| !n.eq_ignore_ascii_case("[none]"));
    let group = &release["release-group"];
    let year = text(release, "date")
        .or_else(|| text(group, "first-release-date"))
        .and_then(|d| year_of(&d));
    let top_genre = |v: &Value| {
        v["genres"]
            .as_array()?
            .iter()
            .max_by_key(|g| g["count"].as_i64().unwrap_or(0))
            .and_then(|g| text(g, "name"))
            .map(|g| title_case(&g))
    };
    let id = text(release, "id");
    let cover_url = if release["cover-art-archive"]["front"].as_bool() == Some(true) {
        id.as_ref()
            .map(|id| format!("https://coverartarchive.org/release/{id}/front-500"))
    } else {
        text(group, "id").map(|g| format!("https://coverartarchive.org/release-group/{g}/front-500"))
    };
    let album_artist = Some(credit(release)).filter(|c| !c.is_empty());
    Meta {
        album: text(release, "title"),
        album_artist,
        label,
        catalog_number,
        year,
        genre: top_genre(release).or_else(|| top_genre(group)),
        isrc: None,
        cover_url,
        link: id.map(|id| format!("https://musicbrainz.org/release/{id}")),
    }
}

pub fn musicbrainz(web: &dyn Web, want: &Want) -> Result<Option<Meta>> {
    let mut query = format!(
        "artist:{} AND recording:{}",
        phrase(&want.main_artist()),
        phrase(&want.full_title())
    );
    // a well-known track has hundreds of recordings (live, edits, DJ mixes); the
    // length narrows them down to this version
    if let Some(d) = want.duration_s {
        let ms = (d * 1000.0) as i64;
        query.push_str(&format!(" AND dur:[{} TO {}]", ms - 4000, ms + 4000));
    }
    let url = format!(
        "https://musicbrainz.org/ws/2/recording?query={}&fmt=json&limit=25",
        encode(&query)
    );
    let Some(search) = get_json(web, &url)? else {
        return Ok(None);
    };
    let Some(pick) = pick_recording(&search, want) else {
        return Ok(None);
    };
    let url = format!(
        "https://musicbrainz.org/ws/2/release/{}?inc=labels+genres+artist-credits+release-groups&fmt=json",
        pick.release
    );
    let Some(release) = get_json(web, &url)? else {
        return Ok(None);
    };
    let mut meta = read_release(&release);
    meta.isrc = pick.isrc;
    Ok(Some(meta))
}

// ---------------------------------------------------------------- Discogs

/// The first search result by this artist: label, catalog number, year, the
/// most specific genre (its first "style") and cover.
pub fn read_discogs(search: &Value, want: &Want) -> Option<Meta> {
    let want_artist = fold(&want.main_artist());
    let result = search["results"].as_array()?.iter().find(|r| {
        let title = r["title"].as_str().unwrap_or("");
        let artist = title.split_once(" - ").map_or(title, |(a, _)| a);
        // Discogs numbers artists with the same name: "Kesta (2)"
        let artist = artist
            .trim_end_matches(|c: char| c == ')' || c.is_ascii_digit())
            .trim_end_matches(" (");
        token_set_ratio(&fold(artist), &want_artist) >= 85.0
    })?;
    let first = |key: &str| {
        result[key]
            .as_array()
            .and_then(|a| a.first())
            .and_then(Value::as_str)
            .map(str::to_string)
    };
    let album = text(result, "title").map(|t| t.split_once(" - ").map_or(t.clone(), |(_, r)| r.to_string()));
    Some(Meta {
        album,
        album_artist: None,
        label: first("label"),
        catalog_number: text(result, "catno").filter(|c| !c.eq_ignore_ascii_case("none")),
        year: result["year"]
            .as_str()
            .map(str::to_string)
            .or_else(|| result["year"].as_i64().map(|y| y.to_string()))
            .filter(|y| y != "0"),
        genre: first("style").or_else(|| first("genre")),
        isrc: None,
        cover_url: text(result, "cover_image").filter(|u| !u.ends_with("spacer.gif")),
        link: text(result, "uri").map(|u| format!("https://www.discogs.com{u}")),
    })
}

pub fn discogs(web: &dyn Web, want: &Want, token: &str) -> Result<Option<Meta>> {
    let url = format!(
        "https://api.discogs.com/database/search?type=release&artist={}&track={}&per_page=10&token={}",
        encode(&want.main_artist()),
        encode(&want.title),
        encode(token)
    );
    Ok(get_json(web, &url)?.and_then(|s| read_discogs(&s, want)))
}

// ---------------------------------------------------------------- Bandcamp

/// What the wishlist entry says (no request needed).
pub fn from_bandcamp(conn: &Connection, track_id: i64) -> Result<Option<Meta>> {
    let mut stmt = conn.prepare("SELECT meta FROM source_items WHERE track_id = ?1 AND meta IS NOT NULL")?;
    let metas = stmt
        .query_map([track_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for meta in metas {
        let Ok(v) = serde_json::from_str::<Value>(&meta) else {
            continue;
        };
        if v["platform"].as_str() != Some("bandcamp") {
            continue;
        }
        let is_album = matches!(v["item_type"].as_str(), Some("a" | "album"));
        let artwork: Option<String> =
            conn.query_row("SELECT artwork_url FROM tracks WHERE id = ?1", [track_id], |r| r.get(0))?;
        return Ok(Some(Meta {
            album: if is_album { text(&v, "item_title") } else { None },
            album_artist: if is_album { text(&v, "band") } else { None },
            label: text(&v, "label"),
            catalog_number: None,
            year: text(&v, "released").and_then(|d| year_of(&d)),
            genre: None,
            isrc: None,
            cover_url: artwork,
            link: text(&v, "item_url"),
        }));
    }
    Ok(None)
}

// ---------------------------------------------------------------- the cache

fn cached(conn: &Connection, track_id: i64, service: &str) -> Result<Option<Option<Meta>>> {
    let row: Option<(String, Option<String>)> = conn
        .query_row(
            "SELECT fetched_at, result FROM lookup_cache WHERE track_id = ?1 AND service = ?2",
            params![track_id, service],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((at, result)) = row else { return Ok(None) };
    if at < format_time(now() - TimeDelta::days(CACHE_DAYS)) {
        return Ok(None);
    }
    Ok(Some(result.and_then(|r| serde_json::from_str(&r).ok())))
}

fn store(conn: &Connection, track_id: i64, service: &str, result: Option<&Meta>, failed: bool) -> Result<()> {
    // a failure is stored as an old miss, so it's tried again after RETRY_DAYS
    let at = if failed {
        now() - TimeDelta::days(CACHE_DAYS - RETRY_DAYS)
    } else {
        now()
    };
    conn.execute(
        "INSERT OR REPLACE INTO lookup_cache (track_id, service, fetched_at, result) VALUES (?1, ?2, ?3, ?4)",
        params![
            track_id,
            service,
            format_time(at),
            result.map(|m| serde_json::to_string(m).unwrap())
        ],
    )?;
    Ok(())
}

/// A service's answer, from the cache or asked now.
fn ask(
    conn: &Connection,
    track_id: i64,
    service: &str,
    fresh: bool,
    lookup: impl FnOnce() -> Result<Option<Meta>>,
) -> Result<Option<Meta>> {
    if !fresh && let Some(hit) = cached(conn, track_id, service)? {
        return Ok(hit);
    }
    match lookup() {
        Ok(meta) => {
            store(conn, track_id, service, meta.as_ref(), false)?;
            Ok(meta)
        }
        Err(e) => {
            store(conn, track_id, service, None, true)?;
            Err(e.context(format!("{service} lookup")))
        }
    }
}

// ---------------------------------------------------------------- putting it together

/// Who is trusted first for each field.
fn priority(field: Field) -> &'static [&'static str] {
    match field {
        Field::Label => &["bandcamp", "musicbrainz", "discogs"],
        Field::Genre => &["discogs", "musicbrainz", "bandcamp"],
        _ => &["musicbrainz", "bandcamp", "discogs"],
    }
}

/// What a lookup found and did.
#[derive(Debug, Clone, Default)]
pub struct Outcome {
    /// Services that knew the track.
    pub matched: Vec<&'static str>,
    pub written: Written,
    /// Problems with one service (the others still ran).
    pub errors: Vec<String>,
}

/// Downloads a cover and makes it at most 600 px, as JPEG (what CDJs show).
pub fn fetch_cover(web: &dyn Web, url: &str) -> Result<Option<Vec<u8>>> {
    let Some(bytes) = web.get(url)? else { return Ok(None) };
    let image = image::load_from_memory(&bytes)?;
    if image.width().max(image.height()) <= 600 && bytes.starts_with(&[0xFF, 0xD8]) {
        return Ok(Some(bytes));
    }
    let image = image.resize(600, 600, image::imageops::FilterType::Lanczos3).to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 90).encode_image(&image)?;
    Ok(Some(out))
}

/// Looks a track up everywhere allowed, records what was found in
/// `track_meta`, and writes it into the file (empty tags only, unless
/// `[tagging] overwrite`). `fresh` ignores the cache.
pub fn tag_track(conn: &Connection, settings: &Settings, web: &dyn Web, track_id: i64, fresh: bool) -> Result<Outcome> {
    let (artist, title, mix, duration_s, file_duration_s): (String, String, Option<String>, Option<f64>, Option<f64>) =
        conn.query_row(
            "SELECT artist, title, mix, duration_s, file_duration_s FROM tracks WHERE id = ?1",
            [track_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )?;
    let want = Want {
        artist,
        title,
        mix,
        // the file's own length: the source may have been a different edit
        duration_s: file_duration_s.or(duration_s),
    };
    let mut outcome = Outcome::default();
    let mut found: Vec<(&'static str, Meta)> = Vec::new();
    if let Some(meta) = from_bandcamp(conn, track_id)? {
        found.push(("bandcamp", meta));
    }
    if settings.tagging.online {
        match ask(conn, track_id, "musicbrainz", fresh, || musicbrainz(web, &want)) {
            Ok(Some(meta)) => found.push(("musicbrainz", meta)),
            Ok(None) => {}
            Err(e) => outcome.errors.push(format!("{e:#}")),
        }
        let token = settings.tagging.discogs_token.trim();
        if !token.is_empty() {
            match ask(conn, track_id, "discogs", fresh, || discogs(web, &want, token)) {
                Ok(Some(meta)) => found.push(("discogs", meta)),
                Ok(None) => {}
                Err(e) => outcome.errors.push(format!("{e:#}")),
            }
        }
    }
    outcome.matched = found.iter().map(|(s, _)| *s).collect();

    // the best value per field
    let mut best: Vec<(Field, String, &'static str)> = Vec::new();
    for field in Field::ALL {
        for origin in priority(field) {
            if let Some((_, meta)) = found.iter().find(|(s, _)| s == origin)
                && let Some((_, value)) = meta.fields().into_iter().find(|(f, _)| *f == field)
            {
                best.push((field, value, origin));
                break;
            }
        }
    }
    for (origin, meta) in &found {
        for (field, value) in meta.fields() {
            super::remember(conn, track_id, field, &value, origin, "found")?;
        }
    }

    let Some(path) = super::track_path(conn, track_id)? else {
        return Ok(outcome);
    };
    if !path.exists() || !super::writable(settings, &path) {
        return Ok(outcome);
    }
    let cover = ["musicbrainz", "bandcamp", "discogs"].iter().find_map(|o| {
        found
            .iter()
            .find(|(s, _)| s == o)
            .and_then(|(_, m)| m.cover_url.clone())
    });
    let cover = match cover {
        Some(url) => fetch_cover(web, &url).unwrap_or_else(|e| {
            outcome.errors.push(format!("cover: {e:#}"));
            None
        }),
        None => None,
    };
    let changes = Changes {
        fields: best.iter().map(|(f, v, _)| (*f, v.clone())).collect(),
        cover,
    };
    let written = super::write(&path, &changes, settings.tagging.overwrite)?;
    for (field, value, origin) in &best {
        let status = if written.fields.contains(field) {
            "written"
        } else if written.kept.contains(field) {
            "kept"
        } else {
            "found"
        };
        super::remember(conn, track_id, *field, value, origin, status)?;
    }
    if !written.fields.is_empty() || written.cover {
        super::refresh(conn, &path)?;
    }
    outcome.written = written;
    Ok(outcome)
}

/// The next downloaded track that hasn't been looked up (or not in 30 days). The
/// user's own files that are just in a playlist are left as they are.
pub fn next_untagged(conn: &Connection) -> Result<Option<i64>> {
    let since = format_time(now() - TimeDelta::days(CACHE_DAYS));
    Ok(conn
        .query_row(
            "SELECT t.id FROM tracks t WHERE t.local_path IS NOT NULL AND t.kind != 'file'
               AND NOT EXISTS (SELECT 1 FROM lookup_cache c
                               WHERE c.track_id = t.id AND c.service = 'musicbrainz' AND c.fetched_at >= ?1)
             ORDER BY t.imported_at DESC LIMIT 1",
            [since],
            |r| r.get(0),
        )
        .optional()?)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use serde_json::json;

    use super::*;

    fn want(duration_s: Option<f64>) -> Want {
        Want {
            artist: "Kesta feat. Orrin Vale".into(),
            title: "Lowfield".into(),
            mix: None,
            duration_s,
        }
    }

    fn recording(id: &str, title: &str, artist: &str, length_ms: i64, releases: Value) -> Value {
        json!({"id": id, "score": 100, "title": title, "length": length_ms,
               "artist-credit": [{"name": artist, "joinphrase": ""}], "releases": releases, "isrcs": ["XX0000000001"]})
    }

    fn release(id: &str, status: &str, primary: &str, secondary: &[&str], date: &str, artist: &str) -> Value {
        json!({"id": id, "title": format!("Release {id}"), "status": status, "date": date,
               "artist-credit": [{"name": artist, "joinphrase": ""}],
               "release-group": {"id": format!("rg-{id}"), "primary-type": primary, "secondary-types": secondary}})
    }

    #[test]
    fn picks_the_matching_recording_and_its_original_release() {
        let search = json!({"recordings": [
            // a different song
            recording("r0", "Lowfield Nights", "Kesta", 400_000, json!([release("x", "Official", "Single", &[], "2019", "Kesta")])),
            // the remix is another recording
            recording("r1", "Lowfield (Fen Moss Remix)", "Kesta", 400_000, json!([release("y", "Official", "Single", &[], "2019", "Kesta")])),
            // the radio edit: too short
            recording("r2", "Lowfield", "Kesta", 210_000, json!([release("z", "Official", "Single", &[], "2018", "Kesta")])),
            // the right one, on a compilation, a bootleg and the original EP
            recording("r3", "Lowfield", "Kesta", 401_500, json!([
                release("comp", "Official", "Album", &["Compilation"], "2018-01", "Various Artists"),
                release("boot", "Bootleg", "Single", &[], "2017", "Kesta"),
                release("ep", "Official", "EP", &[], "2018-05", "Kesta"),
            ])),
        ]});
        let pick = pick_recording(&search, &want(Some(400.0))).unwrap();
        assert_eq!((pick.recording.as_str(), pick.release.as_str()), ("r3", "ep"));
        assert_eq!(pick.isrc.as_deref(), Some("XX0000000001"));
        // unknown file length: the edit is acceptable too, but the full match still wins
        assert!(pick_recording(&search, &want(None)).is_some());
        let remix = Want {
            mix: Some("Fen Moss Remix".into()),
            ..want(Some(400.0))
        };
        assert_eq!(pick_recording(&search, &remix).unwrap().recording, "r1");
        let stranger = Want {
            artist: "Somebody Else".into(),
            ..want(None)
        };
        assert_eq!(pick_recording(&search, &stranger), None);
    }

    #[test]
    fn reads_a_release() {
        let release = json!({
            "id": "rel1", "title": "Lowfield EP", "date": "2018-05-04", "status": "Official",
            "artist-credit": [{"name": "Kesta", "joinphrase": " & "}, {"name": "Orrin Vale", "joinphrase": ""}],
            "label-info": [{"catalog-number": "FAKE001", "label": {"name": "Fenland Records"}}],
            "genres": [{"name": "deep house", "count": 1}, {"name": "minimal techno", "count": 3}],
            "release-group": {"id": "rg1", "genres": []},
            "cover-art-archive": {"front": true}
        });
        let meta = read_release(&release);
        assert_eq!(meta.album.as_deref(), Some("Lowfield EP"));
        assert_eq!(meta.album_artist.as_deref(), Some("Kesta & Orrin Vale"));
        assert_eq!(meta.label.as_deref(), Some("Fenland Records"));
        assert_eq!(meta.catalog_number.as_deref(), Some("FAKE001"));
        assert_eq!(meta.year.as_deref(), Some("2018"));
        assert_eq!(meta.genre.as_deref(), Some("Minimal Techno"));
        assert_eq!(
            meta.cover_url.as_deref(),
            Some("https://coverartarchive.org/release/rel1/front-500")
        );
    }

    #[test]
    fn reads_discogs() {
        let search = json!({"results": [
            {"title": "Other Person - Lowfield", "year": "2001", "label": ["Nope"], "style": ["Trance"]},
            {"title": "Kesta (2) - Lowfield EP", "year": "2018", "label": ["Fenland Records", "Distributor"],
             "catno": "FAKE001", "genre": ["Electronic"], "style": ["Deep House", "Minimal"],
             "cover_image": "https://img.example/1.jpg", "uri": "/release/1"}
        ]});
        let meta = read_discogs(&search, &want(None)).unwrap();
        assert_eq!(meta.album.as_deref(), Some("Lowfield EP"));
        assert_eq!(meta.label.as_deref(), Some("Fenland Records"));
        assert_eq!(meta.genre.as_deref(), Some("Deep House"));
        assert_eq!(meta.year.as_deref(), Some("2018"));
    }

    /// Answers from a map of URL prefixes.
    struct Fixtures(HashMap<&'static str, Vec<u8>>);
    impl Web for Fixtures {
        fn get(&self, url: &str) -> Result<Option<Vec<u8>>> {
            Ok(self.0.iter().find(|(k, _)| url.starts_with(*k)).map(|(_, v)| v.clone()))
        }
    }

    #[test]
    fn tags_a_downloaded_track_and_caches_the_answer() -> Result<()> {
        use crate::testutil::{self, rows};
        let dir = tempfile::tempdir()?;
        let conn = crate::db::Database::memory()?;
        let settings = Settings {
            library_dir: dir.path().join("library"),
            db_path: dir.path().join("unz.db"),
            ..Settings::default()
        };
        let path = testutil::flac(
            &settings.library_dir.join("Kesta - Lowfield.flac"),
            &[("ARTIST", "Kesta"), ("TITLE", "Lowfield"), ("GENRE", "Techno")],
        );
        let track = rows::track(&conn, "Kesta", "Lowfield", None, Some(400.0));
        conn.execute(
            "UPDATE tracks SET local_path = ?1 WHERE id = ?2",
            params![path.to_string_lossy(), track],
        )?;
        let search = json!({"recordings": [recording("r3", "Lowfield", "Kesta", 401_000,
            json!([release("rel1", "Official", "EP", &[], "2018", "Kesta")]))]});
        let release = json!({"id": "rel1", "title": "Lowfield EP", "date": "2018-05-04",
            "artist-credit": [{"name": "Kesta", "joinphrase": ""}],
            "label-info": [{"catalog-number": "FAKE001", "label": {"name": "Fenland Records"}}],
            "genres": [{"name": "deep house", "count": 2}], "release-group": {"id": "rg1"},
            "cover-art-archive": {"front": true}});
        let web = Fixtures(HashMap::from([
            ("https://musicbrainz.org/ws/2/recording", serde_json::to_vec(&search)?),
            (
                "https://musicbrainz.org/ws/2/release/rel1",
                serde_json::to_vec(&release)?,
            ),
            ("https://coverartarchive.org/release/rel1", testutil::tiny_png()),
        ]));
        assert_eq!(next_untagged(&conn)?, Some(track));
        let outcome = tag_track(&conn, &settings, &web, track, false)?;
        assert_eq!(outcome.matched, vec!["musicbrainz"]);
        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        assert!(outcome.written.cover);
        assert_eq!(outcome.written.kept, vec![Field::Genre]); // the file said Techno
        let tags = super::super::read_fields(&path)?;
        for want in [
            (Field::Album, "Lowfield EP"),
            (Field::Label, "Fenland Records"),
            (Field::Year, "2018"),
            (Field::CatalogNumber, "FAKE001"),
            (Field::Isrc, "XX0000000001"),
            (Field::Genre, "Techno"),
        ] {
            assert!(tags.contains(&(want.0, want.1.into())), "{want:?} in {tags:?}");
        }
        let found = super::super::found(&conn, track)?;
        let genre = found.iter().find(|f| f.field == Field::Genre).unwrap();
        assert_eq!((genre.value.as_str(), genre.status.as_str()), ("Deep House", "kept"));
        assert_eq!(next_untagged(&conn)?, None);
        // the second time comes from the cache: no web needed
        let offline = Fixtures(HashMap::new());
        let again = tag_track(&conn, &settings, &offline, track, false)?;
        assert_eq!(again.matched, vec!["musicbrainz"]);
        Ok(())
    }
}
