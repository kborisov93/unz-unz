import json
from pathlib import Path

import pytest

from unz.matcher import Formats, Want, build_queries, rank, score_file
from unz.slskd import SearchFile, SearchResponse

# Synthetic slskd search responses (invented artists) that mimic real share naming.
FIX = Path(__file__).parent / "fixtures" / "slskd"


def load(name: str) -> list[SearchResponse]:
    d = json.loads((FIX / f"{name}.json").read_text())
    return [SearchResponse.model_validate(r) for r in d["responses"]]


def peer(**kw) -> SearchResponse:
    return SearchResponse(username="p", files=[], has_free_upload_slot=True, queue_length=0, upload_speed=2_000_000, **kw)


def ok(want: Want, fixture: str):
    return [s for s in rank(want, load(fixture)) if s.ok]


def test_original_wanted_never_picks_a_remix():
    good = ok(Want("Kesta", "Lowfield", None, 383), "kesta_lowfield")
    assert len(good) >= 6
    for s in good:
        name = s.file.filename.lower()
        assert "remix" not in name and "fen" not in name, s.file.filename
    assert good[0].ext == "flac" and good[0].score >= 90
    # artist only in the folder name still counts; no artist anywhere does not
    names = [s.file.filename for s in good]
    assert any(n.endswith("02 - Lowfield (Original Mix).flac") for n in names)
    assert not any(n.endswith("\\02 Lowfield.mp3") for n in names)


def test_specific_remix_wanted():
    good = ok(Want("Kesta", "Lowfield", "Fen Moss Remix", 369), "kesta_lowfield")
    assert good and all("fen" in s.file.filename.lower() for s in good)
    assert good[0].ext == "flac"


def test_missing_edit_finds_nothing():
    assert not ok(Want("Kesta", "Lowfield", "Halvard Edit", 330), "kesta_lowfield")


def test_low_quality_and_other_formats_rejected():
    reasons = {s.reject for s in rank(Want("Kesta", "Lowfield", None, 383), load("kesta_lowfield")) if not s.ok}
    assert any("below 320" in r for r in reasons)
    assert any("opus" in r for r in reasons)
    assert any("aac" in r for r in reasons)  # .m4a at AAC bitrates
    assert not any("jpg" in (r or "") for r in reasons)  # non-audio files are skipped entirely


def test_length_mismatch_rejects():
    assert ok(Want("Simula", "Optimal Drift", None, 308), "simula_optimal_drift")
    assert not ok(Want("Simula", "Optimal Drift", None, 400), "simula_optimal_drift")


def test_edit_by_another_artist():
    good = ok(Want("Mara Lindqvist", "Slowburn", "Pell Marrow Edit", 616), "lindqvist_slowburn")
    assert good and all("pell marrow" in s.file.filename.lower() for s in good)


def test_original_pop_track_skips_remixes_but_allows_extended():
    good = ok(Want("Mara Lindqvist", "Slowburn", None, 195), "lindqvist_slowburn")
    names = " ".join(s.file.filename.lower() for s in good)
    assert "chemical" not in names and "pell marrow" not in names and "slow motion" not in names
    assert "extended mix" in names


@pytest.mark.parametrize(
    ("file", "reason"),
    [
        (SearchFile(filename="a\\Artist - Song.mp3", size=1, bit_rate=192, length=300), "below 320"),
        (SearchFile(filename="a\\Artist - Song.opus", size=1, length=300), "not accepted"),
        (SearchFile(filename="a\\Artist - Other Thing.flac", size=1, length=300), "title"),
        (SearchFile(filename="a\\Artist - Song (Someone Remix).flac", size=1, length=300), "remix"),
    ],
)
def test_rejections(file, reason):
    s = score_file(Want("Artist", "Song", None, 300), peer(), file)
    assert not s.ok and reason in s.reject


def test_mp3_320_and_lossless_formats_accepted_and_ranked():
    want = Want("Artist", "Song", None, 300)
    flac = score_file(want, peer(), SearchFile(filename="x\\Artist - Song.flac", size=1, bit_depth=16, length=300))
    mp3 = score_file(want, peer(), SearchFile(filename="x\\Artist - Song.mp3", size=1, bit_rate=320, length=300))
    assert flac.ok and mp3.ok and flac.score > mp3.score


def lossless(name: str, **kw) -> SearchFile:
    return SearchFile(filename=f"x\\Artist - Song.{name}", size=1, length=300, **kw)


def test_all_accepted_lossless_formats_score_the_same():
    want = Want("Artist", "Song", None, 300)
    files = [lossless("flac", bit_depth=16), lossless("aiff"), lossless("aif"), lossless("wav"),
             lossless("m4a", bit_depth=16), lossless("m4a", bit_rate=900)]
    scores = {score_file(want, peer(), f).score for f in files}
    assert len(scores) == 1 and scores.pop() > 0


def test_aac_m4a_ape_and_lossless_only():
    want = Want("Artist", "Song", None, 300)
    assert "aac" in score_file(want, peer(), lossless("m4a", bit_rate=256)).reject
    assert "not in the accepted" in score_file(want, peer(), lossless("ape")).reject
    assert score_file(want, peer(), lossless("ape"), Formats(lossless=frozenset({"flac", "ape"}))).ok
    only_flac = Formats(lossless=frozenset({"flac"}), mp3_320=False)
    assert not score_file(want, peer(), lossless("wav"), only_flac).ok
    assert "lossless only" in score_file(want, peer(), SearchFile(filename="x\\Artist - Song.mp3", size=1, bit_rate=320, length=300), only_flac).reject


def test_v0_only_when_enabled():
    f = SearchFile(filename="x\\Artist - Song.mp3", size=1, bit_rate=280, is_variable_bit_rate=True, length=300)
    want = Want("Artist", "Song", None, 300)
    assert not score_file(want, peer(), f).ok
    assert score_file(want, peer(), f, Formats(mp3_v0=True)).ok


def test_label_in_parentheses_does_not_block_match():
    f = SearchFile(filename="x\\Zell_-_Retro_EP_(GRYM03)-WEB-2024-TR\\04-zell_-_afterimage-tr.mp3",
                   size=1, bit_rate=320, length=376)
    s = score_file(Want("Zell", "Afterimage (Grey Moth)", None, 376), peer(), f)
    assert s.ok and s.score >= 85, s.detail


def test_queries():
    assert build_queries(Want("Tomo Rell", "Coldwater", "Kesta Edit")) == [
        "tomo rell coldwater kesta",
        "tomo rell coldwater",
        "coldwater kesta",
    ]
    assert build_queries(Want("Unknown Artist", "Merci Bien")) == ["merci bien"]
    assert build_queries(Want("A feat. B", "Song")) == ["a song"]
    assert build_queries(Want("X", "Y"), override="custom words") == ["custom words"]
    assert build_queries(Want("Zell", "Afterimage (Grey Moth)")) == [
        "zell afterimage grey moth",
        "zell afterimage",
        "afterimage grey moth",
    ]
