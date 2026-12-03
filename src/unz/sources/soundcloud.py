"""SoundCloud likes, sets (playlists) or a single track.

The flat listing of likes only has id/url/title, so new items are resolved one
by one for uploader, metadata artist and duration. Known items are skipped.
"""

from __future__ import annotations

from unz.sources import ytdlp
from unz.sources.base import FetchResult, SourceTrack


class SoundCloudFetcher:
    def fetch(self, url: str, known_ids: set[str]) -> FetchResult:
        info = ytdlp.list_url(url)
        listed = [e for e in ytdlp.entries(info) if e.get("id")]
        to_resolve = [e["url"] for e in listed if str(e["id"]) not in known_ids and e.get("url")]
        full = ytdlp.resolve(to_resolve)

        items = []
        for e in listed:
            ext_id = str(e["id"])
            d = full.get(e.get("url") or "")
            if ext_id in known_ids or d is None:
                items.append(
                    SourceTrack(
                        external_id=ext_id,
                        url=e.get("url"),
                        raw_title=e.get("title"),
                        uploader=e.get("uploader"),
                        duration_s=e.get("duration"),
                        resolved=ext_id in known_ids or bool(e.get("uploader")),
                        meta={} if ext_id in known_ids else ytdlp.pick_meta(e, platform="soundcloud", soundcloud_id=ext_id),
                    )
                )
                continue
            items.append(
                SourceTrack(
                    external_id=ext_id,
                    url=d.get("webpage_url") or e.get("url"),
                    raw_title=d.get("title"),
                    uploader=d.get("uploader"),
                    # unprocessed info has "artists" (list); "artist" only appears after processing
                    artist_hint=d.get("artist") or ", ".join(d.get("artists") or []) or None,
                    duration_s=d.get("duration"),
                    artwork_url=ytdlp.best_thumbnail(d),
                    meta=ytdlp.pick_meta(d, platform="soundcloud", soundcloud_id=ext_id),
                )
            )
        return FetchResult(name=info.get("title"), items=items)
