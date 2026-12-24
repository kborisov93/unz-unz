//! Spotify playlists and albums, read from Spotify's public embed page (the
//! player websites put on their pages). No account, app or login is needed, so
//! it works for anyone; the price is that the page lists at most the first 100
//! tracks of a list, and only public lists (not your Liked Songs).
//!
//! Spotify's own Web API would list everything, but since 2026 it needs each
//! user to have Premium and their own developer app, which is a lot to ask.

use std::collections::HashSet;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use regex::Regex;
use serde_json::{Map, Value, json};

use crate::sources::{FetchResult, Fetcher, SourceTrack};

/// The most an embed page lists.
pub const EMBED_LIMIT: usize = 100;

static NEXT_DATA: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?s)<script id="__NEXT_DATA__" type="application/json">(.*?)</script>"#).unwrap());
static LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:spotify\.com/(?:intl-[a-z-]+/)?(?:embed/)?|spotify:)(playlist|album)[/:]([A-Za-z0-9]+)").unwrap()
});

/// ("playlist" or "album", id) from any Spotify link or URI.
pub fn list_of(url: &str) -> Option<(&str, &str)> {
    let caps = LINK.captures(url)?;
    Some((caps.get(1)?.as_str(), caps.get(2)?.as_str()))
}

pub struct SpotifyFetcher {
    agent: ureq::Agent,
}

impl Default for SpotifyFetcher {
    fn default() -> Self {
        SpotifyFetcher {
            agent: ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(30)))
                .build()
                .into(),
        }
    }
}

impl Fetcher for SpotifyFetcher {
    fn fetch(&self, url: &str, _known: &HashSet<String>) -> Result<FetchResult> {
        let Some((kind, id)) = list_of(url) else {
            bail!("not a Spotify playlist or album link: {url}");
        };
        let page = format!("https://open.spotify.com/embed/{kind}/{id}");
        let html = self
            .agent
            .get(&page)
            // the page is made for browsers
            .header(
                "User-Agent",
                "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0",
            )
            .header("Accept-Language", "en")
            .call()
            .with_context(|| format!("reading {page}"))?
            .body_mut()
            .with_config()
            .limit(20 << 20)
            .read_to_string()?;
        parse(&html)
    }
}

/// The list in an embed page.
pub fn parse(html: &str) -> Result<FetchResult> {
    let data = NEXT_DATA
        .captures(html)
        .context("Spotify's page has changed (no list data found); is the list public?")?;
    let data: Value = serde_json::from_str(&data[1])?;
    let entity = &data["props"]["pageProps"]["state"]["data"]["entity"];
    let Some(list) = entity["trackList"].as_array() else {
        bail!("Spotify's page has no tracks (is the list public?)");
    };
    let album_artist = (entity["type"] == "album").then(|| clean(entity["subtitle"].as_str().unwrap_or_default()));
    let mut items = Vec::new();
    for t in list {
        let Some(id) = t["uri"].as_str().and_then(|u| u.strip_prefix("spotify:track:")) else {
            continue; // podcast episodes and the like
        };
        let title = version_in_brackets(t["title"].as_str().unwrap_or_default().trim());
        let title = title.as_str();
        let artists = clean(t["subtitle"].as_str().unwrap_or_default());
        let artists = if artists.is_empty() {
            album_artist.clone().unwrap_or_default()
        } else {
            artists
        };
        if title.is_empty() {
            continue;
        }
        let mut meta = Map::new();
        meta.insert("spotify_id".into(), json!(id));
        items.push(SourceTrack {
            external_id: id.to_owned(),
            url: Some(format!("https://open.spotify.com/track/{id}")),
            raw_title: Some(if artists.is_empty() {
                title.to_owned()
            } else {
                format!("{artists} - {title}")
            }),
            artist_hint: (!artists.is_empty()).then_some(artists),
            duration_s: t["duration"].as_f64().map(|ms| ms / 1000.0),
            resolved: true,
            meta,
            ..Default::default()
        });
    }
    let name = entity["name"].as_str().or(entity["title"].as_str()).map(str::to_owned);
    if items.len() >= EMBED_LIMIT {
        log::info!(
            "Spotify {}: only the first {EMBED_LIMIT} tracks can be read",
            name.as_deref().unwrap_or("list")
        );
    }
    Ok(FetchResult {
        name,
        items,
        partial: false,
    })
}

/// Spotify writes versions after a dash ("Track - Extended Mix", "Song - 2009
/// Remaster"); the title parser expects them in brackets, as everywhere else.
fn version_in_brackets(title: &str) -> String {
    match title.rsplit_once(" - ") {
        Some((name, version)) if crate::normalize::MIX_RE.is_match(version) => format!("{name} ({version})"),
        _ => title.to_owned(),
    }
}

/// "A,\u{a0}B" → "A, B".
fn clean(artists: &str) -> String {
    artists
        .split(',')
        .map(|a| a.replace('\u{a0}', " ").trim().to_owned())
        .filter(|a| !a.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_links_and_uris() {
        assert_eq!(
            list_of("https://open.spotify.com/playlist/37i9dQZF1DX4UtSsGT1Sbe?si=abc"),
            Some(("playlist", "37i9dQZF1DX4UtSsGT1Sbe"))
        );
        assert_eq!(
            list_of("https://open.spotify.com/intl-de/album/4aawyAB9vmqN3uQ7FjRGTy"),
            Some(("album", "4aawyAB9vmqN3uQ7FjRGTy"))
        );
        assert_eq!(list_of("spotify:playlist:abc123"), Some(("playlist", "abc123")));
        assert_eq!(list_of("https://open.spotify.com/track/abc"), None);
    }

    #[test]
    fn reads_the_tracks_of_an_embed_page() {
        let data = json!({"props": {"pageProps": {"state": {"data": {"entity": {
            "type": "playlist", "name": "Warehouse",
            "trackList": [
                {"uri": "spotify:track:aaa", "title": "Lowfield (Extended Mix)",
                 "subtitle": "Kesta,\u{a0}Fen Moss", "duration": 401000},
                {"uri": "spotify:episode:zzz", "title": "A podcast", "subtitle": "Someone", "duration": 1},
                {"uri": "spotify:track:bbb", "title": "Orrin Vale - Fenland Dub", "subtitle": "Kesta", "duration": 300500},
                {"uri": "spotify:track:ccc", "title": "Night - Day", "subtitle": "Kesta", "duration": 200000},
            ]
        }}}}}});
        let html = format!(r#"<html><script id="__NEXT_DATA__" type="application/json">{data}</script></html>"#);
        let got = parse(&html).unwrap();
        assert_eq!(got.name.as_deref(), Some("Warehouse"));
        assert_eq!(got.items.len(), 3);
        assert_eq!(
            got.items[1].raw_title.as_deref(),
            Some("Kesta - Orrin Vale (Fenland Dub)")
        );
        assert_eq!(
            got.items[2].raw_title.as_deref(),
            Some("Kesta - Night - Day"),
            "not a version: kept"
        );
        let first = &got.items[0];
        assert_eq!(first.external_id, "aaa");
        assert_eq!(
            first.raw_title.as_deref(),
            Some("Kesta, Fen Moss - Lowfield (Extended Mix)")
        );
        assert_eq!(first.artist_hint.as_deref(), Some("Kesta, Fen Moss"));
        assert_eq!(first.duration_s, Some(401.0));
    }

    #[test]
    fn says_when_the_page_has_no_list() {
        assert!(parse("<html>nothing</html>").is_err());
    }
}
