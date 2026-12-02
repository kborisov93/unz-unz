# unz-unz

Syncs YouTube playlists, SoundCloud likes/playlists and Bandcamp wishlists, finds the
tracks on Soulseek through [slskd](https://github.com/slskd/slskd), downloads the best
copy (FLAC, else MP3 320) and files it into a tagged library.

## Setup

```sh
cp .env.example .env                 # Soulseek login, slskd web UI password, API key
cp config.example.toml config.toml   # optional: paths, thresholds, Bandcamp cookies
mkdir -p data/library data/slskd
docker compose up -d slskd           # slskd web UI on http://localhost:5030
uv sync
uv run unz slskd check               # should say "logged in to Soulseek"
```

Forward TCP port 2234 (`SLSKD_SLSK_LISTEN_PORT`) to this machine if you can, so more
peers can connect. On WSL2 that also means forwarding from Windows to the WSL VM.
Don't use 50300 on WSL: Windows often reserves 50000-50459.

## Daily use

```sh
uv run unz source add "https://soundcloud.com/<profile>/likes"     # or /sets/<name>
uv run unz source add "https://www.youtube.com/playlist?list=..."  # or a single video
uv run unz source add "https://bandcamp.com/<you>/wishlist"        # needs cookies, see below
uv run unz run                       # worker + dashboard on http://127.0.0.1:8008
```

`unz run` keeps going on its own:
- It re-reads your sources every 6 hours. You can also trigger "Sync now" from the dashboard.
- It searches one track at a time, respecting `[search] min_gap_s` and `daily_cap`.
- It downloads up to 3 tracks at once.
- It imports finished files into `data/library/` as `Artist - Title (Mix).ext`.

The **dashboard** has four pages:
- **Overview:** live worker state, downloads, activity log, "needs review" list.
- **Tracks:** filter by status, search.
- **Track page:**
  - all candidates with a score breakdown; download any of them;
  - near misses with the reason each was rejected;
  - fix a badly parsed artist/title/mix, or search Soulseek with your own words.
- **Sources:** add, disable or remove sources.

The same steps by hand:

```sh
uv run unz sync                      # read sources (re-runs only resolve new items)
uv run unz search --limit 10         # search due tracks
uv run unz download                  # start + follow downloads, import when done
uv run unz status                    # counts by status
uv run unz tracks --status needs_review
uv run unz candidates 42 --misses
uv run unz pick 42 1234              # download a specific candidate
uv run unz retry 42 --query "artist title remixer"
uv run unz ignore 42
uv run unz slskd search "anything"   # raw Soulseek search
```

## How tracks move

```
new ──search──▶ matched ──download──▶ downloading ──▶ imported
          ├──▶ needs_review   (best score between review and auto threshold: pick in the dashboard)
          └──▶ not_found      (searched again after 1, 3, 7, 14, 30 days)
a failed download moves on to the next candidate; with none left the track backs off like not_found
```

- **Titles** are parsed into artist / title / mix (`src/unz/normalize.py`). Uploads over 20 minutes,
  anything titled like a set or podcast, and whole EPs are set to `ignored` with a note.
  "Search again" on the track page brings them back.
- **Matching** (`src/unz/matcher.py`) only accepts:
  - lossless files or MP3 at 320 kbps;
  - the right title and artist;
  - the exact mix (an edit or remix is a different track);
  - a length within 20 s of the source.
  Among the files that pass, it prefers FLAC and peers with a free slot and a short queue.
- **Tags**: a file's own tags are kept. unz fills in missing artist/title and adds
  `UNZ_SOURCE` (the source URL) and `UNZ_TRACK_ID`.

## Bandcamp

bandcamp.com shows scripts a JavaScript bot challenge, so unz reuses your browser's cookies:
1. Open your wishlist in the browser.
2. In `config.toml`, set either `[bandcamp] cookies_file` (a cookies.txt export) or `cookies_from_browser`
   (e.g. a Firefox profile path).
3. If the challenge still appears, also set `user_agent` to that browser's User-Agent.

Albums in the wishlist are expanded into their tracks.

## Tests

```sh
uv run pytest
```

Test fixtures are synthetic: invented artists and titles that mimic real upload and share naming.
