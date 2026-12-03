import html
import json

import pytest

from unz.config import BandcampSettings
from unz.sources import SourceError
from unz.sources.bandcamp import API, BandcampFetcher, load_cookies

WISHLIST_URL = "https://bandcamp.com/someone/wishlist"


def page_with(attr: str, data: dict, title: str = "someone's wishlist | Bandcamp") -> str:
    blob = html.escape(json.dumps(data), quote=True)
    el = f'<div id="pagedata" data-blob="{blob}"></div>' if attr == "pagedata" else f'<script data-tralbum="{blob}"></script>'
    return f"<html><head><title>{title}</title></head><body>{el}</body></html>"


TRACK_ITEM = {
    "tralbum_type": "t", "tralbum_id": 111, "item_type": "track", "band_name": "Rhäa",
    "item_title": "Strobe", "item_url": "https://rhaa.bandcamp.com/track/strobe",
    "featured_track_duration": 371.5, "item_art_id": 42,
}
ALBUM_ITEM = {
    "tralbum_type": "a", "tralbum_id": 222, "item_type": "album", "band_name": "Various Artists",
    "item_title": "Comp", "item_url": "https://label.bandcamp.com/album/comp",
}
LATER_ITEM = {
    "tralbum_type": "t", "tralbum_id": 333, "item_type": "track", "band_name": "Odo Finch",
    "item_title": "Halftone", "item_url": "https://odofinch.bandcamp.com/track/halftone",
}


class FakeHttp:
    def __init__(self, pages: dict[str, str], api_pages: list[dict]):
        self.pages, self.api_pages = pages, list(api_pages)
        self.gets: list[str] = []
        self.posts: list[dict] = []

    def get_text(self, url: str) -> str:
        self.gets.append(url)
        return self.pages[url]

    def post_json(self, url: str, body: dict) -> dict:
        assert url == API
        self.posts.append(body)
        return self.api_pages.pop(0)


def make_http() -> FakeHttp:
    wishlist = page_with("pagedata", {
        "fan_data": {"fan_id": 7, "name": "Someone"},
        "wishlist_data": {"item_count": 3, "last_token": "tok1"},
        "item_cache": {"wishlist": {"t111": TRACK_ITEM, "a222": ALBUM_ITEM}},
    })
    album = page_with("tralbum", {
        "artist": "Various Artists",
        "trackinfo": [
            {"track_id": 1, "title": "Dusk Arcade - 1996", "duration": 330.0, "title_link": "/track/1996"},
            {"track_id": 2, "title": "Lattice", "artist": "Brumal", "duration": 360.0},
        ],
    }, title="Comp | Label")
    return FakeHttp(
        {WISHLIST_URL: wishlist, ALBUM_ITEM["item_url"]: album},
        [{"items": [LATER_ITEM], "more_available": False, "last_token": "tok2"}],
    )


def test_wishlist_pages_and_expands_albums():
    http = make_http()
    res = BandcampFetcher(BandcampSettings(), http).fetch(WISHLIST_URL, known_ids=set())

    assert res.name == "Someone (Bandcamp wishlist)"
    assert http.posts == [{"fan_id": 7, "older_than_token": "tok1", "count": 100}]
    by_id = {i.external_id: i for i in res.items}
    assert set(by_id) == {"t111", "t333", "a222:1", "a222:2"}

    assert by_id["t111"].raw_title == "Rhäa - Strobe"
    assert by_id["t111"].duration_s == 371.5
    assert by_id["t111"].artwork_url == "https://f4.bcbits.com/img/a42_10.jpg"
    assert by_id["a222:1"].raw_title == "Dusk Arcade - 1996"  # VA title already has the artist
    assert by_id["a222:1"].url == "https://label.bandcamp.com/track/1996"
    assert by_id["a222:2"].raw_title == "Brumal - Lattice"
    assert by_id["t111"].meta["bandcamp_track_id"] == 111 and by_id["t111"].meta["band"] == "Rhäa"
    assert by_id["a222:2"].meta["album"] == "Comp" and by_id["a222:2"].meta["bandcamp_track_id"] == 2


def test_known_albums_are_not_fetched_again():
    http = make_http()
    res = BandcampFetcher(BandcampSettings(), http).fetch(WISHLIST_URL, known_ids={"a222:1", "a222:2", "t111"})
    assert ALBUM_ITEM["item_url"] not in http.gets
    unresolved = {i.external_id for i in res.items if not i.resolved}
    assert unresolved == {"a222:1", "a222:2"}


def test_challenge_page_gives_actionable_error():
    http = FakeHttp({WISHLIST_URL: "<html><head><title>Client Challenge</title></head></html>"}, [])
    with pytest.raises(SourceError, match="re-export the cookies"):
        BandcampFetcher(BandcampSettings(), http).fetch(WISHLIST_URL, set())


def test_cookies_required_and_cookies_file_loads(tmp_path):
    with pytest.raises(SourceError, match="cookies"):
        load_cookies(BandcampSettings())
    f = tmp_path / "cookies.txt"
    f.write_text("# Netscape HTTP Cookie File\n.bandcamp.com\tTRUE\t/\tTRUE\t0\tclient_id\tabc\n")
    jar = load_cookies(BandcampSettings(cookies_file=f))
    assert [(c.domain, c.name, c.value) for c in jar] == [(".bandcamp.com", "client_id", "abc")]
