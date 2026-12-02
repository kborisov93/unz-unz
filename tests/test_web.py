import json

import pytest
from fastapi.testclient import TestClient

from unz.config import Settings
from unz.models import Candidate, Source, SourceItem, SourceKind, Track, TrackStatus
from unz.web.app import create_app


@pytest.fixture
def client(tmp_path):
    settings = Settings(db_path=tmp_path / "unz.db", library_dir=tmp_path / "lib", slskd={"api_key": "x"})
    app = create_app(settings, start_worker=False)
    with TestClient(app) as c:
        db = app.state.db
        with db.session() as s:
            src = Source(kind=SourceKind.soundcloud, url="https://soundcloud.com/me/likes", name="My likes")
            t = Track(key="a|s|", artist="Artist", title="Song", mix="X Remix", duration_s=300,
                      status=TrackStatus.needs_review, error="best match scored 70")
            s.add_all([src, t])
            s.flush()
            s.add(SourceItem(source=src, track=t, external_id="1", source_url="https://sc/1", raw_title="Artist - Song (X Remix)"))
            s.add(Candidate(track_id=t.id, query="artist song x", username="peer", filename="@@a\\Music\\Artist - Song (X Remix).mp3",
                            size=10_000_000, ext="mp3", bitrate=320, length_s=310, peer_free_slot=True, peer_queue=0,
                            peer_speed=100_000, score=70, score_detail=json.dumps({"title": 1.0, "length_diff_s": 10})))
            s.add(Candidate(track_id=t.id, query="artist song x", username="peer2", filename="x\\Artist - Song.mp3",
                            size=1, ext="mp3", bitrate=128, score=0, reject_reason="mp3 128 kbps is below 320"))
        c.track_id = t.id
        c.db = db
        yield c


def test_pages_render(client):
    for url in ("/", "/live", "/tracks", "/tracks?status=needs_review", "/tracks?q=song", "/sources", f"/tracks/{client.track_id}"):
        r = client.get(url)
        assert r.status_code == 200, url
    page = client.get(f"/tracks/{client.track_id}").text
    assert "Artist - Song (X Remix).mp3" in page and "below 320" in page and "My likes" in page
    assert client.get("/tracks/9999").status_code == 404


def test_actions(client):
    tid = client.track_id
    client.post(f"/tracks/{tid}/ignore")
    with client.db.session() as s:
        assert s.get(Track, tid).status is TrackStatus.ignored
    client.post(f"/tracks/{tid}/retry", data={"query": "custom words"})
    with client.db.session() as s:
        t = s.get(Track, tid)
        assert t.status is TrackStatus.new and t.search_override == "custom words"
    client.post(f"/tracks/{tid}/edit", data={"artist": "A2", "title": "T2", "mix": ""})
    with client.db.session() as s:
        t = s.get(Track, tid)
        assert (t.artist, t.title, t.mix) == ("A2", "T2", None)


def test_add_source(client):
    r = client.post("/sources", data={"url": "https://example.com/x"}, follow_redirects=False)
    assert r.status_code == 303 and "error" in r.headers["location"]
    client.post("/sources", data={"url": "https://www.youtube.com/playlist?list=PL1"})
    with client.db.session() as s:
        assert s.query(Source).filter_by(kind=SourceKind.youtube).count() == 1
