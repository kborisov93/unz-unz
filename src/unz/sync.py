"""Sync a source's current list into the database."""

from __future__ import annotations

import json
from dataclasses import dataclass

from sqlalchemy import select
from sqlalchemy.orm import Session

from unz.models import Source, SourceItem, Track, TrackStatus, utcnow
from unz.normalize import parse
from unz.sources import Fetcher, get_fetcher


@dataclass
class SyncResult:
    source: str
    listed: int = 0
    new_items: int = 0
    new_tracks: int = 0
    skipped_sets: int = 0
    reappeared: int = 0
    removed: int = 0
    unresolved: int = 0  # new items whose details could not be fetched; retried next sync


def sync_source(session: Session, source: Source, fetcher: Fetcher | None = None, settings=None) -> SyncResult:  # noqa: ANN001
    fetcher = fetcher or get_fetcher(source.kind, settings.bandcamp if settings is not None else None)
    existing = {i.external_id: i for i in source.items}
    # items synced before metadata was kept are fetched in full once more, to fill it in
    fetched = fetcher.fetch(source.url, {k for k, i in existing.items() if i.meta is not None})
    if fetched.name and not source.name:
        source.name = fetched.name

    res = SyncResult(source=source.name or source.url, listed=len(fetched.items))
    seen: set[str] = set()
    for position, st in enumerate(fetched.items):
        seen.add(st.external_id)
        item = existing.get(st.external_id)
        if item is not None:
            item.position = position
            if st.resolved and st.raw_title:
                item.meta = json.dumps(st.meta, default=str)
                item.source_url = st.url or item.source_url
            if item.removed_at is not None:
                item.removed_at = None
                res.reappeared += 1
            continue
        if not st.resolved or not st.raw_title:
            res.unresolved += 1
            continue

        p = parse(st.raw_title, uploader=st.uploader, artist_hint=st.artist_hint, duration_s=st.duration_s)
        track = session.scalar(select(Track).where(Track.key == p.key))
        if track is None:
            is_track = p.kind == "track"
            track = Track(
                key=p.key,
                artist=p.artist,
                title=p.title,
                mix=p.mix,
                duration_s=st.duration_s,
                artwork_url=st.artwork_url,
                kind=p.kind,
                status=TrackStatus.new if is_track else TrackStatus.ignored,
                error=None if is_track else p.reason,
            )
            session.add(track)
            res.new_tracks += 1
            if not is_track:
                res.skipped_sets += 1
        session.add(
            SourceItem(
                source=source,
                track=track,
                external_id=st.external_id,
                source_url=st.url,
                raw_title=st.raw_title,
                position=position,
                meta=json.dumps(st.meta, default=str),
            )
        )
        res.new_items += 1

    now = utcnow()
    for ext_id, item in existing.items():
        if ext_id not in seen and item.removed_at is None:
            item.removed_at = now
            res.removed += 1
    source.last_synced_at = now
    return res


@dataclass
class SourceOutcome:
    source_id: int
    label: str
    result: SyncResult | None = None
    error: str | None = None


def sync_all(db, source_id: int | None = None, settings=None) -> list[SourceOutcome]:  # noqa: ANN001
    """Sync every enabled source (or one), each in its own transaction."""
    from unz.sources import SourceError

    with db.session() as s:
        q = select(Source.id).where(Source.enabled.is_(True)).order_by(Source.id)
        if source_id is not None:
            q = select(Source.id).where(Source.id == source_id)
        ids = list(s.scalars(q))
    out = []
    for sid in ids:
        with db.session() as s:
            src = s.get(Source, sid)
            label = src.name or src.url
            try:
                res = sync_source(s, src, settings=settings)
                out.append(SourceOutcome(sid, res.source, result=res))
            except SourceError as e:
                s.rollback()
                out.append(SourceOutcome(sid, label, error=str(e)))
    return out
