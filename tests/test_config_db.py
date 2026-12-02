from unz.config import Settings
from unz.db import Database
from unz.models import Source, SourceItem, SourceKind, Track, TrackStatus


def test_settings_toml_then_env_override(tmp_path, monkeypatch):
    cfg = tmp_path / "config.toml"
    cfg.write_text('library_dir = "/music"\n[slskd]\nurl = "http://x:5030"\napi_key = "from-file"\n')
    monkeypatch.setenv("UNZ_CONFIG", str(cfg))
    monkeypatch.setenv("UNZ_SLSKD__API_KEY", "from-env")

    s = Settings()
    assert str(s.library_dir) == "/music"
    assert s.slskd.url == "http://x:5030"
    assert s.slskd.api_key == "from-env"
    assert s.search.timeout_s == 15  # default


def test_db_roundtrip(tmp_path):
    db = Database(tmp_path / "unz.db")
    with db.session() as s:
        src = Source(kind=SourceKind.youtube, url="https://youtube.com/playlist?list=X")
        t = Track(key="artist|track|", artist="Artist", title="Track")
        s.add_all([src, t])
        s.flush()
        s.add(SourceItem(source=src, track=t, external_id="vid1"))

    with db.session() as s:
        t = s.query(Track).one()
        assert t.status is TrackStatus.new
        assert t.items[0].source.kind is SourceKind.youtube
