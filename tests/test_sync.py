from sqlalchemy import select

from unz.db import Database
from unz.models import Source, SourceItem, SourceKind, Track, TrackStatus
from unz.sources import FetchResult, SourceTrack
from unz.sync import sync_source


class FakeFetcher:
    def __init__(self, items: list[SourceTrack], name: str = "My list"):
        self.items, self.name = items, name
        self.known_seen: set[str] | None = None

    def fetch(self, url: str, known_ids: set[str]) -> FetchResult:
        self.known_seen = known_ids
        return FetchResult(
            name=self.name,
            items=[
                SourceTrack(i.external_id, i.url, resolved=False) if i.external_id in known_ids else i
                for i in self.items
            ],
        )


def st(ext_id: str, title: str, uploader: str = "Uploader", duration: float = 300) -> SourceTrack:
    return SourceTrack(ext_id, f"https://x/{ext_id}", raw_title=title, uploader=uploader, duration_s=duration)


def test_sync_creates_dedupes_ignores_sets_and_tracks_removals(tmp_path):
    db = Database(tmp_path / "unz.db")
    with db.session() as s:
        yt = Source(kind=SourceKind.youtube, url="https://youtube.com/playlist?list=A")
        sc = Source(kind=SourceKind.soundcloud, url="https://soundcloud.com/me/likes")
        s.add_all([yt, sc])
        s.flush()

        r = sync_source(s, yt, FakeFetcher([
            st("y1", "Tomo Rell - Coldwater (KESTA Edit) [Free DL]"),
            st("y2", "Some DJ live at Somewhere", duration=3600),
        ]))
        assert (r.new_items, r.new_tracks, r.skipped_sets) == (2, 2, 1)
        assert yt.name == "My list"

        # same track via another source: new item, no new track
        r = sync_source(s, sc, FakeFetcher([st("s1", "Premiere: Tomo Rell — Coldwater (KESTA Edit)", "label")]))
        assert (r.new_items, r.new_tracks) == (1, 0)

        tracks = {t.title: t for t in s.scalars(select(Track))}
        assert tracks["Coldwater"].status is TrackStatus.new
        assert tracks["Coldwater"].mix == "KESTA Edit"
        assert len(tracks["Coldwater"].items) == 2
        assert tracks["Some DJ live at Somewhere"].status is TrackStatus.ignored

        # y2 removed from the playlist, y1 still there and passed as known
        f = FakeFetcher([st("y1", "Tomo Rell - Coldwater (KESTA Edit)")])
        r = sync_source(s, yt, f)
        assert f.known_seen == {"y1", "y2"}
        assert (r.new_items, r.removed) == (0, 1)
        removed = s.scalar(select(SourceItem).where(SourceItem.external_id == "y2"))
        assert removed.removed_at is not None

        # and back again
        r = sync_source(s, yt, FakeFetcher([st("y1", "x"), st("y2", "x")]))
        assert (r.reappeared, r.removed) == (1, 0)


def test_unresolved_new_items_are_retried_later(tmp_path):
    db = Database(tmp_path / "unz.db")
    with db.session() as s:
        src = Source(kind=SourceKind.soundcloud, url="https://soundcloud.com/me/likes")
        s.add(src)
        s.flush()
        r = sync_source(s, src, FakeFetcher([SourceTrack("s9", "https://x/s9", resolved=False)]))
        assert (r.unresolved, r.new_items) == (1, 0)
        assert s.scalar(select(SourceItem)) is None
