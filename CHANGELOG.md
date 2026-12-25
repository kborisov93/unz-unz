# Changelog

What changed in each version of unz-unz. The downloads are on the
[Releases](https://github.com/kborisov93/unz-unz/releases) page; the Windows and Mac
downloads update themselves.

## 0.1.6 (not released yet)

### Changed
- **The app asks before it updates.** It looks for a new version as soon as it starts, shows what
  changed, and lets you choose "Update now" or "Later". Before, it installed new versions by itself
  and only showed a small button at the top.

## 0.1.5 (2026-12-25)

### New
- **See and steer the analysis.** A button at the top says how many files are analysed and pauses
  or starts it. The Overview shows the files being analysed now, what's next, how many are done
  and about how long the rest takes. The track list has an Analysis column.
- **Choose what's analysed next.** Tick tracks and choose "Analyse next", or right-click one. They go
  before all others, also while the analysis is paused, so you can pause it and only do the
  tracks you pick. "Analyse again" does a track over.
- **Your own playlists**, on the new Playlists page: any tracks, in any order. Tick tracks and
  choose "Add to playlist", or right-click one; drag them into order, or sort by BPM, key or energy.
  "Put on USB" exports a playlist, and the USB page lets you tick which ones go on the stick.
  They're also written as .m3u8 files, in `_playlists/My playlists`.
- **Your whole library in the track list.** "Whole library" on the Tracks page shows every music
  file in your folders, not only the tracks from your lists: to play, to analyse and to put into
  playlists.
- **Volume and mute** in the player, and a play/pause button. The volume is remembered.

### Changed
- The tracks from your lists are analysed before the rest of your library. Before, the newest
  files went first, wherever they were from.
- `unz playlist` makes and changes playlists, `unz usb export --playlist 1` exports one, and
  `unz pause --analysis` pauses the analysis.

## 0.1.4 (2026-12-25)

### New
- **A beat grid that sits on the beat.** It's found in a new way: a small neural network
  hears where the beats and the "1" of the bar are, and the attacks of the drums place the
  lines to a few milliseconds. For vinyl rips and live drummers, the grid follows the music
  when it speeds up or slows down. Your library is analysed again in the background, which
  takes a while; cue points move to the new grid.
- **The player's waveform scrolls smoothly**, in step with the screen and, on Windows, with
  what you hear. Turn the mouse wheel on it to zoom.
- **The app hears what's in a track**: acid, breaks, vocals, robot voice, hoover, reese bass,
  supersaw, piano, strings and sirens. They show as tags in the list, the filter, on the track
  page and in the comment on USB sticks. Next to each is the time where it's clearest: click it
  to listen. The ✗ takes it off that track for good. Acid, breaks and vocals were tested on real
  tracks; the rarer sounds only on mixes made for it, so expect more mistakes there.
- **An energy rating that tells tracks apart.** It was made of loudness, drum hits and highs, and
  club music has plenty of all three, so nearly everything got 5 to 7. Now the sound model has
  the main say, and the scale is spread so that a library of club music fills it from 1 to 10.

### Changed
- Tracks get their style and sounds right after their analysis. Before, the sound model waited
  until the whole library was analysed.
- BPM, key and energy that the app wrote into a file are replaced when a new analysis finds
  something better. Values from other programs, or changed by you, stay.

### Fixed
- If the sound model couldn't be downloaded, tracks were marked as heard and never tried again.
- **Grids, cues and waveforms of many MP3s were 26 ms early in Rekordbox and on CDJs**
  (files made by the LAME encoder, which is most of them). Export your USB sticks again
  once the new analysis is done.
- **Opening the app without internet emptied your YouTube and SoundCloud sources** until
  the next good sync. A list that can't be read is now an error and changes nothing, and
  it's tried again after 10 minutes instead of 6 hours.
- **A Soulseek outage no longer costs tracks their files.** Every file found for a waiting
  track was marked as failed while Soulseek couldn't be reached. Now downloads just wait.
  The app also starts the Soulseek client again when it stops or couldn't be started.
- **Tracks with "Dub", "Edit", "Mix", "Flip" or "Version" in the artist or title** (such
  as "Quadrant Dub") were never found: every file was taken for a remix. Tracks that
  weren't found because of this are found at their next search.
- **A USB export that fails or is interrupted** leaves the library that was on the stick,
  and a first export cut short simply goes on next time.
- "Search again", "Ignore" or a corrected title during a download stops that download.
  Before, the app forgot about it while it went on.
- A damaged audio file can't crash the app any more, and a download that can't be filed
  (its folder is on a drive that isn't there) doesn't hold up the others.
- "Look for better" works for tracks that were already in your library. Your own file
  stays where it is.
- Closing the window doesn't freeze while a sync or search is running.
- Two sources with the same name get a playlist file each ("Likes", "Likes (2)").
- Covers missed while offline are fetched later, and the Waveforms view shows new tracks
  as soon as they're analysed.
- Bandcamp pages with accented or non-Latin titles could stop the whole sync.
- An update replaces both programs or neither, also while an assistant uses `unz mcp`.
- Renaming a file only from lower to upper case on Windows doesn't add "(2)".
- Deleted files don't hold up the analysis of others, and one file that can't be tagged
  doesn't stop the rest.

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
