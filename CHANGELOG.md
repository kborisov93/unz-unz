# Changelog

What changed in each version of unz-unz. The downloads are on the
[Releases](https://github.com/kborisov93/unz-unz/releases) page; the Windows and Mac
downloads update themselves.

## 0.1.3 (2026-12-16)

### Faster
- **More downloads at once.** A download waiting in another person's upload queue no
  longer holds up the rest. Measured on an older library, such waits used 87% of the
  download slots while found tracks queued behind them. Now up to 5 download at once, and
  up to 10 more can wait in other people's queues meanwhile.
- **Analysis in parallel.** Tempo, key, waveform and the sound model run on their own
  threads, several files at once, without waiting for searches. 36 tracks took 28 seconds
  instead of at least 12 minutes; a library of 3,000 files takes under an hour instead of
  days. Pictures and online tags have their own thread too.
- The Worker panel shows how many files are analysed at once, and how many searches the
  last 24 hours used. When the daily limit stops searching, it says so.

### New
- **Choose what you share on Soulseek.** Settings → Library → "Shared on Soulseek": the
  download folder at first. Add more folders or change it, like in the Soulseek app. The
  Worker panel and Settings show how many files are shared.
- **An MCP server** (`unz mcp`) lets an AI assistant such as Claude look through the
  library and fix things in bulk: wrong artists, searches that need other words, sources
  to pause. See the README for setup.
- The track page shows **Open on YouTube** (or SoundCloud, Bandcamp, Spotify) at the top,
  with a button that copies the link. Each source's link in "Where it's from" can be
  selected and copied.

### Fixed
- **Your downloads weren't shared.** slskd looks at the shared folder only when it starts,
  and on a first start the folder is still empty. So others saw 0 files, and some sent
  messages asking you to share. Now it looks again whenever new tracks arrive (at most every
  10 minutes), and every 6 hours.
- **Titles written "Artist -- Title"** (a double dash) got the channel's name as artist,
  so they were searched for under the wrong name. Tracks saved that way are corrected
  and searched for again.
- The Windows download finds its settings and library from its own folder, even when
  it's started from somewhere else (a shortcut, or an assistant).

## 0.1.2 (2026-12-16)

### New
- **What's new:** after an update, the app shows what changed, once. Settings shows the
  version you're running, with a "What's new" button for the whole list.
- **Folder buttons:** "Choose…" opens your computer's folder dialog for the download
  folder, the folders to look in for tracks you already have, each source's folder and
  the USB stick. Typing or pasting a folder still works.
- **Copy from Activity:** the lines can be selected and copied, and a Copy button copies
  the recent activity in one go. Long lines are no longer cut off. Error messages
  elsewhere can be selected too.

### Fixed
- **A YouTube playlist with the same video in it twice couldn't be synced** ("UNIQUE
  constraint failed"). The repeat is now skipped.
- Windows: syncing no longer flashes black console windows, and the Soulseek client runs
  without one.

## 0.1.1 (2026-12-16)

### New
- **Spotify playlists and albums** can be added as sources, like YouTube and SoundCloud
  lists. No Spotify account or setup is needed. Only public lists work, and only the
  first 100 tracks of a list are seen (Spotify's own API now needs Premium and a
  developer app for each user).
- **A Mac version:** one app for Apple Silicon and Intel Macs, which updates itself
  like the Windows version. It isn't signed by Apple, so it has to be opened once with
  right-click → Open.
- **A log file**, `data/unz.log` (Settings → "Show the log file"). If something goes
  wrong, it says what; please send it along with a problem report.
- This changelog.

### Fixed
- **Downloads could stop after the first track.** A problem in one part of the
  background work (a download that couldn't be checked, a file the analysis choked on,
  a playlist that couldn't be written) stopped the rest of that round, and a crash
  stopped the background work for good while the window still said "Sync on". Now each
  part runs on its own: a failure is shown and logged, and the rest carries on. A file
  that crashes the analysis is marked and not tried again in a loop.
- Windows: file paths in the app and in the database are plain `C:\…` paths.

## 0.1.0 (2026-12-14)

The first release, with a Windows download.

- Sync YouTube playlists, SoundCloud likes and sets, and Bandcamp wishlists; find each
  track on Soulseek (through slskd) and download the best copy: lossless if there is
  one, else MP3 320.
- Spot fake lossless files and audible quality loss by their spectrum, and keep
  looking for a better copy; low-quality files are kept off the USB unless accepted.
- Analysis: tempo, beat grid, key, energy, waveform and cue points.
- Sound tags: styles and vocals from a music model, and your own tags taught by
  example ("more like this").
- Tidy tags and file names from online metadata (MusicBrainz, Discogs, Bandcamp).
- Rekordbox: write USB sticks for Pioneer CDJs, or a rekordbox.xml.
- The app: a track list with artwork and waveforms, choosable columns, track details
  beside the list, a player with a mini bar and a deck view.
- The Windows download updates itself.
