# 22. Work you can see: a guard, a queue, and tests that click

Code: `crates/unz-core/src/worker.rs` (`Desk`, `analyse_one`),
`crates/unz-core/src/analysis/mod.rs` (`ask`, `next_asked`), `crates/unz-app/src/data.rs`
(`Activity`), `crates/unz-app/src/audio.rs` (`Shared::fill`), `crates/unz-app/src/ui_tests.rs`.

## A sign on the door that takes itself down

Several threads analyse files. The window should say which files, right now. So a thread writes its
file into the shared state when it starts, and takes it out when it's done. The second half is
the one that gets forgotten: there are five ways out of that function, and an error is one of them.

Rust runs `drop` whenever a value goes out of scope, whichever way out was taken:

```rust
let _shown = desk.show(&path);   // the file is in the window from here...
analyse_file(conn, settings, &path, errors);
return true;                     // ...to here, or to any `?` or panic before it
```

`show` returns a `Shown`, a struct with nothing but a reference, and `impl Drop for Shown` removes
the entry. This is the same trick as a `MutexGuard`, which unlocks when it's dropped. Mind the name:
`let _shown` keeps the value until the end of the block, while `let _ =` drops it at once.

## A queue in the database

"Analyse these next" has to survive a restart and reach another thread. A table does both: the
window inserts paths, the threads take the first one that nobody works on. The row is deleted
*after* the work. If the app closes in the middle, the file is still first in line the next time.

The order in which the threads look is the whole feature: files asked for, then (only when
not paused) tracks from your lists, then the rest. "Paused" is one `if` between the first and the
second.

## Don't redraw everything for one number

The progress changes every few seconds, for hours. The track list compares a fingerprint of the
database and draws itself again only when that changed. With the progress in there it would
always change. So the progress lives in an entity of its own, `Activity`, and only the few
places that show it observe it.

## Why a volume control clicks

A speaker follows the samples. Halve them from one sample to the next and the curve gets a step, and a
step is a click. So the gain walks to its new value over 20 ms:

```rust
gain += (target - gain).clamp(-step, step);
```

`clamp` does two jobs: it limits the speed, and near the end, when the rest is smaller than a step,
it lands exactly on the target. The control's value is squared, because ears hear ratios:
half the amplitude doesn't sound half as loud.

## Tests that click

GPUI can lay out a real window without showing it. The tests in `ui_tests.rs` open the whole app
on a temporary database, click buttons by their id, and then look at the *database*:

```rust
app.click("picked-add");
app.click_label("New playlist");
assert_eq!(app.titles(list), ["Tidewater", "Lowfield"]);
```

They don't check that it looks good. They check that a click on a tick box doesn't also open the
track, which is the kind of thing that breaks quietly.

## Exercise

Make the player remember that it was muted. Decide first what should happen at the next start
(silence can look like a bug), then write the test: click `player-mute`, open a second app on
the same database, and check.
