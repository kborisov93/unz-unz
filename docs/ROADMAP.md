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

## Then: quality check ("spec check")

A file's extension and reported bitrate don't prove its quality. A FLAC made from an MP3
(a "fake lossless" or transcode) looks fine on Soulseek, but it has the MP3's missing highs.
After a download and before import, check that the file is what it claims:

- **Spectral cutoff.** Decode about 30 s from the middle of the track (ffmpeg, or soundfile for FLAC/WAV/AIFF).
  Find the frequency above which energy drops to the noise floor.
  - Real CD-quality lossless reaches about 20-22 kHz.
  - MP3 320 cuts near 20 kHz; V0 near 19.5 kHz; 256 kbps near 19 kHz; 192 kbps near 18-19 kHz; 128 kbps near 16 kHz.
  - A "lossless" file that cuts off at 16-19.5 kHz is a transcode.
  - The same check on a "320" MP3 catches upsampled 128s.
- **Container vs stream.** Compare bit depth and sample rate with what slskd reported.
  For example, a "24/96" file that only holds 16-bit data has its low 8 bits zero or dithered noise.
- **Bitrate sanity.**
  - FLAC that compresses far better than music normally does (under about 400 kbps at 44.1/16) hints at a lossy source.
  - An MP3 header that disagrees with the bitrate the peer reported.
- **Result.** Store the verdict, cutoff frequency and a spectrogram PNG for each download, and show them on the track page.
  - A failed check marks the candidate `failed` ("transcode, cutoff 16.1 kHz"). The pipeline then tries the next
    peer, like any failed download. Optionally it also remembers peers that keep sharing transcodes.
  - Thresholds go in `[quality]`. There is a switch to only flag files instead of rejecting them.
- Run the same check over files already in the library (`unz check`), to find old fakes.
- Decoding is already there (the player uses symphonia), so no ffmpeg is needed.

## Later

- **Analysis**:
  - BPM and beat grid;
  - musical key in Camelot notation;
  - loudness (LUFS);
  - energy.
- **Cue points and loops**:
  - Hot cues at phrase starts (intro, first drop, breakdown, outro), from beat tracking and novelty or segment detection.
  - Memory cues and an intro loop for mixing in.
- **Rekordbox export**:
  - A `rekordbox.xml` (File > Import collection in Rekordbox) with tracks, playlists (one per source, as with the
    .m3u8 files today), beat grid, key and cues.
  - Later, maybe write straight to Rekordbox's `master.db` (an encrypted SQLite database).
- **Playlists by metadata**: smart playlists from what the sources and tags say (genre, label, release year,
  date added, source), on top of the per-source playlists.
- **Previews before download**: a few seconds of a candidate file from the peer, to judge near misses by ear.
