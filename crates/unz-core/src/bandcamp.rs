//! Bandcamp wishlists.
//!
//! Flow: the wishlist page → its `#pagedata` blob (fan id, the first items, a paging
//! token) → `POST /api/fancollection/1/wishlist_items` for the rest. Albums are
//! expanded into tracks from the album page's `data-tralbum` JSON; an album seen
//! before isn't fetched again.
//!
//! Wishlists are public, and a plain HTTPS client gets through. Bandcamp shows its
//! bot check ("Client Challenge") to clients that look odd, e.g. a browser's
//! User-Agent with a non-browser TLS handshake. If it shows up anyway, the cookies of
//! a browser that passed the check usually let us through: from a cookies.txt file,
//! or exported from the browser by yt-dlp (`[bandcamp]` in config.toml, or Settings).

use std::collections::HashSet;
use std::path::Path;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::config::BandcampSettings;
use crate::sources::{FetchResult, Fetcher, SourceTrack, YtDlp};

pub const API: &str = "https://bandcamp.com/api/fancollection/1/wishlist_items";
static PAGEDATA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"id="pagedata"[^>]*\sdata-blob="([^"]*)""#).unwrap());
static TRALBUM: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"\sdata-tralbum="([^"]*)""#).unwrap());
static TITLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<title>([^<]*)</title>").unwrap());

/// What the fetcher needs from the web; a fake in the tests.
pub trait Http: Send + Sync {
    fn get_text(&self, url: &str) -> Result<String>;
    fn post_json(&self, url: &str, body: &Value) -> Result<Value>;
}

/// The real one: `ureq`, with the bandcamp.com cookies if there are any, and at
/// most one request every half second.
pub struct UreqHttp {
    agent: ureq::Agent,
    cookies: Option<String>,
    user_agent: Option<String>,
    last: Mutex<Option<Instant>>,
}

const GAP: Duration = Duration::from_millis(500);

impl UreqHttp {
    pub fn new(settings: &BandcampSettings, yt_dlp: Option<&YtDlp>) -> Result<UreqHttp> {
        let cookies = load_cookies(settings, yt_dlp)?;
        let cookies = (!cookies.is_empty()).then(|| {
            cookies
                .iter()
                .map(|(name, value)| format!("{name}={value}"))
                .collect::<Vec<_>>()
                .join("; ")
        });
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(30)))
            .http_status_as_error(false)
            .build()
            .into();
        Ok(UreqHttp {
            agent,
            cookies,
            user_agent: settings.user_agent.clone().filter(|u| !u.trim().is_empty()),
            last: Mutex::new(None),
        })
    }

    fn wait(&self) {
        let mut last = self.last.lock().unwrap();
        if let Some(at) = *last
            && at.elapsed() < GAP
        {
            std::thread::sleep(GAP - at.elapsed());
        }
        *last = Some(Instant::now());
    }

    fn headers<B>(&self, mut request: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        if let Some(cookies) = &self.cookies {
            request = request.header("Cookie", cookies);
        }
        if let Some(agent) = &self.user_agent {
            request = request.header("User-Agent", agent);
        }
        request
    }
}

impl Http for UreqHttp {
    fn get_text(&self, url: &str) -> Result<String> {
        self.wait();
        let mut response = self.headers(self.agent.get(url)).call()?;
        let status = response.status().as_u16();
        let body = response.body_mut().with_config().limit(20 << 20).read_to_string()?;
        // the challenge page comes with an error status; let the caller explain it
        if status >= 400 && !is_challenge(&body) {
            bail!("bandcamp GET {url} -> {status}");
        }
        Ok(body)
    }

    fn post_json(&self, url: &str, body: &Value) -> Result<Value> {
        self.wait();
        let mut response = self.headers(self.agent.post(url)).send_json(body)?;
        let status = response.status().as_u16();
        let text = response.body_mut().read_to_string()?;
        if status >= 400 {
            bail!("bandcamp POST {url} -> {status}");
        }
        serde_json::from_str(&text).map_err(|_| {
            let start: String = text.chars().take(120).collect();
            anyhow!("the Bandcamp API answered with something that isn't JSON (its bot check?): {start:?}")
        })
    }
}

/// The bandcamp.com cookies, as (name, value), from the cookies file or the browser.
/// None configured: none (they're only needed if Bandcamp shows its bot check).
pub fn load_cookies(settings: &BandcampSettings, yt_dlp: Option<&YtDlp>) -> Result<Vec<(String, String)>> {
    if let Some(file) = &settings.cookies_file {
        let text = std::fs::read_to_string(file)
            .with_context(|| format!("can't read the Bandcamp cookies file {}", file.display()))?;
        return Ok(bandcamp_cookies(&text));
    }
    let Some(browser) = settings
        .cookies_from_browser
        .as_deref()
        .filter(|b| !b.trim().is_empty())
    else {
        return Ok(vec![]);
    };
    let yt_dlp = yt_dlp.ok_or_else(|| anyhow!("reading cookies from {browser} needs yt-dlp"))?;
    let dir = tempfile_dir()?;
    let file = dir.join("cookies.txt");
    let result = export_browser_cookies(yt_dlp, browser.trim(), &file);
    // the export holds all of the browser's cookies: keep the bandcamp ones, delete the rest now
    let text = std::fs::read_to_string(&file);
    std::fs::remove_dir_all(&dir).ok();
    match (result, text) {
        (_, Ok(text)) => Ok(bandcamp_cookies(&text)),
        (Err(e), _) => Err(e),
        (Ok(()), Err(e)) => Err(anyhow!("yt-dlp wrote no cookies from {browser}: {e}")),
    }
}

/// A private folder for the cookie export (only we can read it).
fn tempfile_dir() -> Result<std::path::PathBuf> {
    let dir = std::env::temp_dir().join(format!("unz-cookies-{}-{}", std::process::id(), rand_suffix()));
    std::fs::create_dir(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(dir)
}

fn rand_suffix() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..8].to_string()
}

/// `yt-dlp --cookies-from-browser X --cookies FILE` with no link: yt-dlp complains
/// that there is no link, but writes the browser's cookies to FILE on the way out.
fn export_browser_cookies(yt_dlp: &YtDlp, browser: &str, file: &Path) -> Result<()> {
    let output = crate::command(&yt_dlp.program)
        .args(["--ignore-config", "--cookies-from-browser", browser, "--cookies"])
        .arg(file)
        .output()
        .context("running yt-dlp")?;
    if file.exists() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    let reason = stderr.lines().find(|l| l.contains("ERROR")).unwrap_or(stderr.trim());
    bail!("couldn't read the cookies of {browser}: {reason}")
}

/// The bandcamp.com cookies in a Netscape cookies.txt.
pub fn bandcamp_cookies(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let line = line.strip_prefix("#HttpOnly_").unwrap_or(line);
            if line.starts_with('#') {
                return None;
            }
            let fields: Vec<&str> = line.split('\t').collect();
            let [domain, _, _, _, _, name, value] = fields[..] else {
                return None;
            };
            let domain = domain.trim_start_matches('.');
            (domain == "bandcamp.com" || domain.ends_with(".bandcamp.com")).then(|| (name.into(), value.into()))
        })
        .collect()
}

fn is_challenge(page: &str) -> bool {
    TITLE
        .captures(page)
        .is_some_and(|c| c[1].to_lowercase().contains("challenge"))
}

fn check_challenge(page: &str, url: &str) -> Result<()> {
    if is_challenge(page) {
        bail!(
            "Bandcamp showed its bot check for {url}. Open bandcamp.com in your browser and set that \
             browser in Settings → Bandcamp (or export its cookies to a file: [bandcamp] cookies_file), \
             then sync again"
        );
    }
    Ok(())
}

/// `&quot;` and friends, as they appear in an HTML attribute.
pub fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        // in bytes: 12 bytes on can be the middle of an "é", where a text can't be cut
        let Some(end) = rest.bytes().take(12).position(|b| b == b';') else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let ch = match entity {
            "quot" => Some('"'),
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "apos" => Some('\''),
            _ => entity
                .strip_prefix("#x")
                .or_else(|| entity.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| entity.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                .and_then(char::from_u32),
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &rest[end + 1..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn attribute_json(re: &Regex, page: &str, what: &str) -> Result<Value> {
    let found = re.captures(page).ok_or_else(|| anyhow!("{what}"))?;
    Ok(serde_json::from_str(&unescape(&found[1]))?)
}

fn text(v: &Value, key: &str) -> Option<String> {
    match v.get(key)? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// The tralbum id: `tralbum_id`, or `item_id` in older answers.
fn tralbum_id(item: &Value) -> Option<Value> {
    item.get("tralbum_id")
        .filter(|v| !v.is_null())
        .or_else(|| item.get("item_id").filter(|v| !v.is_null()))
        .cloned()
}

fn id_text(v: &Option<Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => "None".into(),
    }
}

fn art(item: &Value) -> Option<String> {
    match item
        .get("item_art_id")
        .filter(|v| !v.is_null())
        .or_else(|| item.get("art_id").filter(|v| !v.is_null()))
    {
        Some(id) if id.as_i64() != Some(0) => Some(format!(
            "https://f4.bcbits.com/img/a{}_10.jpg",
            id_text(&Some(id.clone()))
        )),
        _ => text(item, "item_art_url"),
    }
}

fn item_meta(item: &Value, extra: Vec<(&str, Value)>) -> Map<String, Value> {
    let pick = |key: &str| item.get(key).cloned().unwrap_or(Value::Null);
    let first = |a: &str, b: &str| {
        let v = pick(a);
        if v.is_null() || v == json!("") { pick(b) } else { v }
    };
    let mut meta = Map::new();
    let fields = [
        ("platform", json!("bandcamp")),
        ("band", pick("band_name")),
        ("band_url", pick("band_url")),
        ("item_type", first("item_type", "tralbum_type")),
        ("item_title", pick("item_title")),
        ("item_url", pick("item_url")),
        ("tralbum_id", tralbum_id(item).unwrap_or(Value::Null)),
        ("label", pick("label")),
        ("genre_id", pick("genre_id")),
        ("added", pick("added")),
        ("released", pick("release_date")),
    ];
    for (key, value) in fields.into_iter().chain(extra) {
        let empty = value.is_null() || value == json!("") || value == json!([]);
        if !empty {
            meta.insert(key.into(), value);
        }
    }
    meta
}

pub struct BandcampFetcher {
    http: Box<dyn Http>,
}

impl BandcampFetcher {
    pub fn new(http: Box<dyn Http>) -> BandcampFetcher {
        BandcampFetcher { http }
    }

    /// The list's name and every item on it (tracks and albums).
    fn wishlist_items(&self, url: &str) -> Result<(String, Vec<Value>)> {
        let page = self.http.get_text(url)?;
        check_challenge(&page, url)?;
        let blob = attribute_json(
            &PAGEDATA,
            &page,
            "no #pagedata on the Bandcamp wishlist page (layout changed?)",
        )?;
        let fan = &blob["fan_data"];
        let fan_id = fan.get("fan_id").filter(|v| !v.is_null()).cloned().ok_or_else(|| {
            anyhow!("the Bandcamp page has no fan_id (wrong link? expected bandcamp.com/<user>/wishlist)")
        })?;
        // each item once (keyed like "t123" / "a456"), in the order first seen
        let mut items: Vec<Value> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        if let Some(cache) = blob["item_cache"]["wishlist"].as_object() {
            for item in cache.values() {
                add_item(&mut items, &mut seen, item);
            }
        }
        let meta = &blob["wishlist_data"];
        let mut token = meta.get("last_token").filter(|t| !t.is_null()).cloned();
        let total = meta["item_count"].as_u64().map_or(items.len(), |n| n as usize);
        while let Some(t) = token.take()
            && items.len() < total
        {
            let data = self
                .http
                .post_json(API, &json!({"fan_id": fan_id, "older_than_token": t, "count": 100}))?;
            let batch = data["items"].as_array().cloned().unwrap_or_default();
            for item in &batch {
                add_item(&mut items, &mut seen, item);
            }
            token = data.get("last_token").filter(|t| !t.is_null()).cloned();
            if batch.is_empty() || !data["more_available"].as_bool().unwrap_or(true) {
                break;
            }
        }
        let who = text(fan, "name")
            .or_else(|| text(fan, "username"))
            .unwrap_or_else(|| "Bandcamp".into());
        Ok((format!("{who} (Bandcamp wishlist)"), items))
    }

    fn album_tracks(&self, item: &Value, prefix: &str) -> Vec<SourceTrack> {
        let url = text(item, "item_url").unwrap_or_default();
        let tralbum = self.http.get_text(&url).and_then(|page| {
            check_challenge(&page, &url)?;
            attribute_json(&TRALBUM, &page, "no data-tralbum on the Bandcamp album page")
        });
        let tralbum = match tralbum {
            Ok(t) => t,
            Err(e) => {
                log::warn!("couldn't expand the album {url}: {e:#}");
                // unresolved: the sync leaves it out and tries again next time
                return vec![SourceTrack {
                    external_id: format!("{prefix}?"),
                    url: Some(url),
                    resolved: false,
                    ..Default::default()
                }];
            }
        };
        let album_artist = text(&tralbum, "artist").or_else(|| text(item, "band_name"));
        let release = tralbum
            .get("album_release_date")
            .filter(|v| !v.is_null())
            .or_else(|| tralbum["current"].get("release_date"))
            .cloned()
            .unwrap_or(Value::Null);
        let site = url.split("/album/").next().filter(|_| url.contains("/album/"));
        let tracks = tralbum["trackinfo"].as_array().cloned().unwrap_or_default();
        tracks
            .iter()
            .map(|t| {
                let own_artist = text(t, "artist");
                let artist = own_artist.clone().or_else(|| album_artist.clone()).unwrap_or_default();
                let title = text(t, "title").unwrap_or_default();
                let id = ["track_id", "id", "track_num"]
                    .iter()
                    .find_map(|k| t.get(*k).filter(|v| !v.is_null()).cloned());
                let track_url = match (site, text(t, "title_link")) {
                    (Some(site), Some(link)) => format!("{site}{link}"),
                    _ => url.clone(),
                };
                // compilations often put "Artist - Title" in the track title already
                let raw_title = if title.contains(" - ") && own_artist.is_none() {
                    title.clone()
                } else {
                    format!("{artist} - {title}")
                };
                let track_id = t
                    .get("track_id")
                    .filter(|v| !v.is_null())
                    .or_else(|| t.get("id"))
                    .cloned();
                SourceTrack {
                    external_id: format!("{prefix}{}", id_text(&id)),
                    url: Some(track_url),
                    raw_title: Some(raw_title),
                    artist_hint: Some(artist).filter(|a| !a.is_empty()),
                    duration_s: t["duration"].as_f64(),
                    artwork_url: art(item),
                    resolved: true,
                    meta: item_meta(
                        item,
                        vec![
                            ("bandcamp_track_id", track_id.unwrap_or(Value::Null)),
                            ("album", item.get("item_title").cloned().unwrap_or(Value::Null)),
                            ("album_artist", album_artist.clone().map_or(Value::Null, Value::from)),
                            ("track_number", t.get("track_num").cloned().unwrap_or(Value::Null)),
                            ("release_date", release.clone()),
                        ],
                    ),
                    ..Default::default()
                }
            })
            .collect()
    }
}

fn add_item(items: &mut Vec<Value>, seen: &mut HashSet<String>, item: &Value) {
    let key = format!(
        "{}{}",
        text(item, "tralbum_type").unwrap_or_default(),
        id_text(&tralbum_id(item))
    );
    if seen.insert(key) {
        items.push(item.clone());
    }
}

impl Fetcher for BandcampFetcher {
    fn fetch(&self, url: &str, known_ids: &HashSet<String>) -> Result<FetchResult> {
        let (name, items) = self.wishlist_items(url)?;
        let mut out = Vec::new();
        for item in &items {
            let band = text(item, "band_name");
            let is_album = text(item, "tralbum_type").as_deref() == Some("a")
                || text(item, "item_type").as_deref() == Some("album");
            let id = tralbum_id(item);
            if !is_album {
                let title = text(item, "item_title").unwrap_or_default();
                out.push(SourceTrack {
                    external_id: format!("t{}", id_text(&id)),
                    url: text(item, "item_url"),
                    raw_title: Some(match &band {
                        Some(band) => format!("{band} - {title}"),
                        None => title,
                    }),
                    artist_hint: band,
                    duration_s: item["featured_track_duration"].as_f64(),
                    artwork_url: art(item),
                    resolved: true,
                    meta: item_meta(item, vec![("bandcamp_track_id", id.unwrap_or(Value::Null))]),
                    ..Default::default()
                });
                continue;
            }
            let prefix = format!("a{}:", id_text(&id));
            let mut known: Vec<&String> = known_ids.iter().filter(|k| k.starts_with(&prefix)).collect();
            if !known.is_empty() {
                // expanded on an earlier sync
                known.sort();
                out.extend(known.into_iter().map(|k| SourceTrack {
                    external_id: k.clone(),
                    url: text(item, "item_url"),
                    resolved: false,
                    ..Default::default()
                }));
                continue;
            }
            out.extend(self.album_tracks(item, &prefix));
        }
        Ok(FetchResult {
            name: Some(name),
            items: out,
            partial: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;

    use super::*;

    const WISHLIST: &str = "https://bandcamp.com/someone/wishlist";

    fn escape(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('"', "&quot;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('\'', "&#x27;")
    }

    fn page_with(attr: &str, data: Value, title: &str) -> String {
        let blob = escape(&data.to_string());
        let el = if attr == "pagedata" {
            format!(r#"<div id="pagedata" data-blob="{blob}"></div>"#)
        } else {
            format!(r#"<script data-tralbum="{blob}"></script>"#)
        };
        format!("<html><head><title>{title}</title></head><body>{el}</body></html>")
    }

    struct FakeHttp {
        pages: HashMap<String, String>,
        api: Mutex<Vec<Value>>,
        gets: Mutex<Vec<String>>,
        posts: Mutex<Vec<Value>>,
    }

    impl Http for FakeHttp {
        fn get_text(&self, url: &str) -> Result<String> {
            self.gets.lock().unwrap().push(url.into());
            self.pages.get(url).cloned().ok_or_else(|| anyhow!("404 {url}"))
        }
        fn post_json(&self, url: &str, body: &Value) -> Result<Value> {
            assert_eq!(url, API);
            self.posts.lock().unwrap().push(body.clone());
            Ok(self.api.lock().unwrap().remove(0))
        }
    }

    fn album_item() -> Value {
        json!({"tralbum_type": "a", "tralbum_id": 222, "item_type": "album", "band_name": "Various Artists",
               "item_title": "Comp", "item_url": "https://label.bandcamp.com/album/comp"})
    }

    fn fake() -> std::sync::Arc<FakeHttp> {
        let track = json!({"tralbum_type": "t", "tralbum_id": 111, "item_type": "track", "band_name": "Rhäa",
            "item_title": "Strobe", "item_url": "https://rhaa.bandcamp.com/track/strobe",
            "featured_track_duration": 371.5, "item_art_id": 42});
        let later = json!({"tralbum_type": "t", "tralbum_id": 333, "item_type": "track", "band_name": "Odo Finch",
            "item_title": "Halftone", "item_url": "https://odofinch.bandcamp.com/track/halftone"});
        let wishlist = page_with(
            "pagedata",
            json!({"fan_data": {"fan_id": 7, "name": "Someone"},
                   "wishlist_data": {"item_count": 3, "last_token": "tok1"},
                   "item_cache": {"wishlist": {"t111": track, "a222": album_item()}}}),
            "someone's wishlist | Bandcamp",
        );
        let album = page_with(
            "tralbum",
            json!({"artist": "Various Artists", "trackinfo": [
                {"track_id": 1, "title": "Dusk Arcade - 1996", "duration": 330.0, "title_link": "/track/1996"},
                {"track_id": 2, "title": "Lattice", "artist": "Brumal", "duration": 360.0}]}),
            "Comp | Label",
        );
        std::sync::Arc::new(FakeHttp {
            pages: HashMap::from([
                (WISHLIST.into(), wishlist),
                ("https://label.bandcamp.com/album/comp".into(), album),
            ]),
            api: Mutex::new(vec![
                json!({"items": [later], "more_available": false, "last_token": "tok2"}),
            ]),
            gets: Mutex::default(),
            posts: Mutex::default(),
        })
    }

    /// Lets a test keep looking at the fake after handing it to the fetcher.
    struct Shared(std::sync::Arc<FakeHttp>);
    impl Http for Shared {
        fn get_text(&self, url: &str) -> Result<String> {
            self.0.get_text(url)
        }
        fn post_json(&self, url: &str, body: &Value) -> Result<Value> {
            self.0.post_json(url, body)
        }
    }

    #[test]
    fn wishlist_pages_and_expands_albums() {
        let http = fake();
        let result = BandcampFetcher::new(Box::new(Shared(http.clone())))
            .fetch(WISHLIST, &HashSet::new())
            .unwrap();
        assert_eq!(result.name.as_deref(), Some("Someone (Bandcamp wishlist)"));
        assert_eq!(
            *http.posts.lock().unwrap(),
            vec![json!({"fan_id": 7, "older_than_token": "tok1", "count": 100})]
        );
        let by_id: HashMap<&str, &SourceTrack> = result.items.iter().map(|i| (i.external_id.as_str(), i)).collect();
        let mut ids: Vec<&str> = by_id.keys().copied().collect();
        ids.sort();
        assert_eq!(ids, ["a222:1", "a222:2", "t111", "t333"]);

        let strobe = by_id["t111"];
        assert_eq!(strobe.raw_title.as_deref(), Some("Rhäa - Strobe"));
        assert_eq!(strobe.duration_s, Some(371.5));
        assert_eq!(
            strobe.artwork_url.as_deref(),
            Some("https://f4.bcbits.com/img/a42_10.jpg")
        );
        assert_eq!(strobe.meta["bandcamp_track_id"], json!(111));
        assert_eq!(strobe.meta["band"], json!("Rhäa"));
        // a compilation's title already has the artist
        assert_eq!(by_id["a222:1"].raw_title.as_deref(), Some("Dusk Arcade - 1996"));
        assert_eq!(
            by_id["a222:1"].url.as_deref(),
            Some("https://label.bandcamp.com/track/1996")
        );
        assert_eq!(by_id["a222:2"].raw_title.as_deref(), Some("Brumal - Lattice"));
        assert_eq!(by_id["a222:2"].meta["album"], json!("Comp"));
        assert_eq!(by_id["a222:2"].meta["bandcamp_track_id"], json!(2));
    }

    #[test]
    fn known_albums_are_not_fetched_again() {
        let http = fake();
        let known: HashSet<String> = ["a222:1", "a222:2", "t111"].map(String::from).into();
        let result = BandcampFetcher::new(Box::new(Shared(http.clone())))
            .fetch(WISHLIST, &known)
            .unwrap();
        assert!(!http.gets.lock().unwrap().iter().any(|u| u.contains("/album/")));
        let mut unresolved: Vec<&str> = result
            .items
            .iter()
            .filter(|i| !i.resolved)
            .map(|i| i.external_id.as_str())
            .collect();
        unresolved.sort();
        assert_eq!(unresolved, ["a222:1", "a222:2"]);
    }

    #[test]
    fn the_bot_check_gives_an_error_that_says_what_to_do() {
        let http = FakeHttp {
            pages: HashMap::from([(
                WISHLIST.into(),
                "<html><head><title>Client Challenge</title></head></html>".into(),
            )]),
            api: Mutex::default(),
            gets: Mutex::default(),
            posts: Mutex::default(),
        };
        let err = BandcampFetcher::new(Box::new(http))
            .fetch(WISHLIST, &HashSet::new())
            .unwrap_err();
        assert!(format!("{err:#}").contains("Settings → Bandcamp"), "{err:#}");
    }

    #[test]
    fn cookies_are_optional_and_the_file_is_read() {
        assert!(load_cookies(&BandcampSettings::default(), None).unwrap().is_empty());
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("cookies.txt");
        std::fs::write(
            &file,
            "# Netscape HTTP Cookie File\n.bandcamp.com\tTRUE\t/\tTRUE\t0\tclient_id\tabc\n\
             #HttpOnly_bandcamp.com\tFALSE\t/\tTRUE\t0\tsession\txyz\n.example.com\tTRUE\t/\tTRUE\t0\tother\tno\n",
        )
        .unwrap();
        let settings = BandcampSettings {
            cookies_file: Some(file),
            ..Default::default()
        };
        assert_eq!(
            load_cookies(&settings, None).unwrap(),
            [("client_id".into(), "abc".into()), ("session".into(), "xyz".into())]
        );
    }

    #[test]
    fn entities_are_unescaped() {
        assert_eq!(
            unescape("{&quot;a&quot;: &#39;x&#x27; &amp; &lt;b&gt; &bogus; &}"),
            "{\"a\": 'x' & <b> &bogus; &}"
        );
    }

    #[test]
    fn unescapes_next_to_letters_of_any_alphabet() {
        for (text, want) in [
            ("{&quot;title&quot;:&quot;Avancé&quot;}", r#"{"title":"Avancé"}"#),
            ("R&amp;B Größe & Ünal", "R&B Größe & Ünal"),
            ("A &amp; БГ група &#1041;&#x411;", "A & БГ група ББ"),
            ("&ééééééé;", "&ééééééé;"),
        ] {
            assert_eq!(unescape(text), want);
        }
    }
}
