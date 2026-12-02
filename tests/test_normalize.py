import json
from pathlib import Path

import pytest

from unz.normalize import Parsed, fold, parse, track_key

# Invented artists and titles that mimic real-world upload naming.
FIXTURE = Path(__file__).parent / "fixtures" / "titles.json"


@pytest.mark.parametrize(
    ("raw", "uploader", "hint", "artist", "title", "mix"),
    [
        ("Premiere: Kesta — Lowfield [FRST013]", "Frostline Records", "Frostline， Kesta ", "Kesta", "Lowfield", None),
        ("Premiere: A1 - Mira Kaan & Tomo Rell - Undertow [FRST007]", "drumhaus", None,
         "Mira Kaan & Tomo Rell", "Undertow", None),
        ("[FREE DOWNLOAD] Velka Orbit - Glass Hours (HALVARD EDIT)", "HALVARD", None, "Velka Orbit", "Glass Hours", "HALVARD EDIT"),
        ("Tomo Rell - Coldwater (KESTA Edit) [Free DL]", "KESTA", None, "Tomo Rell", "Coldwater", "KESTA Edit"),
        ("Dusk Arcade - 1996 (Original Mix)[Frostline - FRST001]", "Frostline", "Dusk Arcade", "Dusk Arcade", "1996", None),
        ("Ilse Varga - Ember - Northdock - NDK1273", "Northdock", None, "Ilse Varga", "Ember", None),
        ("OP012 // Pell Marrow - Tunneler", "Of Courtyards", "Of Courtyards", "Pell Marrow", "Tunneler", None),
        ("░ | A1. Sorrel Vane - Something Kind", "S P A C E", "SORREL VANE", "Sorrel Vane", "Something Kind", None),
        ("Some Blog Exclusive: Wren Avalon - Gatehouse (Ostrava Rave Edit)FREE DL", "Some Blog", None,
         "Wren Avalon", "Gatehouse", "Ostrava Rave Edit"),
        ("Premiere : Lio Marsh - Universe C (ALTX003)", "Deepfield", "Deepfield", "Lio Marsh", "Universe C", None),
        ("Rusk Fenner - Frost flow [GRIMOIRE HEAVY EDIT FREE DL]", "GRIMOIRE", "GRIMOIRE", "Rusk Fenner", "Frost flow", "GRIMOIRE HEAVY EDIT"),
        ("Premiere: Nadia Ross ‘Mono’", "musicmag", "Nadia Ross", "Nadia Ross", "Mono", None),
        ("сутрин/вечер (Fieldwork Remix) [Contest Winner]", "Fieldwork", "Ana Petrova",
         "Ana Petrova", "сутрин/вечер", "Fieldwork Remix"),
        ("Kai Sato_Moonlit Parade(oren vale Remix)", "OREN VALE", None, "Kai Sato", "Moonlit Parade", "oren vale Remix"),
        ("N O C T U  R N E (demo)", "ARDEN", None, "ARDEN", "NOCTURNE", None),
        ("Lattice", "Brumal", None, "Brumal", "Lattice", None),
        ("Silence ( Get Out Of Here )", "Tarn", "Tarn", "Tarn", "Silence (Get Out Of Here)", None),
        ("Pulse Tape '98 (Free D/L)", "Odo Finch", "Odo Finch", "Odo Finch", "Pulse Tape '98", None),
        # YouTube
        ("Cobalt Season", "Veil Sato - Topic", None, "Veil Sato", "Cobalt Season", None),
        ("Mara Lindqvist - Slowburn (Official Video)", "Mara Lindqvist", None, "Mara Lindqvist", "Slowburn", None),
    ],
)
def test_parse(raw, uploader, hint, artist, title, mix):
    p = parse(raw, uploader=uploader, artist_hint=hint, duration_s=300)
    assert (p.artist, p.title, p.mix, p.kind) == (artist, title, mix, "track")


def test_long_uploads_are_sets():
    p = parse("Some Short Film", uploader="Some Band", duration_s=1338)
    assert p.kind == "set" and "22 min" in p.reason


def test_set_keywords_used_only_without_duration():
    assert parse("Rhea opening set @ Kesselhaus 11.05.2019", uploader="[кессель]").kind == "set"
    assert parse("Fantasy Isle 2014 Warmup Mix", uploader="Hardkore").kind == "set"


def test_release_detection():
    p = parse("DSKA003 | Dusk Arcade 'Signal' EP [Vinyl / Digital]", uploader="Dusk Kuts", duration_s=400)
    assert (p.artist, p.title, p.kind) == ("Dusk Arcade", "Signal", "release")


def test_key_is_stable_across_spelling():
    assert track_key("Rhäa", "Strobe", None) == track_key("RHAA", "strobe ", "")
    assert track_key("A feat. B", "X", None) == track_key("A", "X", None)
    assert fold("Ничего_Hello—World") == "ничего hello world"


def test_whole_corpus_parses_cleanly():
    rows = json.loads(FIXTURE.read_text())
    assert len(rows) > 50
    for x in rows:
        p: Parsed = parse(x["title"], uploader=x["uploader"], artist_hint=x["artist"], duration_s=x["duration"])
        assert p.artist and p.title, x
        low = f"{p.artist} {p.title} {p.mix or ''}".lower()
        for junk in ("premiere", "free dl", "free download", "[", "]"):
            assert junk not in low or p.kind == "set", (junk, x, p)
