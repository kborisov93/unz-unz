# 19. Failing without breaking things: undo, `Weak`, and locks you never give back

Code: `crates/unz-core/src/sources.rs` (`read_answer`), `crates/unz-core/src/pipeline.rs`
(`queue`), `crates/unz-core/src/slskd_manager.rs` (`Watch`, `watch`),
`crates/unz-core/src/library.rs` (`writing`), `crates/unz-core/src/update.rs` (`swap`),
`crates/unz-core/src/rekordbox/usb.rs` (`build`, `swap_in`).

A second audit found few wrong calculations. Almost everything it found was the same kind of
mistake: something outside fails (the network, a drive, a program), and the app draws the
wrong conclusion or stops halfway.

## "Nothing" and "I don't know" are different answers

When yt-dlp can't read a playlist it prints `null`. Our code looked for entries, found
none, and concluded that every track had been removed. An empty list and an unreadable list
must not look the same, and `Result` is how you say so:

```rust
if info.is_null() {
    bail!("{last}");
}
```

The same with downloads: "this peer refused" and "Soulseek isn't there" both arrived as
`Err(e)`, and both marked the file as failed. Now the error handler asks one more question
(`client.online()`) before it blames the file. When you write `if let Err(e)`, ask which
different things can end up in that `e`.

## First make the new, then swap, then delete the old

The USB export deleted the old library and then built the new one. A stick pulled out in
between had neither. The order that's safe is always the same: build beside it (`build`), put
it in place with renames, which take a moment (`swap_in`), and delete last.

The updater swaps two programs, so it can fail between them. `swap` notes each step in a
`Vec`, and on an error the list is walked backwards to undo it. That's a database
transaction by hand.

## `Weak`: watching something without keeping it alive

A thread checks every 10 seconds whether slskd still runs. If it held an `Arc<SlskdManager>`,
the manager could never be dropped, and its `Drop` is what stops slskd. So it holds a
`Weak`, which doesn't count:

```rust
let manager = Arc::downgrade(self);
loop {
    thread::sleep(CHECK_EVERY);
    let Some(m) = manager.upgrade() else { return };  // gone: so are we
    ...
}
```

It's C++'s `std::weak_ptr`, with `upgrade()` for `lock()`.

*When* to start slskd again is decided by `Watch`, a plain struct that gets the time as an
argument instead of asking the clock. So a test can play through a whole day without
internet in no time (`slskd_is_started_again_with_growing_pauses`).

## A lock around nothing, and never giving it back

`writing()` locks a `Mutex<()>`: there's no data in it, it only means "I'm changing a music
file". The guard unlocks when it's dropped ([note 17](17-threads-that-share-work.md)).

Closing the app used to wait for every thread, which could take minutes. Now it waits three
seconds and ends with the threads still running. That's fine for the database, which undoes
unfinished work, but not for a FLAC file with half its tags written. So the last thing it does:

```rust
pub fn no_more_writing() {
    std::mem::forget(writing());
}
```

`writing()` waits for a write in progress. `mem::forget` throws the guard away *without*
running its `Drop`, so the lock stays locked and no other write can start. Leaking on purpose
is safe Rust: it can't cause a use-after-free, only something that's never given back, which
is just what we want here.

## Exercise

`SILENT_LOOKS` lets someone else's slskd miss two looks before the app starts its own. Add a
test that plays a Docker restart of 40 seconds through `Watch`, looking every 10 seconds. It
fails; decide what the number should be, and what waiting longer costs someone whose slskd
is really gone.
