//! Reading online lists: YouTube playlists and SoundCloud likes and sets, through
//! the yt-dlp program. Nothing is downloaded; yt-dlp only describes the lists.
//! Bandcamp wishlists and Spotify playlists have their own modules.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use crate::config::BandcampSettings;
use crate::models::SourceKind;

/// One entry of an online list, as the source shows it (before title parsing).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SourceTrack {
    pub external_id: String,
    pub url: Option<String>,
    pub raw_title: Option<String>,
    pub uploader: Option<String>,
    /// The artist from the source's metadata, if it has one.
    pub artist_hint: Option<String>,
    pub duration_s: Option<f64>,
    pub artwork_url: Option<String>,
    /// `false`: listed only by id (already known, details not fetched).
    pub resolved: bool,
    /// Whatever else the source says: channel, genre, release date, label, ids...
    pub meta: Map<String, Value>,
}

#[derive(Debug, Clone, Default)]
pub struct FetchResult {
    pub name: Option<String>,
    pub items: Vec<SourceTrack>,
    /// Something went wrong halfway: tracks may be missing from `items` that are
    /// still on the list.
    pub partial: bool,
}

/// Reads a list. Items whose id is in `known_ids` may come back unresolved: the
/// caller already has them and only needs to know they're still listed.
/// Items come in the list's own order.
pub trait Fetcher {
    fn fetch(&self, url: &str, known_ids: &HashSet<String>) -> Result<FetchResult>;
}

/// Which kind of source a link is.
///
/// Only web links (and Spotify's `spotify:` ones): a link goes to yt-dlp, so
/// text like `--exec=... ://youtube.com` must not pass for one.
pub fn detect_kind(url: &str) -> Result<SourceKind> {
    let scheme = url.split_once("://").map(|(scheme, _)| scheme.to_ascii_lowercase());
    let web = matches!(scheme.as_deref(), Some("http" | "https") | None);
    if !web || url.starts_with('-') || url.contains(char::is_whitespace) {
        bail!("{url} is not a web link (it should start with https://)");
    }
    let host = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let host = host.rsplit_once('@').map_or(host, |(_, h)| h); // user@host
    let host = host.split(':').next().unwrap_or("").to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let host = host.strip_prefix("m.").unwrap_or(host);
    match host {
        "youtube.com" | "music.youtube.com" | "youtu.be" => Ok(SourceKind::Youtube),
        "soundcloud.com" | "on.soundcloud.com" => Ok(SourceKind::Soundcloud),
        h if h == "bandcamp.com" || h.ends_with(".bandcamp.com") => Ok(SourceKind::BandcampWishlist),
        "open.spotify.com" | "play.spotify.com" | "spotify.link" => Ok(SourceKind::Spotify),
        _ if url.starts_with("spotify:") => Ok(SourceKind::Spotify),
        _ => bail!("don't know how to read {url} (supported: YouTube, SoundCloud, Bandcamp, Spotify)"),
    }
}

/// The fetcher for a kind of source.
pub fn fetcher_for(kind: SourceKind, yt_dlp: &YtDlp, bandcamp: &BandcampSettings) -> Result<Box<dyn Fetcher>> {
    match kind {
        SourceKind::Youtube => Ok(Box::new(YouTubeFetcher { yt_dlp: yt_dlp.clone() })),
        SourceKind::Soundcloud => Ok(Box::new(SoundCloudFetcher { yt_dlp: yt_dlp.clone() })),
        SourceKind::BandcampWishlist => {
            let http = crate::bandcamp::UreqHttp::new(bandcamp, Some(yt_dlp))?;
            Ok(Box::new(crate::bandcamp::BandcampFetcher::new(Box::new(http))))
        }
        SourceKind::Spotify => Ok(Box::new(crate::spotify::SpotifyFetcher::default())),
    }
}

// ------------------------------------------------------------------ yt-dlp

/// The yt-dlp program.
#[derive(Debug, Clone)]
pub struct YtDlp {
    pub program: PathBuf,
}

/// Where the app keeps the programs it downloads itself.
const BIN_DIR: &str = "data/bin";
const YT_DLP_RELEASES: &str = "https://github.com/yt-dlp/yt-dlp/releases/latest/download";
/// How often our own copy of yt-dlp updates itself; the sites change often.
const UPDATE_EVERY: Duration = Duration::from_secs(7 * 24 * 3600);

impl YtDlp {
    fn file_name() -> &'static str {
        if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" }
    }

    /// Our own copy (in data/bin), or one on the PATH.
    pub fn find() -> Result<YtDlp> {
        let name = Self::file_name();
        let mut places: Vec<PathBuf> = vec![Path::new(BIN_DIR).join(name)];
        if let Some(path) = std::env::var_os("PATH") {
            places.extend(std::env::split_paths(&path).map(|dir| dir.join(name)));
        }
        match places.into_iter().find(|p| p.is_file()) {
            Some(program) => Ok(YtDlp { program }),
            None => bail!("yt-dlp was not found; install it (https://github.com/yt-dlp/yt-dlp) or put it in {BIN_DIR}"),
        }
    }

    /// Like `find`, but downloads yt-dlp into data/bin if there is none, and keeps
    /// that copy up to date (weekly).
    pub fn ensure() -> Result<YtDlp> {
        let own = Path::new(BIN_DIR).join(Self::file_name());
        if let Ok(found) = Self::find() {
            if found.program == own {
                found.update_if_old();
            }
            return Ok(found);
        }
        let asset = match (std::env::consts::OS, std::env::consts::ARCH) {
            ("linux", "x86_64") => "yt-dlp_linux",
            ("linux", "aarch64") => "yt-dlp_linux_aarch64",
            ("macos", _) => "yt-dlp_macos",
            ("windows", _) => "yt-dlp.exe",
            (os, arch) => bail!("no ready-made yt-dlp for {os}/{arch}; install it and put it on the PATH"),
        };
        log::info!("downloading yt-dlp (about 35 MB; only once)");
        std::fs::create_dir_all(BIN_DIR)?;
        let part = own.with_extension("part");
        download(&format!("{YT_DLP_RELEASES}/{asset}"), &part).context("could not download yt-dlp")?;
        // the release lists each file's checksum; its own updates (`-U`) check themselves
        let sums = std::env::temp_dir().join(format!("unz-yt-dlp-sums-{}", std::process::id()));
        let checked = download(&format!("{YT_DLP_RELEASES}/SHA2-256SUMS"), &sums)
            .and_then(|()| Ok(std::fs::read_to_string(&sums)?))
            .and_then(|text| published_sha256(&text, asset).context("the release lists no checksum for it"))
            .and_then(|sha| crate::check_download(&part, &sha));
        let _ = std::fs::remove_file(&sums);
        if let Err(e) = checked {
            let _ = std::fs::remove_file(&part);
            return Err(e.context("yt-dlp could not be checked, so it was not installed"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755))?;
        }
        std::fs::rename(&part, &own)?;
        log::info!("yt-dlp is ready");
        Ok(YtDlp { program: own })
    }

    /// `yt-dlp -U` once a week; failures are only logged (the old copy still works).
    fn update_if_old(&self) {
        let age = std::fs::metadata(&self.program)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok());
        if age.is_none_or(|age| age < UPDATE_EVERY) {
            return;
        }
        match crate::command(&self.program)
            .args(["--update", "--quiet", "--no-warnings"])
            .output()
        {
            Ok(out) if out.status.success() => log::info!("yt-dlp is up to date"),
            Ok(out) => log::warn!(
                "updating yt-dlp failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            Err(e) => log::warn!("updating yt-dlp failed: {e}"),
        }
        // an up-to-date copy isn't rewritten: mark it checked, to ask again in a week
        if let Ok(file) = std::fs::File::options().append(true).open(&self.program) {
            file.set_modified(std::time::SystemTime::now()).ok();
        }
    }

    /// Runs yt-dlp with `options` on `url` and parses the JSON it prints; also
    /// says whether it finished without errors. The link comes after `--`, so
    /// it's never read as an option.
    fn json(&self, options: &[&str], url: &str) -> Result<(Value, bool)> {
        let out = crate::command(&self.program)
            .args(["--dump-single-json", "--skip-download", "--quiet", "--no-warnings"])
            .args(options)
            .args(["--", url])
            .output()
            .with_context(|| format!("running {}", self.program.display()))?;
        read_answer(out.status.success(), &out.stdout, &out.stderr)
    }

    /// A flat listing: a playlist's entries (id, url, title, sometimes more), or a
    /// single item. The second value is false when yt-dlp ran into an error on the
    /// way, so entries may be missing.
    pub fn list(&self, url: &str) -> Result<(Value, bool)> {
        self.json(&["--flat-playlist", "--ignore-errors"], url)
            .with_context(|| format!("could not read {url}"))
    }

    /// Full details of single items, six at a time. Failed items map to `None`.
    pub fn resolve(&self, urls: &[String]) -> HashMap<String, Option<Value>> {
        let mut out = HashMap::new();
        for chunk in urls.chunks(6) {
            // scoped threads may borrow `self` and `chunk`: they're joined before the scope ends
            thread::scope(|scope| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|url| scope.spawn(move || (url.clone(), self.json(&["--no-playlist"], url))))
                    .collect();
                for handle in handles {
                    let (url, result) = handle.join().expect("a resolve thread panicked");
                    let info = result
                        .map(|(info, _)| info)
                        .map_err(|e| log::warn!("could not resolve {url}: {e:#}"))
                        .ok();
                    out.insert(url, info);
                }
            });
        }
        out
    }
}

/// yt-dlp's answer, and whether it finished without errors.
///
/// With `--ignore-errors` it prints `null` for a link it couldn't read (offline,
/// a private list). That must be an error: read as a list, it has no entries, and
/// every track of the source would count as removed.
fn read_answer(success: bool, stdout: &[u8], stderr: &[u8]) -> Result<(Value, bool)> {
    let info = if stdout.trim_ascii().is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(stdout).context("yt-dlp printed something other than JSON")?
    };
    if info.is_null() {
        let err = String::from_utf8_lossy(stderr);
        let last = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no details");
        bail!("{last}");
    }
    Ok((info, success))
}

fn text(v: &Value, key: &str) -> Option<String> {
    match &v[key] {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn best_thumbnail(info: &Value) -> Option<String> {
    text(info, "thumbnail").or_else(|| info["thumbnails"].as_array()?.last().and_then(|t| text(t, "url")))
}

/// "artist", or the "artists" list joined with ", ".
fn artist_hint(info: &Value) -> Option<String> {
    text(info, "artist").or_else(|| {
        let names: Vec<&str> = info["artists"].as_array()?.iter().filter_map(Value::as_str).collect();
        (!names.is_empty()).then(|| names.join(", "))
    })
}

const META_KEYS: &[&str] = &[
    "channel",
    "channel_id",
    "channel_url",
    "uploader",
    "uploader_id",
    "uploader_url",
    "upload_date",
    "release_date",
    "release_year",
    "timestamp",
    "genre",
    "genres",
    "tags",
    "album",
    "label",
    "license",
    "track",
    "artist",
    "artists",
];

/// The useful, non-empty metadata fields of a yt-dlp description.
fn pick_meta(info: &Value, extra: &[(&str, Value)]) -> Map<String, Value> {
    let empty = |v: &Value| match v {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    };
    let mut out = Map::new();
    for key in META_KEYS {
        if !empty(&info[*key]) {
            out.insert(key.to_string(), info[*key].clone());
        }
    }
    for (key, value) in extra {
        if !value.is_null() {
            out.insert(key.to_string(), value.clone());
        }
    }
    out
}

/// A playlist's entries, or the item itself.
fn entries(info: &Value) -> Vec<&Value> {
    match info["_type"].as_str() {
        Some("playlist" | "multi_video") => info["entries"]
            .as_array()
            .map(|e| e.iter().filter(|x| !x.is_null()).collect())
            .unwrap_or_default(),
        _ => vec![info],
    }
}

/// YouTube playlists (or a single video). The flat listing already has title, channel and duration.
pub struct YouTubeFetcher {
    pub yt_dlp: YtDlp,
}

impl Fetcher for YouTubeFetcher {
    fn fetch(&self, url: &str, _known: &HashSet<String>) -> Result<FetchResult> {
        let (info, complete) = self.yt_dlp.list(url)?;
        Ok(FetchResult {
            partial: !complete,
            ..youtube_items(&info)
        })
    }
}

pub fn youtube_items(info: &Value) -> FetchResult {
    let mut items = Vec::new();
    for e in entries(info) {
        let Some(id) = text(e, "id") else { continue };
        if matches!(e["title"].as_str(), Some("[Private video]" | "[Deleted video]")) {
            continue;
        }
        items.push(SourceTrack {
            url: text(e, "webpage_url").or_else(|| Some(format!("https://www.youtube.com/watch?v={id}"))),
            raw_title: text(e, "track").or_else(|| text(e, "title")),
            uploader: text(e, "channel").or_else(|| text(e, "uploader")),
            artist_hint: artist_hint(e),
            duration_s: e["duration"].as_f64(),
            artwork_url: best_thumbnail(e),
            resolved: true,
            meta: pick_meta(e, &[("platform", "youtube".into()), ("video_id", id.clone().into())]),
            external_id: id,
        });
    }
    FetchResult {
        name: text(info, "title"),
        items,
        partial: false,
    }
}

/// SoundCloud likes, sets (playlists) or a single track. The flat listing of
/// likes only has id, url and title, so new items are looked up one by one for
/// the uploader, artist and duration. Known items are skipped.
pub struct SoundCloudFetcher {
    pub yt_dlp: YtDlp,
}

impl Fetcher for SoundCloudFetcher {
    fn fetch(&self, url: &str, known: &HashSet<String>) -> Result<FetchResult> {
        let (info, complete) = self.yt_dlp.list(url)?;
        let to_resolve: Vec<String> = entries(&info)
            .into_iter()
            .filter(|e| text(e, "id").is_some_and(|id| !known.contains(&id)))
            .filter_map(|e| text(e, "url"))
            .collect();
        let full = self.yt_dlp.resolve(&to_resolve);
        Ok(FetchResult {
            partial: !complete,
            ..soundcloud_items(&info, known, &full)
        })
    }
}

pub fn soundcloud_items(info: &Value, known: &HashSet<String>, full: &HashMap<String, Option<Value>>) -> FetchResult {
    let mut items = Vec::new();
    for e in entries(info) {
        let Some(id) = text(e, "id") else { continue };
        let details = text(e, "url").and_then(|u| full.get(&u).cloned().flatten());
        let is_known = known.contains(&id);
        let item = match details {
            Some(d) if !is_known => SourceTrack {
                url: text(&d, "webpage_url").or_else(|| text(e, "url")),
                raw_title: text(&d, "title"),
                uploader: text(&d, "uploader"),
                artist_hint: artist_hint(&d),
                duration_s: d["duration"].as_f64(),
                artwork_url: best_thumbnail(&d),
                resolved: true,
                meta: pick_meta(
                    &d,
                    &[("platform", "soundcloud".into()), ("soundcloud_id", id.clone().into())],
                ),
                external_id: id,
            },
            _ => SourceTrack {
                url: text(e, "url"),
                raw_title: text(e, "title"),
                uploader: text(e, "uploader"),
                duration_s: e["duration"].as_f64(),
                resolved: is_known || text(e, "uploader").is_some(),
                meta: if is_known {
                    Map::new()
                } else {
                    pick_meta(
                        e,
                        &[("platform", "soundcloud".into()), ("soundcloud_id", id.clone().into())],
                    )
                },
                external_id: id,
                ..Default::default()
            },
        };
        items.push(item);
    }
    FetchResult {
        name: text(info, "title"),
        items,
        partial: false,
    }
}

/// The checksum of `file` in a list like yt-dlp's SHA2-256SUMS ("<hex>  <file>" lines).
fn published_sha256(list: &str, file: &str) -> Option<String> {
    list.lines().find_map(|line| {
        let (sha, name) = line.split_once(char::is_whitespace)?;
        (name.trim().trim_start_matches('*') == file).then(|| sha.to_owned())
    })
}

/// Downloads `url` to `dest` (programs, so up to 200 MB).
fn download(url: &str, dest: &Path) -> Result<()> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_recv_body(Some(Duration::from_secs(300)))
        .build()
        .into();
    let mut answer = agent.get(url).call()?;
    let mut reader = answer.body_mut().with_config().limit(200 << 20).reader();
    let mut file = std::fs::File::create(dest)?;
    std::io::copy(&mut reader, &mut file)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn finds_a_file_in_a_checksum_list() {
        let list = "4ecf  yt-dlp.exe\n57fb  yt-dlp_linux\n13bf  yt-dlp_linux_aarch64\n1f58 *yt-dlp_macos\n";
        assert_eq!(published_sha256(list, "yt-dlp_linux").as_deref(), Some("57fb"));
        assert_eq!(published_sha256(list, "yt-dlp_macos").as_deref(), Some("1f58"));
        assert_eq!(published_sha256(list, "yt-dlp"), None);
    }

    #[test]
    fn kinds_from_links() {
        assert_eq!(
            detect_kind("https://www.youtube.com/playlist?list=PL1").unwrap(),
            SourceKind::Youtube
        );
        assert_eq!(
            detect_kind("https://m.youtube.com/watch?v=x").unwrap(),
            SourceKind::Youtube
        );
        assert_eq!(detect_kind("https://youtu.be/x").unwrap(), SourceKind::Youtube);
        assert_eq!(
            detect_kind("https://soundcloud.com/someone/likes").unwrap(),
            SourceKind::Soundcloud
        );
        assert_eq!(
            detect_kind("https://bandcamp.com/someone/wishlist").unwrap(),
            SourceKind::BandcampWishlist
        );
        assert_eq!(
            detect_kind("https://label.bandcamp.com/album/x").unwrap(),
            SourceKind::BandcampWishlist
        );
        assert!(detect_kind("https://notbandcamp.com/x").is_err());
        assert!(detect_kind("https://example.com/youtube.com").is_err());
        // what goes to yt-dlp must be a link, not an option
        assert!(detect_kind("--exec=calc ://youtube.com/x").is_err());
        assert!(detect_kind("file://youtube.com/x").is_err());
        assert!(detect_kind("-youtube.com/x").is_err());
        assert!(detect_kind("https://youtube.com/x --exec=calc").is_err());
        assert_eq!(
            detect_kind("youtube.com/playlist?list=PL1").unwrap(),
            SourceKind::Youtube
        );
        assert_eq!(detect_kind("spotify:playlist:x").unwrap(), SourceKind::Spotify);
    }

    #[test]
    fn youtube_flat_listing() {
        let info = json!({
            "_type": "playlist", "title": "Warmups",
            "entries": [
                {"id": "v1", "title": "Kesta - Lowfield", "channel": "Kesta", "duration": 383.0,
                 "thumbnails": [{"url": "small"}, {"url": "big"}]},
                {"id": "v2", "title": "[Private video]"},
                {"id": "v3", "title": "x", "track": "Coldwater", "artists": ["Tomo Rell", "Kesta"], "upload_date": ""},
                null
            ]
        });
        let r = youtube_items(&info);
        assert_eq!(r.name.as_deref(), Some("Warmups"));
        assert_eq!(r.items.len(), 2);
        let a = &r.items[0];
        assert_eq!(a.url.as_deref(), Some("https://www.youtube.com/watch?v=v1"));
        assert_eq!(
            (a.uploader.as_deref(), a.duration_s, a.artwork_url.as_deref()),
            (Some("Kesta"), Some(383.0), Some("big"))
        );
        assert_eq!(a.meta["video_id"], "v1");
        let b = &r.items[1];
        assert_eq!(
            (b.raw_title.as_deref(), b.artist_hint.as_deref()),
            (Some("Coldwater"), Some("Tomo Rell, Kesta"))
        );
        assert!(!b.meta.contains_key("upload_date")); // empty values are left out
    }

    #[test]
    fn soundcloud_resolves_only_new_items() {
        let info = json!({"_type": "playlist", "title": "Likes", "entries": [
            {"id": 1, "url": "https://soundcloud.com/a/one", "title": "One"},
            {"id": 2, "url": "https://soundcloud.com/b/two", "title": "Two"},
            {"id": 3, "url": "https://soundcloud.com/c/three", "title": "Three"}
        ]});
        let known = HashSet::from(["1".to_string()]);
        let full = HashMap::from([
            (
                "https://soundcloud.com/b/two".to_string(),
                Some(json!({"title": "B - Two", "uploader": "B", "duration": 300, "artists": ["B"]})),
            ),
            ("https://soundcloud.com/c/three".to_string(), None),
        ]);
        let r = soundcloud_items(&info, &known, &full);
        assert_eq!(r.items.len(), 3);
        assert!(r.items[0].resolved && r.items[0].meta.is_empty()); // known: just "still listed"
        assert_eq!(r.items[1].raw_title.as_deref(), Some("B - Two"));
        assert_eq!(
            (r.items[1].artist_hint.as_deref(), r.items[1].duration_s),
            (Some("B"), Some(300.0))
        );
        assert!(!r.items[2].resolved); // failed to resolve: retried next sync
    }

    #[test]
    fn a_list_that_could_not_be_read_is_an_error_not_an_empty_list() {
        let stderr = b"WARNING: x\nERROR: [youtube:tab] PL0: Unable to download API page\n\n";
        for stdout in [&b"null\n"[..], b""] {
            let e = read_answer(false, stdout, stderr).unwrap_err();
            assert_eq!(e.to_string(), "ERROR: [youtube:tab] PL0: Unable to download API page");
        }
        // a list with an error halfway is used, but marked
        let (info, complete) = read_answer(false, br#"{"_type": "playlist", "entries": []}"#, stderr).unwrap();
        assert!(info.is_object() && !complete);
        assert!(read_answer(true, b"{}", b"").unwrap().1);
    }
}
