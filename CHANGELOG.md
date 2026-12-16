# Changelog

What changed in each version of unz-unz. The downloads are on the
[Releases](https://github.com/kborisov93/unz-unz/releases) page; the Windows and Mac
downloads update themselves.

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
