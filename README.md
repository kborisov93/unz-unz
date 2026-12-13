# unz-unz

A desktop app that syncs YouTube playlists, SoundCloud likes/playlists and Bandcamp wishlists,
finds the tracks on Soulseek through [slskd](https://github.com/slskd/slskd), downloads the best
copy (lossless: FLAC, AIFF, WAV or ALAC; else MP3 320) and files it into a tagged library.
Tracks you already have are skipped, and every source gets an .m3u8 playlist for Rekordbox.
It analyzes and tags the library, and puts it on a USB stick for Pioneer CDJs/XDJs with
beat grids, keys, cue points and waveforms, without Rekordbox.

Written in Rust with [GPUI Kit](https://gpui-kit.com). Notes for learning Rust from this code
are in [docs/learning](docs/learning/README.md).

## Start it

1. Download this project: on GitHub, **Code > Download ZIP**, then unzip it anywhere.
2. Double-click the launcher:
   - Windows: **`Start unz-unz.bat`**
     (if Windows SmartScreen warns about it, click "More info" and then "Run anyway").
   - macOS: **`Start unz-unz.command`**
     (the first time, right-click it and choose Open). On Linux, run `./"Start unz-unz.command"`.
3. In the app:
   - Settings: enter a Soulseek username and password (a new name is registered automatically),
     and choose your download folder.
   - Sources: add your playlists.

The first start builds the app, which takes several minutes:
- macOS and Linux: the launcher installs [Rust](https://rustup.rs) if it's missing.
- Windows: install Rust from [rustup.rs](https://rustup.rs) first. Accept the Visual Studio build
  tools it offers. Also install [Strawberry Perl](https://strawberryperl.com): the first build
  compiles OpenSSL (for the encrypted Rekordbox library format), and its build scripts need Perl.

On first use, the app downloads two programs into `data/`:
- the Soulseek client slskd (about 55 MB), which it runs in the background, reachable only from this computer;
- [yt-dlp](https://github.com/yt-dlp/yt-dlp) (about 35 MB), which reads YouTube and SoundCloud lists and updates itself weekly.

If your firewall asks whether slskd may accept connections, allow it.

Closing the window stops everything, including the slskd it started.

## Building by hand

```sh
# once, on Linux: these system libraries
sudo apt install libxkbcommon-x11-dev libfontconfig-dev libwayland-dev libvulkan-dev pkg-config perl make

cargo run -p unz-app            # the app, from the repository root (the first build takes a few minutes)
cargo run -p unz-cli -- status  # the command line (see below)
cargo test                      # the tests
```

Run it from the repository root: `data/` and `config.toml` are found relative to it. On Linux the app
adds itself to the desktop's app menu, with its icon. On WSL, copy that entry where WSLg looks, so the
taskbar shows the right icon:

```sh
sudo cp ~/.local/share/applications/unz-unz.desktop /usr/share/applications/
```

`UNZ_RUST_WORKER=0 cargo run -p unz-app` opens the app without the worker and slskd: it only shows
the database.

## Using slskd from Docker (optional)

To run slskd yourself instead, e.g. in Docker, start it before unz-unz; the app then uses it as it is:

```sh
cp .env.example .env                 # Soulseek login, slskd web UI password, API key
cp config.example.toml config.toml   # optional: paths, thresholds
mkdir -p data/library data/slskd
docker compose up -d slskd           # slskd web UI on http://localhost:5030
cargo run -p unz-cli -- slskd check  # should say "logged in to Soulseek"
```

`[slskd] mode` in `config.toml` controls this:
- `auto` (default): use an slskd that is already running, else start the built-in one.
- `managed`: always start the built-in one.
- `external`: never start one.

Forward TCP port 2234 (`[slskd] listen_port`, or `SLSKD_SLSK_LISTEN_PORT` for Docker) to this machine if you can,
so more peers can connect. On WSL2 that also means forwarding from Windows to the WSL VM.
Don't use 50300 on WSL: Windows often reserves 50000-50459.

## Daily use

The app keeps going on its own while it's open:
- It re-reads your sources every 6 hours. "Sync now" does it at once.
- It searches one track at a time, respecting `[search] min_gap_s` and `daily_cap`.
- It downloads up to 3 tracks at once.
- It imports finished files into the download folder as `Artist - Title (Mix).ext`. The folder is
  `data/library/` by default; change it in Settings, or give a source its own folder on the Sources page.
- It skips tracks that are already in the library or in your extra scan folders (Settings), and marks them
  `in_library`. "Download anyway" on the track page overrides this.
- It writes `<library>/_playlists/<source>.m3u8` in each source's order, including tracks you already had.
  In Rekordbox: File > Import > Playlist.

The pages:
- **Overview:** what the worker is doing, searches and downloads in progress, the activity log, the tracks
  that need a review and the ones that just arrived.
  - "Pause syncing" stops re-reading sources; "Pause downloading" stops new searches and downloads,
    and running downloads still finish. The big button in the header pauses or resumes both.
  - Both pauses are kept across restarts. Each source can also be paused on the Sources page.
- **Tracks:** filter by status, search, sort. Click a row to open the track; right-click it for
  Play, Search again and Ignore.
- **Review:** the tracks waiting for you to pick a file.
- **Track page** (click any track):
  - play the downloaded file, show it in its folder, or open the track on YouTube, SoundCloud or Bandcamp;
  - the file's format, bit depth, sample rate and tags, which peer it came from, and what the source
    says about the track (genre, release date, album, channel…);
  - all candidates with a score breakdown; download any of them;
  - near misses with the reason each was rejected;
  - fix a badly parsed artist/title/mix, or search Soulseek with your own words.
- **Sources:** add, pause or remove sources; set each source's folder; write the playlists now.
- **USB:** put the library (or some sources, each as a playlist) on a USB stick for Pioneer
  players, in the old Device Library format, the new OneLibrary, or both; check a stick; write a
  `rekordbox.xml` for Rekordbox itself.
- **Settings:** the Soulseek account, download folder, folders to check for tracks you already have,
  accepted formats, thresholds, Bandcamp. These are stored in the database and override `config.toml`.

The player at the bottom keeps playing while you move between pages (▶ in the track list).

## The command line

`unz` does the same steps by hand, on the same database; it can run while the app is open.
Build it with `cargo build --release -p unz-cli` (it's then `target/release/unz`), or run it
through cargo:

```sh
alias unz="cargo run -q -p unz-cli --"
unz source add "https://soundcloud.com/<profile>/likes"     # or /sets/<name>
unz source add "https://www.youtube.com/playlist?list=..."  # or a single video
unz source add "https://bandcamp.com/<you>/wishlist"
unz source list
unz sync                      # read sources (re-runs only resolve new items)
unz search --limit 10         # search due tracks (slskd must be running: the app, or `unz run`)
unz download                  # start + follow downloads, import when done
unz run                       # the worker and slskd without the window, until Ctrl+C
unz status                    # counts by status
unz tracks --status needs_review
unz candidates 42 --misses
unz pick 42 1234              # download a specific candidate
unz retry 42 --query "artist title remixer"
unz ignore 42
unz pause [--sync|--downloads] # pause syncing and/or downloading (both by default)
unz resume [--sync|--downloads]
unz scan                      # index library + scan folders, mark tracks you already have
unz playlists                 # rewrite the per-source .m3u8 files
unz check --library           # spectrum check for fakes (or give files)
unz analyze [--compare]       # BPM, key, energy, cues for the library
unz tag [--analysis] [--online] [--clean [--apply]]
unz usb drives                # USB sticks found
unz usb export /media/you/STICK [--source 1] [--format old|new|both] [--replace]
unz usb check /media/you/STICK
unz rekordbox data/rekordbox.xml
unz slskd check               # is slskd up and logged in?
unz slskd search "anything"   # raw Soulseek search
```

## How tracks move

```
new ──(already in library)──▶ in_library
 └──search──▶ matched ──download──▶ downloading ──▶ imported
        ├──▶ needs_review   (best score between review and auto threshold: pick in the app)
        └──▶ not_found      (searched again after 1, 3, 7, 14, 30 days)
a failed download moves on to the next candidate; with none left the track backs off like not_found
```

- **Titles** are parsed into artist / title / mix (`crates/unz-core/src/normalize.rs`). Uploads over
  20 minutes, anything titled like a set or podcast, and whole EPs are set to `ignored` with a note.
  "Search again" on the track page brings them back.
- **Matching** (`crates/unz-core/src/matcher.rs`) only accepts:
  - a lossless format from `[match] lossless_formats` (FLAC, AIFF, WAV, ALAC in .m4a by default; all rank
    the same), or MP3 at 320 kbps;
  - the right title and artist;
  - the exact mix (an edit or remix is a different track);
  - a length within 20 s of the source.
  Among the files that pass, it prefers lossless and peers with a free slot and a short queue.
- **Fakes**: each download's spectrum is checked before it is filed (`crates/unz-core/src/quality.rs`).
  A FLAC made from an MP3 still has the MP3's sharp cut at 16-20 kHz; such a file is deleted and
  the next candidate downloaded (Settings → Quality; "Download anyway" keeps it). Library files are
  checked in the background and only marked. The track page shows the spectrogram;
  `unz check [FILES]` checks from the command line.
- **Analysis** (`crates/unz-core/src/analysis/`): the worker analyzes every library file in the
  background (about 1 s each): tempo and beat grid, key (Camelot, musical or Open Key), energy 1-10,
  a 3-band waveform, and cue points at phrase changes (hot cue A start, B drop, C mix out, plus memory
  cues and an 8-bar intro loop). The track page shows it all; `unz analyze --compare` checks the
  results against BPM/key tags your files already have. On a test library BPM matched 87% (plus 5%
  at half/double tempo); keys matched 44% exactly and most others were a Camelot neighbour.
- **Tags** (`crates/unz-core/src/tagging/`): the worker writes BPM, key (in your notation) and
  energy into each downloaded file, then looks the track up on MusicBrainz (album, album artist,
  label, catalog number, year, genre, ISRC, and the cover from the Cover Art Archive) and, with your
  own token, Discogs (genres and styles). Bandcamp wishlist entries add label, album and year.
  Empty tags are filled; values that differ from the file's are shown on the track page with a
  "Use" button (or set `[tagging] overwrite = true`). Only files in the download folder are ever
  changed. MusicBrainz is asked at most once a second, as `unz-unz/<version>`, and answers are
  cached for 30 days. "Tidy up" on the track page, or `unz tag --clean [--apply]` for all, fixes
  messy artist/title tags ("[FREE DL]", "(Original Mix)", featured artists into the artist tag,
  ALL CAPS titles) and renames files to match.
- **USB sticks** (`crates/unz-core/src/rekordbox/`): the music goes to `Contents/<Artist>/<Album>/`,
  and next to it, in `PIONEER/`, both Rekordbox libraries: the Device Library (`export.pdb`, read
  by every CDJ/XDJ) and OneLibrary (`exportLibrary.db`, for the CDJ-3000X, XDJ-AZ, OPUS-QUAD and
  OMNIS-DUO), plus per-track analysis files with the beat grid, hot and memory cues, loops and the
  waveforms (blue, colour and 3-band), and covers. Exporting again only copies new or changed
  music and removes what's no longer wanted. A stick that Rekordbox wrote is never overwritten
  unless you say so, and then its `PIONEER` folder is kept as `PIONEER.backup-<time>`. The files
  are written with [rbox](https://github.com/dylanljones/rbox) and read back with it and with
  [pyrekordbox](https://github.com/dylanljones/pyrekordbox); they haven't met a real player yet,
  so check a stick in Rekordbox (it shows USB drives under Devices) before a gig.
  `rekordbox.xml` carries the same tracks, grids, cues and playlists for Rekordbox itself. Under
  WSL, files outside `/mnt/<drive>` are given as `\\wsl.localhost\<distro>\...` paths (untested).
- **Metadata**: each source item keeps its position in the list and what the source says about it.
  Each imported track keeps its codec, bit depth, sample rate, size, tags and Soulseek origin.
- **Tags**: a file's own tags are kept. unz-unz fills in missing artist/title and adds
  `UNZ_SOURCE` (the source URL) and `UNZ_TRACK_ID`.

## Bandcamp

Wishlists are public, and unz-unz reads them without logging in. Albums in the wishlist are expanded
into their tracks.

If a sync fails with Bandcamp's bot check ("Client Challenge"), let unz-unz borrow a browser's
bandcamp.com cookies:
1. Open bandcamp.com in that browser.
2. In Settings, enter the browser's name under Bandcamp (Firefox works best: Chrome encrypts its cookies).
   yt-dlp reads the cookies; only the bandcamp.com ones are kept.
   Or, in `config.toml`, set `[bandcamp] cookies_file` to a cookies.txt export.

## Tests

```sh
cargo test
```

Test data is invented: made-up artists and titles that mimic real upload and share naming.
`crates/unz-core/tests/` checks the title parser and the matcher against answers recorded from
the earlier Python version.

## License

GPL-3.0-or-later (see `LICENSE`). The Rekordbox export uses [rbox](https://github.com/dylanljones/rbox),
which is GPL-3.0.
