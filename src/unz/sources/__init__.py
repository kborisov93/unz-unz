"""Source fetchers: read online lists into SourceTracks."""

from __future__ import annotations

from urllib.parse import urlparse

from unz.models import SourceKind
from unz.sources.base import Fetcher, FetchResult, SourceError, SourceTrack

__all__ = ["Fetcher", "FetchResult", "SourceError", "SourceTrack", "detect_kind", "get_fetcher"]


def detect_kind(url: str) -> SourceKind:
    host = (urlparse(url).hostname or "").lower().removeprefix("www.").removeprefix("m.")
    if host in ("youtube.com", "music.youtube.com", "youtu.be"):
        return SourceKind.youtube
    if host in ("soundcloud.com", "on.soundcloud.com"):
        return SourceKind.soundcloud
    if host.endswith("bandcamp.com"):
        return SourceKind.bandcamp_wishlist
    raise SourceError(f"don't know how to read {url} (supported: YouTube, SoundCloud, Bandcamp)")


def get_fetcher(kind: SourceKind) -> Fetcher:
    if kind is SourceKind.youtube:
        from unz.sources.youtube import YouTubeFetcher

        return YouTubeFetcher()
    if kind is SourceKind.soundcloud:
        from unz.sources.soundcloud import SoundCloudFetcher

        return SoundCloudFetcher()
    if kind is SourceKind.bandcamp_wishlist:
        from unz.config import get_settings
        from unz.sources.bandcamp import BandcampFetcher

        return BandcampFetcher(get_settings().bandcamp)
    raise SourceError(f"no fetcher for {kind}")
