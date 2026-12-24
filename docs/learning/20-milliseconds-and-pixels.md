# 20. Milliseconds and pixels: a beat grid that fits, a waveform that glides

Code: `crates/unz-core/src/analysis/beats.rs`, `beat_model.rs` and `grid.rs` (the grid),
`crates/unz-core/src/rekordbox/mod.rs` (`lead_s`), `crates/unz-app/src/waveform_view.rs`
(`Scroll`, `cover`), `crates/unz-app/src/player.rs` (`Clock`).

## Measure against the thing itself

The old grid was compared with Rekordbox's, which is often wrong too. So the yardstick became
the sound: find where each drum hit starts, without knowing any grid, and see how far the
lines are from the hits. Of the old grid, 12% was within 5 ms; of Rekordbox's, 35%; of the
new one, 94%. Half of the 240 tracks were kept away until the end: a method that only
works on the tracks it was made with shows itself there.

## Two tools, each for what it's good at

A neural network knows music. It hears that the snare is on 2 and 4, so the beat is *here* and
not half a beat later. But it answers 50 times a second, so it's only right to 10-20 ms.
The attack curve (`Attacks`) is exact to a millisecond, and knows nothing about music. So the
network says which beat, and the attacks say where exactly.

The search for "where" tries thousands of grids and keeps the one whose lines collect the most
attack. A closure makes that readable; it borrows `weights` and `guess` from around it:

```rust
let collect = |curve: &[f32], longer: f64, shift: f64| -> f64 { ... };
```

## A model inside the program

```rust
const MODEL: &[u8] = include_bytes!("model/beat_this_small0.onnx");
static PLAN: LazyLock<Result<Plan, String>> = LazyLock::new(|| load().map_err(...));
```

`include_bytes!` puts a file into the program when it's compiled: 9 MB more, and nothing to
download or to go missing. `LazyLock` runs `load` once, when the first thread asks; the others
wait. The error is kept as a `String` because an `anyhow::Error` can't be copied out again
for every caller.

## One type instead of two numbers

A grid was a tempo and a start, and five places calculated `start + k * 60.0 / bpm`. With a
grid that bends all five would be wrong. Now `BeatGrid` has `time_of(beat)` and
`beat_at(time)`, and nobody else knows what's inside. Its test goes there and back again:
`beat_at(time_of(x)) == x`.

## Smooth means nobody rounds by themselves

GPUI puts each rectangle on whole pixels. When a waveform of 500 bars moves by a third of a
pixel, some bars jump and others don't: it wobbles. So now nothing moves. There's one rectangle per
column of pixels, always in the same place, and `Scroll::heights` works out how high the wave is
there. A thin line can't change its height, so it's shared between two columns: at 10.25
it's 75% in column 10 and 25% in column 11 (`cover`).

Time has the same problem. The sound system reports its position in steps. `Clock` runs by itself
and is only drawn gently towards the reports. As in [note 19](19-failing-without-breaking-things.md),
it gets the time as an argument, so a test can play ten seconds in no time and check that every
frame's step is even.

## 26 milliseconds

An MP3 made by LAME starts with a frame that holds facts, not music. We skip it; Rekordbox plays
it as 1152 samples of silence. Neither is wrong, but a grid moved from one to the other is 26 ms
off. It showed up as two heaps in the differences: files at 2 ms and files at 28 ms. If an
error has two heaps, look for what the files in each have in common.

## Exercise

`ZOOM_RANGE` lets you zoom in to half a bar either side. The stored waveform has 150 slices a
second. How many pixels wide is one slice then, on a waveform 1000 pixels wide at 125 BPM?
What would you change to see more detail, and how many bytes would it cost per track?
