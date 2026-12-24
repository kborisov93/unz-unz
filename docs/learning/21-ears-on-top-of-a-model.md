# 21. Ears on top of a model: finding a hoover with one multiplication

Code: `crates/unz-core/src/sound/ears.rs` (the detectors and the energy),
`crates/unz-core/src/sound/tags.rs` (`with_heard`), `crates/unz-core/src/tagging/mod.rs`
(`write_fields`).

## The big model does the listening

Discogs-EffNet turns two seconds of music into 1280 numbers. Nobody told it what a hoover is,
but tracks with one get numbers that differ in a certain way from tracks without. So a detector can
be tiny: one weight per number, multiply, add up.

```rust
fn weigh(row: usize, embedding: &[f32]) -> f32 {
    let row = &WEIGHTS[row * (EMBEDDING + 1)..][..EMBEDDING + 1];
    row.iter().zip(embedding).map(|(w, x)| w * x).sum::<f32>() + row[EMBEDDING]
}
```

`[a..][..n]` reads "from `a`, then `n` of them". It's the same as `[a..a + n]` without writing
`a` twice. `sum::<f32>()` needs the type because a sum could be of another type than its parts.

Ten sounds and the energy are 56 KB, put into the program with `include_bytes!`
([note 20](20-milliseconds-and-pixels.md)). A file of bytes has no types, so a test checks that its
length is what the code expects.

## Where do 50,000 examples come from?

Nobody has a list of tracks with a hoover in them. So the examples were made: a few lines of code
make a hoover (three detuned saws, a wobbling pulse width, a pitch that falls), sample packs gave
real ones, and each was mixed into real tracks, louder and quieter. The tracks without it are the
other half of the examples. *Decoys* matter as much: ordinary basses and synths mixed in the same way.
Without them the detector learns "something was mixed in here".

## Test on artists it has never heard

Two tracks from one album share a studio, a singer and a mastering engineer. If one is in the
training and the other in the test, the detector can pass by recognising the album. So the tracks were
split by artist. The same goes for what a number means: "AUC 0.89" says how well the detector
sorts tracks, not how often a tag is right. That depends on the threshold, and the threshold is
a choice: here, rather miss an acid track than call a house track acid.

## A scale is a promise

The old energy added up loudness, drum hits and highs. All three were fine; but club music is always
loud and busy, so each was at its ceiling and everything got a 6 or a 7. Before asking "is the formula
right?", count the answers: 88% of the library had one of three values.

## Who said it?

A tag can come from the user, from the file's genre or from the ears, and they may disagree.
`with_heard` is a plain function from two lists to one: no database, so its test is a list of tags
and the expected list. The rule is in one place: what the user said wins, "no" included.

The same question came up with the tags in the files: may the app replace the energy it finds
there? Only if it wrote that value itself. `write_fields` looks up what was written last time and
compares it with what's in the file now (`is_ours`).

## Exercise

`best` takes the average of the best 7% of the snippets. What happens to a track with singing in one
breakdown of 20 seconds if you make that 50%? And what happens to a noisy techno track if you take only
the single best one? `a_sound_in_a_part_of_the_track_is_found_with_its_place` has both cases.
