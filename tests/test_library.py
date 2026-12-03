import sqlite3

from mutagen.flac import FLAC

from unz.config import Settings
from unz.db import Database
from unz.library_index import LibraryMatcher, read_audio, scan
from unz.models import LibraryFile, Source, SourceItem, SourceKind, Track, TrackStatus
from unz.pipeline import Pipeline
from unz.playlists import write_all
from unz.settings_store import effective, save

from test_pipeline import minimal_flac


def flac(path, **tags):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(minimal_flac())
    if tags:
        f = FLAC(path)
        for k, v in tags.items():
            f[k] = v
        f.save()
    return path


def test_read_audio(tmp_path):
    info = read_audio(flac(tmp_path / "x.flac", artist="Kesta", title="Lowfield", label="Frostline"))
    assert (info.codec, info.bit_depth, info.sample_rate) == ("flac", 16, 44100)
    assert info.artist == "Kesta" and info.tags["label"] == "Frostline"


def test_scan_is_incremental_and_forgets_deleted_files(tmp_path):
    db = Database(tmp_path / "unz.db")
    lib, extra = tmp_path / "lib", tmp_path / "collection"
    a = flac(lib / "whatever.flac", artist="Kesta", title="Lowfield (Fen Moss Remix)")
    flac(extra / "sub" / "Tomo Rell - Coldwater.flac")  # no tags: parsed from the name
    (extra / "cover.jpg").write_bytes(b"x")

    r = scan(db, [lib, extra])
    assert (r.files, r.added) == (2, 2)
    with db.session() as s:
        keys = {f.key for f in s.query(LibraryFile)}
    assert keys == {"kesta|lowfield|fen moss remix", "tomo rell|coldwater|"}

    r = scan(db, [lib, extra])
    assert (r.added, r.updated, r.removed) == (0, 0, 0)

    a.unlink()
    assert scan(db, [lib, extra]).removed == 1
    # an unmounted folder does not wipe its files from the index
    r = scan(db, [lib, extra / "gone"])
    assert r.missing_dirs and r.removed == 0


def test_matcher_exact_fuzzy_mix_and_length(tmp_path):
    db = Database(tmp_path / "unz.db")
    flac(tmp_path / "lib" / "a.flac", artist="Kesta", title="Lowfield (Original Mix)")
    flac(tmp_path / "lib" / "b.flac", artist="Mara Lindqvist & Pell Marrow", title="Slowburn (Extended Mix)")
    scan(db, [tmp_path / "lib"])
    with db.session() as s:
        m = LibraryMatcher(s)
        assert m.find("Kesta", "Lowfield", None, None)  # "Original Mix" is no mix
        assert m.find("KESTA", "Lowfield", None, 300)
        assert not m.find("Kesta", "Lowfield", "Fen Moss Remix", None)
        assert m.find("Mara Lindqvist", "Slowburn", None, None)  # extended == original, other artist listed
        assert not m.find("Mara Lindqvist", "Slowbern", "Someone Remix", None)
        assert not m.find("Someone Else", "Slowburn", None, None)


def test_tracks_already_in_library_are_skipped(tmp_path):
    settings = Settings(db_path=tmp_path / "unz.db", library_dir=tmp_path / "lib", library={"scan_dirs": [tmp_path / "coll"]})
    db = Database(settings.db_path)
    flac(tmp_path / "coll" / "Kesta - Lowfield.flac")
    scan(db, settings.library.dirs(settings.library_dir))
    with db.session() as s:
        have = Track(key="kesta|lowfield|", artist="Kesta", title="Lowfield")
        want = Track(key="kesta|other|", artist="Kesta", title="Other")
        forced = Track(key="kesta|lowfield|x", artist="Kesta", title="Lowfield", force_download=True)
        s.add_all([have, want, forced])
    p = Pipeline(db, None, settings)  # type: ignore[arg-type]
    assert p.mark_in_library() == 1
    assert p.mark_in_library() == 0  # nothing changed: nothing re-checked
    with db.session() as s:
        t = s.query(Track).filter_by(title="Lowfield", force_download=False).one()
        assert t.status is TrackStatus.in_library and t.local_path.endswith("Kesta - Lowfield.flac")
        assert s.query(Track).filter_by(title="Other").one().status is TrackStatus.new
    with db.session() as s:
        assert all(s.get(Track, i).status is TrackStatus.new for i in p.due_track_ids())

    settings.library.skip_existing = False
    assert Pipeline(db, None, settings).mark_in_library() == 0  # type: ignore[arg-type]


def test_playlists_follow_source_order(tmp_path):
    db = Database(tmp_path / "unz.db")
    lib = tmp_path / "lib"
    f1, f2 = flac(lib / "A - One.flac"), flac(tmp_path / "elsewhere" / "B - Two.flac")
    with db.session() as s:
        src = Source(kind=SourceKind.soundcloud, url="u", name="Likes")
        t1 = Track(key="a|one|", artist="A", title="One", local_path=str(f1), status=TrackStatus.imported, duration_s=61)
        t2 = Track(key="b|two|", artist="B", title="Two", local_path=str(f2), status=TrackStatus.in_library)
        t3 = Track(key="c|three|", artist="C", title="Three")  # not downloaded: left out
        s.add_all([src, t1, t2, t3])
        s.add_all([
            SourceItem(source=src, track=t1, external_id="1", position=2),
            SourceItem(source=src, track=t2, external_id="2", position=0),
            SourceItem(source=src, track=t3, external_id="3", position=1),
        ])
    [(path, n)] = write_all(db, lib)
    assert n == 2
    assert path.read_text().splitlines() == [
        "#EXTM3U", "#PLAYLIST:Likes",
        "#EXTINF:-1,B - Two", "../../elsewhere/B - Two.flac",
        "#EXTINF:61,A - One", "../A - One.flac",
    ]


def test_dashboard_settings_override_config(tmp_path):
    base = Settings(db_path=tmp_path / "unz.db", library_dir=tmp_path / "lib")
    db = Database(base.db_path)
    assert effective(db, base) is base
    save(db, {"library_dir": str(tmp_path / "music"), "match.lossless_formats": ["flac"], "library.scan_dirs": ["/x"]})
    eff = effective(db, base)
    assert eff.library_dir == tmp_path / "music" and eff.match.lossless_formats == ["flac"]
    assert eff.library.scan_dirs[0].as_posix() == "/x" and eff.match.auto_threshold == base.match.auto_threshold


def test_old_database_gets_new_columns(tmp_path):
    path = tmp_path / "old.db"
    con = sqlite3.connect(path)
    con.execute("CREATE TABLE tracks (id INTEGER PRIMARY KEY, key VARCHAR, artist VARCHAR, title VARCHAR, mix VARCHAR,"
                " duration_s FLOAT, artwork_url VARCHAR, kind VARCHAR, status VARCHAR, error VARCHAR, attempts INTEGER,"
                " next_attempt_at DATETIME, search_override VARCHAR, local_path VARCHAR, created_at DATETIME, updated_at DATETIME)")
    con.execute("INSERT INTO tracks (key, artist, title, kind, status, attempts) VALUES ('a|b|', 'A', 'B', 'track', 'imported', 0)")
    con.commit()
    con.close()
    db = Database(path)
    with db.session() as s:
        t = s.query(Track).one()
        assert t.force_download is False and t.file_format is None and t.status is TrackStatus.imported
