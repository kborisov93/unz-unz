# unz-unz

Syncs YouTube playlists, SoundCloud likes/playlists and Bandcamp wishlists, finds the
tracks on Soulseek through [slskd](https://github.com/slskd/slskd), downloads the best
copy (lossless: FLAC, AIFF, WAV or ALAC; else MP3 320) and files it into a tagged library.
Tracks you already have are skipped, and every source gets an .m3u8 playlist for Rekordbox.

## Start it (no Docker, no terminal)

1. Download this project: on GitHub, **Code > Download ZIP**, then unzip it anywhere.
2. Double-click the launcher:
   - Windows: **`Start unz-unz.bat`**
     (if Windows SmartScreen warns about it, click "More info" and then "Run anyway").
   - macOS: **`Start unz-unz.command`**
     (the first time, right-click it and choose Open). On Linux, run `./"Start unz-unz.command"`.
3. The dashboard opens in your browser at http://127.0.0.1:8008. Then:
   - Enter a Soulseek username and password; a new name is registered automatically.
   - Choose your download folder.
   - Add your playlists on the **Sources** page.

The first start takes a few minutes. It installs [uv](https://docs.astral.sh/uv/), which brings its own Python,
then downloads the Soulseek client [slskd](https://github.com/slskd/slskd) (about 55 MB). unz runs slskd
in the background, reachable only from this computer. If your firewall asks whether slskd may accept
connections, allow it.

Keep the launcher's window open while unz works. Close it to stop everything; next time, double-click again.

## Setup for developers (or with Docker)

```sh
uv sync
uv run unz start                     # same as the launchers: dashboard + built-in slskd, opens the browser
```

To run slskd yourself instead, e.g. in Docker, start it before unz; unz then uses it as is:

```sh
cp .env.example .env                 # Soulseek login, slskd web UI password, API key
cp config.example.toml config.toml   # optional: paths, thresholds, Bandcamp cookies
mkdir -p data/library data/slskd
docker compose up -d slskd           # slskd web UI on http://localhost:5030
uv run unz slskd check               # should say "logged in to Soulseek"
uv run unz run                       # worker + dashboard on http://127.0.0.1:8008
```

`[slskd] mode` in `config.toml` controls this:
- `auto` (default): use an slskd that is already running, else start the built-in one.
- `managed`: always start the built-in one.
- `external`: never start one.

Forward TCP port 2234 (`[slskd] listen_port`, or `SLSKD_SLSK_LISTEN_PORT` for Docker) to this machine if you can,
so more peers can connect. On WSL2 that also means forwarding from Windows to the WSL VM.
Don't use 50300 on WSL: Windows often reserves 50000-50459.

## Daily use

```sh
uv run unz source add "https://soundcloud.com/<profile>/likes"     # or /sets/<name>
uv run unz source add "https://www.youtube.com/playlist?list=..."  # or a single video
uv run unz source add "https://bandcamp.com/<you>/wishlist"        # needs cookies, see below
uv run unz start                     # worker + dashboard, opens http://127.0.0.1:8008
```

`unz start` (or `unz run`, which doesn't open the browser) keeps going on its own:
- It re-reads your sources every 6 hours. You can also trigger "Sync now" from the dashboard.
- It searches one track at a time, respecting `[search] min_gap_s` and `daily_cap`.
- It downloads up to 3 tracks at once.
- It imports finished files into the download folder as `Artist - Title (Mix).ext`. The folder is
  `data/library/` by default; change it on the Settings page, or give a source its own folder on the Sources page.
- It skips tracks that are already in the library or in your extra scan folders (Settings), and marks them
  `in_library`. "Download anyway" on the track page overrides this.
- It writes `<library>/_playlists/<source>.m3u8` in each source's order, including tracks you already had.
  In Rekordbox: File > Import > Playlist.

The **dashboard** has five pages:
- **Overview:** live worker state, downloads, activity log, "needs review" list.
  - "Pause syncing" stops re-reading sources; "Pause downloading" stops new searches and downloads,
    and running downloads still finish.
  - Both pauses are kept across restarts. Each source can also be paused on the Sources page.
- **Tracks:** filter by status, search.
- **Track page:**
  - listen: the platform's own player (YouTube, SoundCloud, Bandcamp), and the downloaded file;
  - the file's format, bit depth, sample rate and tags, which peer it came from, and what the source
    says about the track (genre, release date, album, channel…);
  - all candidates with a score breakdown; download any of them;
  - near misses with the reason each was rejected;
  - fix a badly parsed artist/title/mix, or search Soulseek with your own words.
- **Sources:** add, disable or remove sources; set each source's folder.
- **Settings:** download folder, folders to check for tracks you already have, accepted formats, thresholds.
  These are stored in the database and override `config.toml`.

There is also a player at the bottom of every page (▶ in the track list).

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
uv run unz pause [--sync|--downloads] # pause syncing and/or downloading (both by default)
uv run unz resume [--sync|--downloads]
uv run unz scan                      # index library + scan folders, mark tracks you already have
uv run unz playlists                 # rewrite the per-source .m3u8 files
uv run unz slskd search "anything"   # raw Soulseek search
```

## How tracks move

```
new ──(already in library)──▶ in_library
 └──search──▶ matched ──download──▶ downloading ──▶ imported
        ├──▶ needs_review   (best score between review and auto threshold: pick in the dashboard)
        └──▶ not_found      (searched again after 1, 3, 7, 14, 30 days)
a failed download moves on to the next candidate; with none left the track backs off like not_found
```

- **Titles** are parsed into artist / title / mix (`src/unz/normalize.py`). Uploads over 20 minutes,
  anything titled like a set or podcast, and whole EPs are set to `ignored` with a note.
  "Search again" on the track page brings them back.
- **Matching** (`src/unz/matcher.py`) only accepts:
  - a lossless format from `[match] lossless_formats` (FLAC, AIFF, WAV, ALAC in .m4a by default; all rank
    the same), or MP3 at 320 kbps;
  - the right title and artist;
  - the exact mix (an edit or remix is a different track);
  - a length within 20 s of the source.
  Among the files that pass, it prefers lossless and peers with a free slot and a short queue.
  The extension is trusted for now; a spectral check for transcodes is next (see `docs/ROADMAP.md`).
- **Metadata**: each source item keeps its position in the list and what the source says about it.
  Each imported track keeps its codec, bit depth, sample rate, size, tags and Soulseek origin.
- **Tags**: a file's own tags are kept. unz fills in missing artist/title and adds
  `UNZ_SOURCE` (the source URL) and `UNZ_TRACK_ID`.

## Bandcamp

bandcamp.com shows scripts a JavaScript bot challenge, so unz reuses your browser's cookies:
1. Open your wishlist in the browser.
2. On the Settings page, enter that browser's name under Bandcamp (Firefox works best: Chrome encrypts its cookies).
   Or, in `config.toml`, set `[bandcamp] cookies_file` (a cookies.txt export) or `cookies_from_browser`
   (e.g. a Firefox profile path).
3. If the challenge still appears, also set `user_agent` to that browser's User-Agent.

Albums in the wishlist are expanded into their tracks.

## Tests

```sh
uv run pytest
```

Test fixtures are synthetic: invented artists and titles that mimic real upload and share naming.
