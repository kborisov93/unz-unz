"""Common types for source fetchers."""

from __future__ import annotations

from dataclasses import dataclass, field
from typing import Any, Protocol


class SourceError(RuntimeError):
    pass


@dataclass
class SourceTrack:
    """One entry of an online list, as the source shows it (before title parsing)."""

    external_id: str
    url: str | None
    raw_title: str | None = None
    uploader: str | None = None
    artist_hint: str | None = None  # metadata artist if the source has one
    duration_s: float | None = None
    artwork_url: str | None = None
    resolved: bool = True  # False: listed only by id (already known, details not fetched)
    # whatever else the source says about it: channel, genre, release date, album, label, ids...
    meta: dict[str, Any] = field(default_factory=dict)


@dataclass
class FetchResult:
    name: str | None
    items: list[SourceTrack] = field(default_factory=list)


class Fetcher(Protocol):
    def fetch(self, url: str, known_ids: set[str]) -> FetchResult:
        """Return every item currently in the list at `url`.

        Items whose external_id is in `known_ids` may be returned unresolved:
        the caller already has them and only needs to know they are still listed.
        Return items in the list's own order.
        """
        ...
