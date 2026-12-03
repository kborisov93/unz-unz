import struct
from datetime import timedelta
from pathlib import Path

import pytest
from mutagen.flac import FLAC

from unz.config import Settings
from unz.db import Database
from unz.models import (
    Candidate,
    Download,
    DownloadState,
    LibraryFile,
    Source,
    SourceItem,
    SourceKind,
    Track,
    TrackStatus,
    utcnow,
)
from unz.pipeline import Pipeline, SearchBudgetExhausted
from unz.slskd import SearchFile, SearchResponse, SlskdError, Transfer


def minimal_flac() -> bytes:
    """'fLaC' + a STREAMINFO block: enough for mutagen to read and write tags."""
    info = struct.pack(">HH", 4096, 4096) + b"\x00\x00\x00" + b"\x00\x00\x00"
    # 44100 Hz (20 bits), 2 channels-1 (3 bits), 16 bps-1 (5 bits), 0 total samples (36 bits)
    packed = (44100 << 44) | (1 << 41) | (15 << 36) | 0
    info += packed.to_bytes(8, "big") + b"\x00" * 16
    return b"fLaC" + bytes([0x80, 0, 0, len(info)]) + info


def resp(user: str, filename: str, ext: str = "flac", length: int = 300, slot: bool = True, **kw) -> SearchResponse:
    f = SearchFile(filename=filename, size=1000, extension=ext, bit_depth=16 if ext == "flac" else None,
                   bit_rate=320 if ext == "mp3" else None, length=length)
    return SearchResponse(username=user, files=[f], has_free_upload_slot=slot, queue_length=0, upload_speed=2_000_000, **kw)


class FakeSlskd:
    def __init__(self, results: dict[str, list[SearchResponse]]):
        self.results = results
        self.searches: list[str] = []
        self.enqueued: list[tuple[str, str]] = []
        self.cancelled: list[str] = []
        self.transfers: list[Transfer] = []
        self.fail_enqueue_for: set[str] = set()

    async def search(self, q, **kw):
        self.searches.append(q)
        return self.results.get(q, [])

    async def enqueue_download(self, username, files):
        if username in self.fail_enqueue_for:
            raise SlskdError("peer offline")
        self.enqueued += [(username, f) for f, _ in files]

    async def downloads(self, username=None):
        return list(self.transfers)

    async def cancel_download(self, username, transfer_id, remove=False):
        self.cancelled.append(transfer_id)
        self.transfers = [t for t in self.transfers if t.id != transfer_id]

    def set_state(self, username: str, filename: str, state: str, pct: float = 0, tid: str = "t1"):
        self.transfers = [t for t in self.transfers if t.filename != filename]
        self.transfers.append(Transfer(id=tid, username=username, filename=filename, size=1000, state=state,
                                       percent_complete=pct, requested_at=utcnow()))


@pytest.fixture
def env(tmp_path):
    settings = Settings(
        db_path=tmp_path / "unz.db",
        library_dir=tmp_path / "library",
        slskd={"downloads_dir": tmp_path / "downloads"},
        search={"min_gap_s": 0, "daily_cap": 100},
    )
    db = Database(settings.db_path)
    with db.session() as s:
        t = Track(key="artist|song|", artist="Artist", title="Song", duration_s=300)
        s.add(t)
        s.flush()
        track_id = t.id
    return settings, db, track_id, tmp_path


GOOD = "@@a\\Music\\Artist - Album\\01 - Artist - Song.flac"
SECOND = "@@b\\Music\\Album\\Artist - Song.mp3"
REMIX = "@@c\\Music\\Artist - Song (Other Remix).flac"


async def test_search_download_import(env):
    settings, db, tid, tmp = env
    fake = FakeSlskd({"artist song": [resp("alice", GOOD), resp("bob", SECOND, "mp3"), resp("carol", REMIX)]})
    p = Pipeline(db, fake, settings)

    assert await p.search_track(tid) is TrackStatus.matched
    with db.session() as s:
        cands = s.query(Candidate).filter_by(track_id=tid).all()
        assert {c.username for c in cands if c.reject_reason is None} == {"alice", "bob"}
        assert any(c.username == "carol" and "remix" in c.reject_reason for c in cands)

    assert await p.start_downloads() == 1
    assert fake.enqueued == [("alice", GOOD)]

    fake.set_state("alice", GOOD, "InProgress", 40)
    r = await p.poll_downloads()
    assert r.active == 1
    with db.session() as s:
        assert s.query(Download).one().state is DownloadState.in_progress

    # slskd writes <downloads>/<remote folder>/<name>
    src = tmp / "downloads" / "Artist - Album" / "01 - Artist - Song.flac"
    src.parent.mkdir(parents=True)
    src.write_bytes(minimal_flac())
    fake.set_state("alice", GOOD, "Completed, Succeeded", 100)
    r = await p.poll_downloads()
    assert r.imported == 1
    with db.session() as s:
        t = s.get(Track, tid)
        assert t.status is TrackStatus.imported
        dest = Path(t.local_path)
    assert dest == tmp / "library" / "Artist - Song.flac"
    assert dest.exists() and not src.exists() and not src.parent.exists()
    tags = FLAC(dest)
    assert tags["artist"] == ["Artist"] and tags["unz_track_id"] == [str(tid)]
    assert fake.cancelled == ["t1"]  # removed from slskd's list
    with db.session() as s:  # what the file is and where it came from
        t = s.get(Track, tid)
        assert (t.file_format, t.file_bit_depth, t.file_sample_rate) == ("flac", 16, 44100)
        assert (t.soulseek_user, t.soulseek_path) == ("alice", GOOD) and t.imported_at is not None
        assert s.query(LibraryFile).filter_by(path=str(dest.resolve())).one().key == "artist|song|"


async def test_import_into_source_folder_and_playlist(env):
    settings, db, tid, tmp = env
    with db.session() as s:
        src = Source(kind=SourceKind.youtube, url="https://youtube.com/playlist?list=A", name="Warm: ups", folder="Warmups/2026")
        s.add(src)
        s.add(SourceItem(source=src, track_id=tid, external_id="v1", source_url="https://y/v1", position=0))
    fake = FakeSlskd({"artist song": [resp("alice", GOOD)]})
    p = Pipeline(db, fake, settings)
    await p.search_track(tid)
    await p.start_downloads()
    f = tmp / "downloads" / "Artist - Album" / "01 - Artist - Song.flac"
    f.parent.mkdir(parents=True)
    f.write_bytes(minimal_flac())
    fake.set_state("alice", GOOD, "Completed, Succeeded", 100)
    await p.tick()
    dest = tmp / "library" / "Warmups" / "2026" / "Artist - Song.flac"
    assert dest.exists()
    m3u = (tmp / "library" / "_playlists" / "Warm- ups.m3u8").read_text()
    assert m3u.splitlines()[-1] == "../Warmups/2026/Artist - Song.flac"


async def test_failed_download_moves_to_next_candidate(env):
    settings, db, tid, tmp = env
    fake = FakeSlskd({"artist song": [resp("alice", GOOD), resp("bob", SECOND, "mp3")]})
    p = Pipeline(db, fake, settings)
    await p.search_track(tid)
    await p.start_downloads()

    fake.set_state("alice", GOOD, "Completed, Rejected")
    r = await p.poll_downloads()
    assert r.failed == 1
    with db.session() as s:
        assert s.get(Track, tid).status is TrackStatus.matched
    await p.start_downloads()
    assert fake.enqueued[-1] == ("bob", SECOND)

    # second one fails too -> nothing left -> failed with back-off
    fake.set_state("bob", SECOND, "Completed, Errored", tid="t2")
    await p.poll_downloads()
    with db.session() as s:
        t = s.get(Track, tid)
        assert t.status is TrackStatus.failed and t.next_attempt_at > utcnow()
    assert p.due_track_ids() == []


async def test_enqueue_error_tries_next(env):
    settings, db, tid, _ = env
    fake = FakeSlskd({"artist song": [resp("alice", GOOD), resp("bob", SECOND, "mp3")]})
    fake.fail_enqueue_for = {"alice"}
    p = Pipeline(db, fake, settings)
    await p.search_track(tid)
    assert await p.start_downloads() == 1
    assert fake.enqueued == [("bob", SECOND)]


async def test_queued_too_long_is_cancelled(env):
    settings, db, tid, _ = env
    fake = FakeSlskd({"artist song": [resp("alice", GOOD), resp("bob", SECOND, "mp3")]})
    p = Pipeline(db, fake, settings)
    await p.search_track(tid)
    await p.start_downloads()
    fake.set_state("alice", GOOD, "Queued, Remotely")
    with db.session() as s:
        d = s.query(Download).one()
        d.last_progress_at = utcnow() - timedelta(minutes=settings.download.queue_timeout_min + 1)
    r = await p.poll_downloads()
    assert r.failed == 1 and fake.cancelled == ["t1"]


async def test_not_found_backs_off_and_retries_later(env):
    settings, db, tid, _ = env
    with db.session() as s:
        s.get(Track, tid).title = "Longer Title"
    fake = FakeSlskd({})
    p = Pipeline(db, fake, settings)
    assert await p.search_track(tid) is TrackStatus.not_found
    assert fake.searches == ["artist longer title", "longer title"]
    assert p.due_track_ids() == []
    with db.session() as s:
        s.get(Track, tid).next_attempt_at = utcnow() - timedelta(seconds=1)
    assert p.due_track_ids() == [tid]


async def test_low_score_goes_to_review(env):
    settings, db, tid, _ = env
    # right file but 15s longer and only from a slow peer with no free slot -> below auto threshold
    r = resp("slowpoke", SECOND, "mp3", length=315, slot=False)
    r.upload_speed = 1000
    r.queue_length = 500
    fake = FakeSlskd({"artist song": [r]})
    p = Pipeline(db, fake, settings)
    assert await p.search_track(tid) is TrackStatus.needs_review
    assert await p.start_downloads() == 0


async def test_daily_cap(env):
    settings, db, tid, _ = env
    settings.search.daily_cap = 1
    with db.session() as s:
        s.get(Track, tid).title = "Longer Title"
    fake = FakeSlskd({})
    p = Pipeline(db, fake, settings)
    with pytest.raises(SearchBudgetExhausted):
        await p.search_track(tid)  # first query allowed, second hits the cap
    assert fake.searches == ["artist longer title"]
    with db.session() as s:
        assert s.get(Track, tid).status is TrackStatus.new  # not stuck in "searching"
    assert p.seconds_until_search_allowed() is None
