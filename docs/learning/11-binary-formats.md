# 11. Binary file formats, described instead of parsed

Code: `crates/unz-core/src/rekordbox/anlz.rs`; the library behind it, `rbox-anlz`
(`~/.cargo/registry/src/*/rbox-anlz-*/src/sections.rs`).

## The problem

Pioneer players read a beat grid, cue points and waveforms from small binary files on the stick
(`ANLZ0000.DAT`, `.EXT`, `.2EX`). Each is a list of *sections*: a 4-letter tag (`PQTZ` beat grid,
`PCOB` cues, `PWAV` waveform…), two big-endian lengths, then the data. Nobody at Pioneer published
this; it was worked out by people comparing files (the Deep Symmetry "dysentery" project).

In C you'd write a reader and a writer by hand, with `fread`, `ntohl` and offsets, and keep
the two in step. rbox uses the `binrw` crate instead: you *describe* the layout once, as a struct,
and a derive macro generates both the reader and the writer.

## A section, described

```rust
#[binrw]
#[brw(big)]                      // all numbers big-endian
pub struct Beat {
    pub beat_number: u16,        // 1-4 within the bar
    pub tempo: u16,              // BPM × 100
    pub time: u32,               // ms from the start
}

#[binrw]
pub struct BeatGrid {
    #[br(temp)]                          // read it, check it, don't keep it
    #[br(assert(header_size == 24))]
    #[bw(calc = 24)]                     // when writing, it's always 24
    header_size: u32,
    // ...
    #[br(temp)]
    #[bw(calc = beats.len() as u32)]     // the count is derived from the Vec
    n_beats: u32,
    #[br(count = n_beats)]               // read exactly that many
    pub beats: Vec<Beat>,
}
```

- `#[br(...)]` applies when reading, `#[bw(...)]` when writing, `#[brw(...)]` both.
- `temp` + `calc` fields exist only in the file. The Rust struct has no `n_beats`, so a grid can't
  claim 10 beats while holding 9, a classic bug in hand-written writers.
- `#[brw(magic = b"PQTZ")]` on an enum variant (in `Section`) reads the 4-byte tag and picks the
  variant, much like a tagged union where the compiler checks the tag.

This is the same idea as serde (note 5): a derive macro writes the boring code from the type.

## Our side

`anlz.rs` only builds values; rbox turns them into bytes:

```rust
let beats = grid.iter().map(|(time, n)| Beat { beat_number: n as u16, tempo, time: ms(time) }).collect();
dat.set_beat_grid(BeatGrid::new(beats))?;
dat.set_hot_cues(cue_list(t, true))?;
dat.dump()?;   // writes ANLZ0000.DAT
```

The files are read back in the tests (`writes_files_that_read_back`) and by `unz usb check`
(the "Check the stick" button), and were also checked with pyrekordbox, a separate implementation in Python. Two
readers that agree are the best test we have without a CDJ.

## When the description is wrong

rbox's OneLibrary schema had a column named differently from the one its own code used
(`originalartist_id` vs `artist_id_originalArtist`), and was missing one Pioneer has
(`djPlayCount`). Both were found by comparing it with pyrekordbox's model of real files, column by
column. `usb::fix_content_table` repairs the empty table before anything is written. A format
known only from reverse engineering is a claim that has been tested, not a specification.

## Exercise

Write a test in `anlz.rs` that writes a track's files, loads the `.DAT` back with
`rbox::anlz::Anlz::load`, and checks that the 2nd beat is exactly 60000/128 ≈ 469 ms after the
first for a 128 BPM track. Done when it passes, and fails if you change `tempo` in `track()`.
