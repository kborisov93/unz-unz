# 16. When one step fails: `?`, panics and `catch_unwind`

Code: `crates/unz-core/src/worker.rs` (`step`), `crates/unz-core/src/pipeline.rs` (`tick`).

## The bug

A user reported: "it downloaded 1 song and it stopped". The worker is a loop that, every few
seconds, does a round of chores: scan the library, sync the lists, check and start downloads,
write playlists, analyse one new file, and so on. It was written like this:

```rust
fn round(&self) -> Result<()> {
    scan(&conn)?;
    pipe.tick()?;        // check downloads, start new ones, search
    analysis::next(&conn)?;
    // ...
    Ok(())
}
```

`?` means "if this failed, return the error now" ([note 3](03-errors.md)). That's right
when the later lines *need* the earlier ones. Here they don't: a playlist that can't be
written has nothing to do with starting the next download. One failing chore ended every
round before the downloads started, so the first track came in and nothing else ever did.

## Errors: keep going, remember what went wrong

Each chore now runs on its own, and its error is collected instead of returned:

```rust
let mut errors = Vec::new();
step("scan", &mut errors, || scan(&conn));
step("downloads", &mut errors, || pipe.tick());
step("analysis", &mut errors, || analyse_next(&conn));
state.last_error = (!errors.is_empty()).then(|| errors.join("; "));
```

`step` takes a *closure* (`|| ...`, [note 6](06-closures-and-statics.md)): a piece of
code to run later, inside `step`, which decides what to do with its result. `Option<T>`
comes back, so a chore that produces something (the next file to analyse) can still hand
it on: `if let Some(file) = step(...)`.

## Panics: the other way to fail

A `Result` is an error the code *expected*. A **panic** is one it didn't: an index past
the end of a slice, an `unwrap()` on `None`, a bug in a library decoding a broken file.
Like an uncaught C++ exception, it unwinds the stack, running destructors (`Drop`), up to
the top of the thread, and then the thread ends. The main window kept running, still
showing "Sync on", while the thread doing the work was gone.

`std::panic::catch_unwind` is the `try { } catch (...)` for panics:

```rust
match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
    Ok(Ok(value)) => Some(value),          // the chore worked
    Ok(Err(e)) => { /* an error: log it, remember it */ None }
    Err(panic) => { /* a panic: the same, with the panic's message */ None }
}
```

- The panic's message arrives as `Box<dyn Any>`: a value of *some* type. `downcast_ref`
  asks "is it a `&str`? a `String`?", because `panic!("text")` makes the first and
  `panic!("{x}")` the second.
- `AssertUnwindSafe` is us promising that a half-finished chore doesn't leave shared
  data broken. That's true here: the state lives in the database, and SQLite rolls back
  an unfinished transaction.
- Rust's own advice is not to use panics as exceptions. This isn't that: it's a safety
  net at the very top of a long-running thread, so one bug costs one chore instead of
  the whole worker.

A file that makes the analysis panic would panic again every few seconds, so after a
crash it's marked as failed (`analysis::mark_failed`) and the worker moves on.

## Seeing it afterwards: the log file

The Windows app has no terminal, so `log::warn!` lines went nowhere. The app now also writes
them to `data/unz.log` (`crates/unz-app/src/logging.rs`), with a *panic hook*
(`std::panic::set_hook`): a function Rust calls on every panic, before unwinding, so
even a crash outside the worker leaves a line in the file.

## Exercise

The test `a_failing_part_of_the_round_does_not_stop_the_rest` in `pipeline.rs` makes the fake
slskd ([note 8](08-traits-and-threads.md)) fail to list downloads, and checks that the round
still searches and starts the next download. Put the old `?` chain back in `tick` and watch the
test fail; then write a similar one for the worker, where a chore panics.
