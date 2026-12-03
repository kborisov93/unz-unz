"""yt-dlp helpers shared by the YouTube and SoundCloud fetchers. Nothing is downloaded."""

from __future__ import annotations

import logging
from concurrent.futures import ThreadPoolExecutor
from typing import Any

from yt_dlp import YoutubeDL
from yt_dlp.utils import DownloadError

from unz.sources.base import SourceError

log = logging.getLogger(__name__)


class _QuietLogger:
    def debug(self, msg: str) -> None:
        pass

    def info(self, msg: str) -> None:
        pass

    def warning(self, msg: str) -> None:
        log.debug("yt-dlp: %s", msg)

    def error(self, msg: str) -> None:
        log.warning("yt-dlp: %s", msg)


def _opts(**extra: Any) -> dict[str, Any]:
    return {
        "quiet": True,
        "no_warnings": True,
        "skip_download": True,
        "logger": _QuietLogger(),
        **extra,
    }


def list_url(url: str) -> dict[str, Any]:
    """Flat listing: a playlist's entries (id/url/title, sometimes more) or a single item's info."""
    try:
        with YoutubeDL(_opts(extract_flat="in_playlist", ignoreerrors=True)) as ydl:
            info = ydl.extract_info(url, download=False)
    except DownloadError as e:
        raise SourceError(f"could not read {url}: {e}") from e
    if not info:
        raise SourceError(f"could not read {url}")
    return ydl.sanitize_info(info)


def resolve(urls: list[str], workers: int = 6) -> dict[str, dict[str, Any] | None]:
    """Full metadata for single items (no format selection). Failed items map to None."""

    def one(u: str) -> tuple[str, dict[str, Any] | None]:
        try:
            with YoutubeDL(_opts()) as ydl:
                info = ydl.extract_info(u, download=False, process=False)
                return u, ydl.sanitize_info(info) if info else None
        except DownloadError as e:
            log.warning("could not resolve %s: %s", u, e)
            return u, None

    if not urls:
        return {}
    with ThreadPoolExecutor(max_workers=workers) as pool:
        return dict(pool.map(one, urls))


def best_thumbnail(info: dict[str, Any]) -> str | None:
    if info.get("thumbnail"):
        return info["thumbnail"]
    thumbs = info.get("thumbnails") or []
    return thumbs[-1].get("url") if thumbs else None


META_KEYS = (
    "channel", "channel_id", "channel_url", "uploader", "uploader_id", "uploader_url",
    "upload_date", "release_date", "release_year", "timestamp", "genre", "genres", "tags",
    "album", "label", "license", "track", "artist", "artists",
)


def pick_meta(info: dict[str, Any], **extra: Any) -> dict[str, Any]:
    """The useful, non-empty metadata fields of a yt-dlp info dict."""
    out = {k: info[k] for k in META_KEYS if info.get(k) not in (None, "", [], {})}
    out.update({k: v for k, v in extra.items() if v is not None})
    return out


def entries(info: dict[str, Any]) -> list[dict[str, Any]]:
    if info.get("_type") in ("playlist", "multi_video"):
        return [e for e in info.get("entries") or [] if e]
    return [info]
