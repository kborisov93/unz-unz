"""YouTube playlists (or a single video). The flat listing already has title, channel and duration."""

from __future__ import annotations

from unz.sources import ytdlp
from unz.sources.base import FetchResult, SourceTrack


class YouTubeFetcher:
    def fetch(self, url: str, known_ids: set[str]) -> FetchResult:
        info = ytdlp.list_url(url)
        items = []
        for e in ytdlp.entries(info):
            if not e.get("id") or e.get("title") in ("[Private video]", "[Deleted video]"):
                continue
            items.append(
                SourceTrack(
                    external_id=e["id"],
                    url=e.get("webpage_url") or f"https://www.youtube.com/watch?v={e['id']}",
                    raw_title=e.get("track") or e.get("title"),
                    uploader=e.get("channel") or e.get("uploader"),
                    artist_hint=e.get("artist") or ", ".join(e.get("artists") or []) or None,
                    duration_s=e.get("duration"),
                    artwork_url=ytdlp.best_thumbnail(e),
                    meta=ytdlp.pick_meta(e, platform="youtube", video_id=e["id"]),
                )
            )
        return FetchResult(name=info.get("title"), items=items)
