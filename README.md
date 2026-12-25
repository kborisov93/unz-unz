# unz-unz

A desktop app that syncs YouTube playlists, SoundCloud likes/playlists, Bandcamp wishlists and
Spotify playlists, finds the tracks on Soulseek through [slskd](https://github.com/slskd/slskd), downloads the best
copy (lossless: FLAC, AIFF, WAV or ALAC; else MP3 320) and files it into a tagged library.
Tracks you already have are skipped, and every source gets an .m3u8 playlist for Rekordbox. You can also
put together your own playlists from your whole library and export them to a USB stick for CDJs.
It analyzes and tags the library, keeps looking for a better copy of anything that sounds
worse than it should, tags each track by how it sounds (style, acid, breaks, vocals, hoover and
more, and your own tags like "hypnotic" or "broken beat", taught by example), and puts it on a
USB stick for Pioneer CDJs/XDJs with beat grids, keys, cue points and waveforms, without Rekordbox.

Written in Rust with [GPUI Kit](https://gpui-kit.com). Notes for learning Rust from this code
are in [docs/learning](docs/learning/README.md).

## Start it

**Windows, ready to run:** download `unz-unz-<version>-windows-x64.zip` from
[Releases](https://github.com/kborisov93/unz-unz/releases), unzip it anywhere, and double-click
`unz-unz.exe` (if SmartScreen warns, "More info" → "Run anyway"). Settings and the library
database are kept in that folder. When it starts, it looks for a new
version and asks if you want it now; "Update now" installs it (checked against its SHA-256) and
restarts (Settings → Analysis and tags to turn that off; `unz update` does it by hand). Then see step 3 below.

What changed in each version: [CHANGELOG.md](CHANGELOG.md).

**Mac, ready to run:** download `unz-unz-<version>-macos.zip` (Apple Silicon and Intel) from
[Releases](https://github.com/kborisov93/unz-unz/releases), unzip it, and move `unz-unz.app` to
Applications. It isn't signed by Apple, so the first time: right-click it and choose Open (on
macOS 15 and later: try to open it, then System Settings → Privacy & Security → Open Anyway).
Settings and the library database are kept in `~/Library/Application Support/unz-unz`. It
updates itself like the Windows version.

**From source** (macOS, Linux, or Windows):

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

Both are checked against their published SHA-256 before they're used (slskd's are built into
the app), and a file that doesn't match is deleted.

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
  Your own playlists go into `<library>/_playlists/My playlists/`. In Rekordbox: File > Import > Playlist.
- It analyses your music files (BPM, beat grid, key, energy, sounds): the tracks of your lists first, then
  the rest of your library. For thousands of files that takes hours; it goes on where it stopped.

The pages:
- **Overview:** what the worker is doing, searches and downloads in progress, the activity log, the tracks
  that need a review and the ones that just arrived.
  - "Pause syncing" stops re-reading sources; "Pause downloading" stops new searches and downloads,
    and running downloads still finish. The **Sync on / Sync off** button in the header pauses or
    resumes both (amber "Sync partly on" when only one is paused).
  - **Analysis** shows the files being analysed now, how many are done and what's next. "Pause analysing"
    stops it after the files it's on (so does the button in the header). Tracks you pick with
    "Analyse next" are still done while it's paused.
  - The pauses are kept across restarts. Each source can also be paused on the Sources page.
- **Tracks:** filter by status, by "Low quality", or by sound tag; search (also finds styles and
  tags), sort, widen columns and choose which ones show (**Columns**; all remembered). Two views:
  **List**, one line per track, and **Waveforms**, taller rows with the track's picture and its
  waveform. A track's picture is its play button, here, on the track page and in the player (like
  Spotify's). Clicking a row opens
  the track beside the list (drag the divider; ⤢ makes it a full page); right-click for Play,
  Add to playlist, Analyse next, Search again and Ignore.
  - **Whole library** shows every music file in your folders, also those that aren't from a list.
  - The tick boxes (Shift takes everything in between, the one at the top all rows shown) let you put many
    tracks into a playlist or have them analysed next.
- **Playlists:** your own. Drag the tracks into order (or ↑ ↓), or sort them by BPM, key, energy, artist or
  title; drop a track on another playlist to add it there. "Put on USB" goes on to the USB page.
- **Review:** the tracks waiting for you to pick a file.
- **Track page** (click any track): what matters first, the rest folded away (click a heading to
  open it; sections open by themselves when they need you):
  - the picture, title, status, and Play / Show in folder / Search again / Ignore;
  - a quality notice when the file sounds worse than it should, with its spectrogram, "Put on USB
    sticks anyway" and "Look for a better version";
  - **Sound**: the styles the model hears; the sounds in the track (acid, breaks, vocals, hoover…),
    each with the time where it's clearest, to click and listen; your sound tags (with ✓/✗ for
    suggestions, and one-click buttons for tags you already use); and the tracks it sounds like;
  - the analysis: BPM, key, energy, the waveform with cues, the cue list;
  - folded: **Tags** (the file's tags and what was found online), **File**, **Where it's from**,
    and **Search and downloads** (fix the parsed title, search with your own words, every file
    found with its score, near misses, and past downloads).
- **Sources:** add, pause or remove sources; set each source's folder; write the playlists now.
  Spotify playlists and albums are read from Spotify's public player page, so they need no
  account or setup, but only the first 100 tracks of a list are seen, and only public lists
  (not Liked Songs). Spotify's own API would need Premium and a developer app for each user.
- **USB:** put everything, or the playlists and sources you tick, on a USB stick for Pioneer
  players, in the old Device Library format, the new OneLibrary, or both; check a stick; write a
  `rekordbox.xml` for Rekordbox itself.
- **Settings:** the Soulseek account, download folder, folders to check for tracks you already have,
  accepted formats, thresholds, Bandcamp. These are stored in the database and override `config.toml`.

The player at the bottom keeps playing while you move between pages (▶ in the track list). It
has a volume control and two sizes (the ⤢ button): **Mini**, one line with a seek bar, and **Deck**, like a CDJ's
screen: the picture, BPM, key and file, a few bars around the playhead with the beat grid and cues,
and the whole track below; click either waveform to jump there, and turn the mouse wheel on the
upper one to zoom.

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
unz pause [--sync|--downloads|--analysis] # pause syncing and downloading, or only what you name
unz resume [--sync|--downloads|--analysis]
unz scan                      # index library + scan folders, mark tracks you already have
unz playlists                 # rewrite the .m3u8 files (per source, and your own playlists)
unz playlist create Friday    # your own playlists; also list, show, rename, delete
unz playlist add 1 42 "/music/Artist - Title.flac"   # tracks or files; `remove 1 42` takes one out
unz check --library           # spectrum check for fakes (or give files)
unz quality list              # files that sound bad, and tracks still looking for a better one
unz quality retry --all-flagged   # search again for better versions (or give track numbers)
unz quality accept 42 [--undo]    # put a flagged track on sticks anyway
unz artwork                   # a picture for every track (the worker does this by itself)
unz sound hear FILE           # what the sound model hears in a file
unz sound run [--limit 20]    # let it hear the library (the worker does this by itself)
unz sound tag Hypnotic 12 40 41   # tag tracks by hand (--no: it doesn't fit)
unz sound tags | train        # your tags and their examples; learn them all again
unz sound like 42             # tracks that sound like track 42
unz analyze [--compare]       # BPM, key, energy, cues for the library
unz tag [--analysis] [--online] [--clean [--apply]]
unz usb drives                # USB sticks found
unz usb export /media/you/STICK [--source 1] [--playlist 1] [--format old|new|both] [--replace]
unz usb check /media/you/STICK
unz rekordbox data/rekordbox.xml
unz slskd check               # is slskd up and logged in?
unz slskd search "anything"   # raw Soulseek search
unz mcp                       # for an AI assistant: see below
```

## Fixing the library with an AI assistant (MCP)

`unz mcp` lets an assistant such as Claude look through the library and fix things in
bulk. Examples:
- "find tracks whose artist is the channel's name and take the artist from the title";
- "search again for everything not found, with shorter search words";
- "which sources have the most tracks missing?"

It uses the same database as the app, even while the app is open, and the app shows the
changes within a few seconds. Downloaded files are never renamed or touched.

**Claude Desktop:** Settings → Developer → Edit Config. In `claude_desktop_config.json`,
add the server and restart Claude:

```json
{
  "mcpServers": {
    "unz-unz": {
      "command": "C:\\Users\\you\\unz-unz-0.1.5-windows-x64\\unz.exe",
      "args": ["mcp"]
    }
  }
}
```

Use the path of `unz.exe` in the folder you unzipped. On a Mac, use
`/Applications/unz-unz.app/Contents/MacOS/unz`.

**Claude Code:** `claude mcp add unz-unz -- "C:\Users\you\unz-unz-0.1.5-windows-x64\unz.exe" mcp`

The tools:
- `overview`, `find_tracks` (by text, status, source, "artist is the channel", downloaded or
  not) and `get_track`, to look;
- `edit_tracks`, `search_again`, `ignore_tracks` and `fix_channel_artists`, to fix tracks;
- `list_sources`, `add_source` and `set_source_enabled`, for sources;
- `query`, for read-only SQL on anything else. It can't read the app's settings, which hold
  your Soulseek password and keys, or any other database file.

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
- **Quality and better versions** (`crates/unz-core/src/quality.rs`, `pipeline.rs`): each
  download's spectrum is checked. A file whose sound stops below 19 kHz (`[quality] audible_khz`)
  lost something you can hear on a big system: it's kept, so you have the track, and the other
  files found are downloaded one by one until one sounds right; a better one replaces it under the
  same name. If none does, the best stays, flagged "low quality", and is left off USB sticks until
  you say "Put on USB sticks anyway" (the flag stays). "Look again for all" (Tracks → Low quality)
  searches again later, when new people may share it. A lossless file made from a good MP3 (cut
  at 19-21 kHz) sounds fine and isn't flagged; it's replaced only if real lossless turns up
  (`prefer_real_lossless`). The analysis runs right after each download. `unz check [FILES]`
  checks from the command line.
- **Analysis** (`crates/unz-core/src/analysis/`): the worker analyzes every library file in the
  background (a few seconds each): tempo and beat grid, key (Camelot, musical or Open Key), energy 1-10,
  a 3-band waveform, and cue points at phrase changes (hot cue A start, B drop, C mix out, plus memory
  cues and an 8-bar intro loop). The track page shows it all; `unz analyze --compare` checks the
  results against BPM/key tags your files already have. The beat grid comes from a small neural network,
  [Beat This!](https://github.com/CPJKU/beat_this) (JKU Linz), which hears where the beats and the "1"
  are, and from the attacks of the drums, which place it to a few milliseconds. It's straight for music with
  one tempo and bends with vinyl rips and live drummers. On 240 tracks its lines were within 5 ms of the
  hits along 94% of each track (Rekordbox's: 35% on the 120 compared). On a test library BPM matched 87% (plus 5%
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
- **Sound** (`crates/unz-core/src/sound/`): a model, [Discogs-EffNet](https://essentia.upf.edu/models.html)
  from the Music Technology Group (Barcelona), listens to each library file in the background
  (a few seconds each; it's downloaded once to `data/models/`, about 18 MB). It gives the track's
  style, one of 400 Discogs styles ("Dub Techno", "Acid House", "Broken Beat"), which replaces
  the uploader's genre in downloaded files (`[sound] write_genre`), and
  1280 numbers describing its sound. Tracks with close numbers sound alike: that's "Sounds like"
  on the track page, and how your own tags learn. Tag three tracks "Hypnotic" and the app
  suggests it for tracks that sound like them; each ✓ or ✗ teaches it more. Feel words in the old
  genres ("Techno (Raw / Deep / Hypnotic)") give the first examples. Tags go to Rekordbox and the
  players as `#hashtags` in the comment (searchable on a CDJ).
- **Sounds in a track** (`sound/ears.rs`): acid, breaks, vocal, robot voice, hoover, reese bass,
  supersaw, piano, strings and siren are found by small detectors on those 1280 numbers, every
  few seconds of the track. They learned from synthesized and sampled sounds mixed into real tracks,
  and from real tracks labelled by hand. On artists they had never heard they found 60% of the acid
  tracks, 59% of those with breaks and 82% of the vocal ones, and 4-5% of the tracks without got
  the tag wrongly: they are set to rather miss one.
  The other sounds are only tested on such mixes. ✗ on the track page removes a wrong one.
- **Energy**, 1-10: mostly what the model hears (fitted to the mood models of Essentia and to
  MuQ-MuLan, a large music model, and to tracks known to be calm or hard), plus loudness, drum hits
  per second and tempo. Before the model has heard a track, or with it switched off, only the last
  three count. On artists it hadn't learned from, it put a hard track above a calm one in 94% of
  pairs (the old rating: 85%), and 50% of a random part of a library is at 5-7 instead of 88%. It's
  relative to club music: 5 is an average track of such a library.
- **Pictures** (`crates/unz-core/src/artwork.rs`): each track gets a square picture: the file's
  cover, or the picture of the video or upload it came from (YouTube's black bars cut off). A
  downloaded file without a cover gets that picture written in (`[tagging] embed_source_art`).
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
  Tracks flagged "low quality" are left off unless you put them on anyway.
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
which is GPL-3.0. The sound model ([Essentia](https://essentia.upf.edu/models.html)'s
Discogs-EffNet) isn't part of this repository; the app downloads it on first use. It's licensed
CC BY-NC-SA 4.0: free for personal, non-commercial use. The weights of the detectors and the energy
(`crates/unz-core/src/sound/ears.bin`) are part of it. They were trained with that model, Essentia's
mood models (same licence) and [MuQ-MuLan](https://huggingface.co/openmuq/muq-mulan-large)
(CC BY-NC 4.0), so take them as non-commercial too; no samples or audio are in them. The beat
model, [Beat This!](https://github.com/CPJKU/beat_this), is built in; its licence is MIT
(`crates/unz-core/src/analysis/model/LICENSE-beat_this`).
