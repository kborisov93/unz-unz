import json

import httpx
import pytest

from unz.slskd import SlskdClient, SlskdError

RESPONSE = {
    "username": "some user",
    "fileCount": 2,
    "hasFreeUploadSlot": True,
    "queueLength": 0,
    "uploadSpeed": 2_000_000,
    "files": [
        {
            "filename": "@@abcde\\Music\\Artist\\01 - Artist - Track (Extended Mix).flac",
            "size": 50_000_000,
            "extension": "flac",
            "bitDepth": 16,
            "sampleRate": 44100,
            "length": 401,
        },
        {
            "filename": "@@abcde\\Music\\Artist\\cover.jpg",
            "size": 100_000,
            "extension": "jpg",
        },
    ],
    "lockedFiles": [],
}


def make_client(handler) -> SlskdClient:
    return SlskdClient("http://slskd:5030/", "key123", transport=httpx.MockTransport(handler))


async def test_search_polls_until_complete_and_cleans_up():
    calls: list[tuple[str, str]] = []
    polls = {"n": 0}

    def handler(req: httpx.Request) -> httpx.Response:
        calls.append((req.method, req.url.path))
        assert req.headers["X-API-Key"] == "key123"
        if req.method == "POST" and req.url.path == "/api/v0/searches":
            body = json.loads(req.content)
            assert body["searchText"] == "artist track"
            assert body["searchTimeout"] == 2000
            return httpx.Response(200, json={"id": body["id"], "searchText": "artist track", "state": "InProgress"})
        sid = req.url.path.split("/")[4]
        if req.method == "GET" and req.url.path.endswith("/responses"):
            return httpx.Response(200, json=[RESPONSE])
        if req.method == "GET":
            polls["n"] += 1
            done = polls["n"] >= 2
            return httpx.Response(
                200,
                json={
                    "id": sid,
                    "searchText": "artist track",
                    "state": "Completed, TimedOut" if done else "InProgress",
                    "isComplete": done,
                },
            )
        if req.method == "DELETE":
            return httpx.Response(204)
        raise AssertionError(req)

    async with make_client(handler) as c:
        responses = await c.search("artist track", timeout_s=2, poll_s=0)

    assert len(responses) == 1
    r = responses[0]
    assert r.username == "some user" and r.has_free_upload_slot and r.upload_speed == 2_000_000
    f = r.files[0]
    assert (f.extension, f.bit_depth, f.sample_rate, f.length) == ("flac", 16, 44100, 401)
    assert polls["n"] == 2
    assert calls[-1][0] == "DELETE"


async def test_downloads_flattens_and_encodes_username():
    seen = {}

    def handler(req: httpx.Request) -> httpx.Response:
        seen["path"] = req.url.raw_path.decode()
        return httpx.Response(
            200,
            json={
                "username": "some user",
                "directories": [
                    {
                        "directory": "Music\\Artist",
                        "files": [
                            {
                                "id": "t1",
                                "username": "some user",
                                "filename": "Music\\Artist\\a.flac",
                                "size": 10,
                                "state": "Completed, Succeeded",
                                "bytesTransferred": 10,
                                "percentComplete": 100,
                            }
                        ],
                    }
                ],
            },
        )

    async with make_client(handler) as c:
        transfers = await c.downloads("some user")

    assert seen["path"] == "/api/v0/transfers/downloads/some%20user"
    assert len(transfers) == 1 and transfers[0].succeeded and transfers[0].is_complete


async def test_bad_api_key_gives_clear_error():
    async with make_client(lambda req: httpx.Response(401)) as c:
        with pytest.raises(SlskdError, match="API key"):
            await c.application()
