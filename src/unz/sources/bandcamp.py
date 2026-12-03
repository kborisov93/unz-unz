"""Bandcamp wishlist, read with your own browser's cookies.

bandcamp.com shows scripts a JavaScript challenge. A browser that passed it holds
cookies that let later requests through, so we reuse those cookies (from a
cookies.txt export or straight from the browser profile) and a browser-like
TLS fingerprint (curl_cffi).

Flow: wishlist page -> #pagedata blob (fan_id, first items, paging token)
-> POST /api/fancollection/1/wishlist_items for the rest. Albums are expanded
into tracks from the album page's data-tralbum JSON; tracks of an album seen
before are not fetched again.
"""

from __future__ import annotations

import html
import http.cookiejar
import json
import logging
import re
import time
from typing import Any, Protocol

from unz.config import BandcampSettings
from unz.sources.base import FetchResult, SourceError, SourceTrack

log = logging.getLogger(__name__)

API = "https://bandcamp.com/api/fancollection/1/wishlist_items"
PAGEDATA_RE = re.compile(r'id="pagedata"[^>]*\sdata-blob="([^"]*)"')
TRALBUM_RE = re.compile(r'\sdata-tralbum="([^"]*)"')
TITLE_RE = re.compile(r"<title>([^<]*)</title>", re.I)


class Http(Protocol):
    def get_text(self, url: str) -> str: ...
    def post_json(self, url: str, body: dict[str, Any]) -> dict[str, Any]: ...


class BrowserHttp:
    """curl_cffi session that looks like Chrome and carries the user's bandcamp cookies."""

    def __init__(self, settings: BandcampSettings, delay_s: float = 0.5):
        from curl_cffi import requests

        self._s = requests.Session(impersonate="chrome")
        if settings.user_agent:
            self._s.headers["User-Agent"] = settings.user_agent
        jar = load_cookies(settings)
        for c in jar:
            if c.domain.lstrip(".").endswith("bandcamp.com"):
                self._s.cookies.set(c.name, c.value or "", domain=c.domain, path=c.path)
        self._delay = delay_s
        self._last = 0.0

    def _wait(self) -> None:
        gap = time.monotonic() - self._last
        if gap < self._delay:
            time.sleep(self._delay - gap)
        self._last = time.monotonic()

    def get_text(self, url: str) -> str:
        self._wait()
        r = self._s.get(url, timeout=30)
        if r.status_code >= 400:
            raise SourceError(f"bandcamp GET {url} -> {r.status_code}")
        return r.text

    def post_json(self, url: str, body: dict[str, Any]) -> dict[str, Any]:
        self._wait()
        r = self._s.post(url, json=body, timeout=30)
        if r.status_code >= 400:
            raise SourceError(f"bandcamp POST {url} -> {r.status_code}")
        try:
            return r.json()
        except ValueError as e:
            raise SourceError(f"bandcamp API returned non-JSON (challenge?): {r.text[:120]!r}") from e


def load_cookies(settings: BandcampSettings) -> http.cookiejar.CookieJar:
    if settings.cookies_file:
        jar = http.cookiejar.MozillaCookieJar(str(settings.cookies_file))
        try:
            jar.load(ignore_discard=True, ignore_expires=True)
        except (OSError, http.cookiejar.LoadError) as e:
            raise SourceError(f"cannot read bandcamp cookies file {settings.cookies_file}: {e}") from e
        return jar
    if settings.cookies_from_browser:
        from yt_dlp.cookies import extract_cookies_from_browser

        browser, _, profile = settings.cookies_from_browser.partition(":")
        try:
            return extract_cookies_from_browser(browser, profile or None)
        except Exception as e:  # yt-dlp raises assorted errors for missing/locked profiles
            raise SourceError(f"cannot read cookies from {settings.cookies_from_browser}: {e}") from e
    raise SourceError(
        "Bandcamp needs your browser cookies: set [bandcamp] cookies_file or cookies_from_browser "
        "in config.toml (see config.example.toml)"
    )


def _check_challenge(page: str, url: str) -> None:
    m = TITLE_RE.search(page)
    if m and "challenge" in m.group(1).lower():
        raise SourceError(
            f"Bandcamp served its bot challenge for {url}; the cookies did not get through. "
            "Open bandcamp.com in your browser, re-export the cookies, and set [bandcamp] user_agent "
            "to that browser's User-Agent"
        )


def parse_pagedata(page: str) -> dict[str, Any]:
    m = PAGEDATA_RE.search(page)
    if not m:
        raise SourceError("no #pagedata on the Bandcamp wishlist page (layout changed?)")
    return json.loads(html.unescape(m.group(1)))


def parse_tralbum(page: str) -> dict[str, Any]:
    m = TRALBUM_RE.search(page)
    if not m:
        raise SourceError("no data-tralbum on the Bandcamp album page")
    return json.loads(html.unescape(m.group(1)))


def _art(item: dict[str, Any]) -> str | None:
    art_id = item.get("item_art_id") or item.get("art_id")
    return f"https://f4.bcbits.com/img/a{art_id}_10.jpg" if art_id else item.get("item_art_url")


def _item_meta(it: dict[str, Any], **extra: Any) -> dict[str, Any]:
    meta = {
        "platform": "bandcamp",
        "band": it.get("band_name"),
        "band_url": it.get("band_url"),
        "item_type": it.get("item_type") or it.get("tralbum_type"),
        "item_title": it.get("item_title"),
        "item_url": it.get("item_url"),
        "tralbum_id": it.get("tralbum_id") or it.get("item_id"),
        "label": it.get("label"),
        "genre_id": it.get("genre_id"),
        "added": it.get("added"),
        "released": it.get("release_date"),
        **extra,
    }
    return {k: v for k, v in meta.items() if v not in (None, "", [])}


class BandcampFetcher:
    def __init__(self, settings: BandcampSettings, http_client: Http | None = None):
        self._settings = settings
        self._http = http_client

    @property
    def http(self) -> Http:
        if self._http is None:
            self._http = BrowserHttp(self._settings)
        return self._http

    def wishlist_items(self, url: str) -> tuple[str | None, list[dict[str, Any]]]:
        page = self.http.get_text(url)
        _check_challenge(page, url)
        blob = parse_pagedata(page)
        fan = blob.get("fan_data") or {}
        fan_id = fan.get("fan_id")
        if not fan_id:
            raise SourceError("Bandcamp page has no fan_id (wrong URL? expected bandcamp.com/<user>/wishlist)")

        cache = (blob.get("item_cache") or {}).get("wishlist") or {}
        meta = blob.get("wishlist_data") or {}
        items: dict[str, dict[str, Any]] = {}
        for it in cache.values():
            items[f"{it.get('tralbum_type')}{it.get('tralbum_id') or it.get('item_id')}"] = it
        token = meta.get("last_token")
        total = meta.get("item_count") or len(items)
        while token and len(items) < total:
            data = self.http.post_json(API, {"fan_id": fan_id, "older_than_token": token, "count": 100})
            batch = data.get("items") or []
            for it in batch:
                items[f"{it.get('tralbum_type')}{it.get('tralbum_id') or it.get('item_id')}"] = it
            token = data.get("last_token")
            if not batch or not data.get("more_available", True):
                break
        name = f"{fan.get('name') or fan.get('username') or 'Bandcamp'} (Bandcamp wishlist)"
        return name, list(items.values())

    def fetch(self, url: str, known_ids: set[str]) -> FetchResult:
        name, items = self.wishlist_items(url)
        out: list[SourceTrack] = []
        for it in items:
            band = it.get("band_name")
            is_album = it.get("tralbum_type") == "a" or it.get("item_type") == "album"
            tid = it.get("tralbum_id") or it.get("item_id")
            if not is_album:
                ext = f"t{tid}"
                out.append(
                    SourceTrack(
                        external_id=ext,
                        url=it.get("item_url"),
                        raw_title=f"{band} - {it.get('item_title')}" if band else it.get("item_title"),
                        artist_hint=band,
                        duration_s=it.get("featured_track_duration"),
                        artwork_url=_art(it),
                        meta=_item_meta(it, bandcamp_track_id=tid),
                    )
                )
                continue

            prefix = f"a{tid}:"
            known = sorted(k for k in known_ids if k.startswith(prefix))
            if known:  # album already expanded on an earlier sync
                out.extend(SourceTrack(external_id=k, url=it.get("item_url"), resolved=False) for k in known)
                continue
            out.extend(self._album_tracks(it, prefix))
        return FetchResult(name=name, items=out)

    def _album_tracks(self, it: dict[str, Any], prefix: str) -> list[SourceTrack]:
        url = it.get("item_url")
        try:
            page = self.http.get_text(url)
            _check_challenge(page, url)
            tralbum = parse_tralbum(page)
        except SourceError as e:
            log.warning("could not expand album %s: %s", url, e)
            # unresolved: the sync leaves it out and tries again next time
            return [SourceTrack(external_id=f"{prefix}?", url=url, resolved=False)]
        album_artist = tralbum.get("artist") or it.get("band_name")
        current = tralbum.get("current") or {}
        release = tralbum.get("album_release_date") or current.get("release_date")
        tracks = []
        for t in tralbum.get("trackinfo") or []:
            artist = t.get("artist") or album_artist
            title = t.get("title") or ""
            tracks.append(
                SourceTrack(
                    external_id=f"{prefix}{t.get('track_id') or t.get('id') or t.get('track_num')}",
                    url=(url.split("/album/")[0] + t["title_link"]) if t.get("title_link") and "/album/" in url else url,
                    # VA compilations often already put "Artist - Title" in the track title
                    raw_title=title if " - " in title and not t.get("artist") else f"{artist} - {title}",
                    artist_hint=artist,
                    duration_s=t.get("duration"),
                    artwork_url=_art(it),
                    meta=_item_meta(
                        it,
                        bandcamp_track_id=t.get("track_id") or t.get("id"),
                        album=it.get("item_title"),
                        album_artist=album_artist,
                        track_number=t.get("track_num"),
                        release_date=release,
                    ),
                )
            )
        return tracks
