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


def test_listen_file_and_force(client, tmp_path):
    from test_pipeline import minimal_flac

    f = tmp_path / "lib" / "Artist - Song.flac"
    f.parent.mkdir(parents=True, exist_ok=True)
    f.write_bytes(minimal_flac() + b"\0" * 1000)
    tid = client.track_id
    assert client.get(f"/tracks/{tid}/audio").status_code == 404  # nothing local yet
    with client.db.session() as s:
        t = s.get(Track, tid)
        t.status, t.local_path, t.file_format, t.file_bit_depth = TrackStatus.in_library, str(f), "flac", 16
    r = client.get(f"/tracks/{tid}/audio", headers={"Range": "bytes=0-3"})
    assert r.status_code == 206 and r.content == b"fLaC" and r.headers["content-type"] == "audio/flac"
    page = client.get(f"/tracks/{tid}").text
    assert "w.soundcloud.com/player/?url=https%3A%2F%2Fsc%2F1" in page  # the platform's player
    assert f"/tracks/{tid}/audio" in page and "Download anyway" in page and "16-bit" in page
    assert "▶" in client.get("/tracks").text

    client.post(f"/tracks/{tid}/force")
    with client.db.session() as s:
        t = s.get(Track, tid)
        assert t.force_download and t.status is TrackStatus.new and t.local_path is None
    # only the track's own file is ever served
    assert client.get(f"/tracks/{tid}/audio").status_code == 404


def test_embed_urls():
    from unz.web.app import embed_url

    yt = SourceItem(external_id="abc123", source_url="https://www.youtube.com/watch?v=abc123", meta="{}")
    assert embed_url(yt, SourceKind.youtube) == "https://www.youtube-nocookie.com/embed/abc123?autoplay=1"
    bc = SourceItem(external_id="a222:7", source_url="https://x.bandcamp.com/track/y", meta=None)
    assert "EmbeddedPlayer/track=7/" in embed_url(bc, SourceKind.bandcamp_wishlist)
    bc_single = SourceItem(external_id="t111", source_url="https://x.bandcamp.com/track/y", meta=None)
    assert "track=111/" in embed_url(bc_single, SourceKind.bandcamp_wishlist)


def test_settings_page(client, tmp_path):
    assert client.get("/settings").status_code == 200
    music = tmp_path / "music"
    r = client.post("/settings", data={"library_dir": str(music), "scan_dirs": "/a\n\n/b ", "lossless_formats": ["flac", "wav"],
                                      "skip_existing": "true", "auto_threshold": "90", "review_threshold": "50"})
    assert r.status_code == 200 and "Saved" in r.text and music.is_dir()
    page = client.get("/settings").text
    assert str(music) in page and "/a\n/b" in page
    from unz.settings_store import effective

    eff = effective(client.db, client.app.state.settings)
    assert eff.match.lossless_formats == ["flac", "wav"] and not eff.match.accept_mp3_320 and eff.match.auto_threshold == 90
    assert not eff.library.write_playlists and eff.library.skip_existing

    bad = client.post("/settings", data={"library_dir": str(music), "auto_threshold": "90", "review_threshold": "50"})
    assert "accept at least one format" in bad.text


def test_source_folder(client):
    with client.db.session() as s:
        sid = s.query(Source).one().id
    client.post(f"/sources/{sid}/folder", data={"folder": " Warmups "})
    with client.db.session() as s:
        assert s.get(Source, sid).folder == "Warmups"
    assert "Warmups" in client.get("/sources").text


def test_setup_page_saves_account_and_restarts(client, tmp_path):
    class FakeManager:
        status, message, warning, progress, ready, managed = "needs_setup", "", "", 0.0, False, True
        restarts = 0

        async def restart(self):
            FakeManager.restarts += 1

    client.app.state.manager = FakeManager()
    r = client.get("/", follow_redirects=False)
    assert r.status_code == 303 and r.headers["location"] == "/setup"
    assert "enter your Soulseek account" in client.get("/slskd/status").text
    assert str(tmp_path / "lib") in client.get("/setup").text  # a chosen folder is kept

    lib = tmp_path / "Music" / "unz"
    r = client.post("/setup", data={"username": "someone", "password": "pw", "library_dir": str(lib)})
    assert r.status_code == 200 and lib.is_dir() and FakeManager.restarts == 1
    from unz.settings_store import effective

    eff = effective(client.db, client.app.state.settings)
    assert (eff.soulseek.username, eff.soulseek.password, eff.library_dir) == ("someone", "pw", lib)
    client.post("/setup", data={"username": "someone", "password": ""})  # empty password keeps the saved one
    assert effective(client.db, client.app.state.settings).soulseek.password == "pw"

    client.app.state.manager.status, client.app.state.manager.ready = "running", True
    assert client.get("/slskd/status").text.strip() == ""


def test_pause_sync_and_downloads_are_separate_and_kept(client):
    from unz.settings_store import effective

    client.post("/worker/pause?what=sync")
    w = effective(client.db, client.app.state.settings).worker
    assert w.sync_paused and not w.downloads_paused and client.app.state.worker.sync_paused
    client.app.state.worker.running = True
    live = client.get("/live").text
    assert "syncing paused" in live and "Resume syncing" in live and "Pause downloading" in live
    assert "Syncing is paused for all sources" in client.get("/sources").text
    client.post("/worker/pause?what=downloads")
    client.post("/worker/pause?what=sync")
    w = effective(client.db, client.app.state.settings).worker
    assert not w.sync_paused and w.downloads_paused
    assert client.post("/worker/pause?what=bogus").status_code == 400

    with client.db.session() as s:
        sid = s.query(Source).one().id
    client.post(f"/sources/{sid}/toggle")
    page = client.get("/sources").text
    assert "Resume sync" in page and "paused" in page
