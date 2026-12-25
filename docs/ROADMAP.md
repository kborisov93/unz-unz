# Roadmap

## Done: the Rust desktop app

unz-unz started as a Python program with a web dashboard. It is now a Rust desktop app
(GPUI Kit) with the same features, on the same database format:

- [x] Workspace, database (same schema), settings (same files and variables), title parser
  (checked against the Python output on 70 titles)
- [x] Matcher (scoring Soulseek files), checked against the Python output on 186 files and 52 rankings
- [x] slskd client and the built-in slskd manager (downloads and runs slskd)
- [x] Sources: YouTube and SoundCloud through yt-dlp (downloaded and updated by the app), and
  Bandcamp wishlists (a sync of the real lists gave exactly the same database rows as Python)
- [x] Sync, the search/download pipeline, library import and tags, library scan, playlists
- [x] The background worker inside the app
- [x] Window: overview (worker, now, activity, review, recently imported), track list, review
  list, track page (candidates, picking, editing, own search words), sources, settings and
  first-run setup, a player for local files
- [x] Command line (`unz`): every command the Python one had, plus `unz run` without the window
- [ ] Packaging: ready-made downloads per OS (needs a Windows machine or CI for the release
  build's shaders), so nobody has to install Rust

## Done: the DJ side

- [x] **Quality check** (`quality.rs`): each download's spectrum is checked before import. A
  lossless file or "320" MP3 with an MP3's sharp cutoff is a fake; it's deleted and the next
  candidate is tried (or only marked, by setting). Library files are checked in the background.
  Spectrograms on the track page; `unz check`.
- [x] **Analysis** (`analysis/`, pure Rust on realfft): tempo and a beat grid (straight, or bending) with the
  downbeat, key (Camelot / musical / Open Key), energy 1-10 and loudness, a 3-band waveform, and
  cue points at phrase changes (hot cues for start, drop and mix-out, memory cues, an 8-bar intro
  loop). `unz analyze --compare` measures it against existing tags.
- [x] **Tags** (`tagging/`): BPM, key and energy into the files; MusicBrainz (album, label, year,
  genre, ISRC, catalog number, Cover Art Archive covers), Discogs with a personal token, Bandcamp
  data; tidy artist/title names and file names. Differences are shown on the track page.
- [x] **Rekordbox export** (`rekordbox/`): `rekordbox.xml`, and USB sticks written directly in both
  formats, the Device Library (`export.pdb`) and OneLibrary (`exportLibrary.db`), with ANLZ files
  (grid, cues, loops, waveforms) and covers. Incremental updates, Rekordbox's own sticks kept.

## Done: better copies, a calmer window, and sound tags

- [x] **Better versions** (`pipeline.rs`): a download you'd hear the loss in (cut below 19 kHz)
  is kept and the other files found are tried one by one; a better one replaces it. If none is
  better, it's flagged and left off USB sticks until you say otherwise. A FLAC made from a good
  MP3 waits for real lossless without being flagged. "Look again" searches later. The analysis
  runs right after each download.
- [x] **The window**: track details beside the list (resizable), a track page that shows what
  matters and folds the rest, column widths that stay, a labelled Sync on/off button, list and
  waveform views of the track list, and a player with a mini and a deck view (waveform, beat
  grid, cues, click to seek).
- [x] **Pictures** (`artwork.rs`): the file's cover or the source's picture for every track,
  written into downloaded files that have none.
- [x] **Sound** (`sound/`): Essentia's Discogs-EffNet model run in Rust (tract), with the mel
  front end matched to Essentia's. Style (replaces the genre), vocals, "sounds like", and your
  own tags taught by example, written to the players as #hashtags. Sounds in a track (acid, breaks,
  vocal, hoover, reese, supersaw, piano, strings, siren, robot voice) and the energy come from
  small detectors on the same numbers (`ears.rs`).

## Done: steering the analysis, and your own playlists

- [x] **The analysis** can be seen (header, Overview, a column in the list), paused, and told which
  tracks to do next (`analysis_queue`).
- [x] **Your own playlists** (`own_playlists.rs`) from the whole library, in any order, on the stick and
  as .m3u8. A file that isn't from a list becomes a track of the kind "file" when it's used.
- [x] **Volume and mute** in the player.
- [x] **Tests of the pages** (`ui_tests.rs`), clicked through in a window that isn't shown.

## Next

- **More for playlists:** folders, previous/next in the player, and taking a playlist over from Rekordbox.
- **My Tags on the stick.** OneLibrary has "My Tag" (the CDJ-3000X filters by it); the sound
  tags go into the comment for now. rbox reads My Tags; writing them needs a look at its tables.
- **Mood and feel heads.** Essentia has small models on the same embeddings (danceability,
  mood, "dark/bright", "acoustic/electronic"); each is a few hundred KB and would add ready-made
  tags without examples.
- **Better ears for the rare sounds.** Hoover, reese, supersaw, piano, strings, siren and robot voice
  were only tested on mixes. The ✓ and ✗ on real tracks are the examples to train and test them
  with. Organs and rave stabs were tried and left out: too unsure.
- **A tag that's mostly one style.** When a tag's examples are mostly one style, suggest the
  other tracks of that style first (and say why).
- **A real stick in a real player.** Everything is checked by reading it back with two libraries
  (rbox, pyrekordbox), not yet on a CDJ. Things to look at there: the colour waveforms, cue
  positions on MP3s (players count MP3 frames differently), and the OneLibrary cue rows.
- **Better keys.** 44% exact on a test library; most misses are a Camelot neighbour. Try a
  harmonic-sum chromagram and an EDM-trained profile set.
- **Playlists by metadata**: smart playlists from what the sources and tags say (genre, label, release year,
  date added, source), on top of the per-source playlists, also on the stick.
- **Previews before download**: a few seconds of a candidate file from the peer, to judge near misses by ear.
- **Maybe:** write into Rekordbox's own `master.db` (rbox can), so tracks appear in Rekordbox
  with their analysis without an XML import.
