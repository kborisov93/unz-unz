# Learning Rust from unz-unz

Short notes on the Rust in this project, written while it's being built. Each one is a
concept as it actually appears in our code: what it is, the C/C++ idea it's closest to,
links to the exact lines, and an optional exercise you can do in 10–15 minutes.

Read them in order; each takes about five minutes.

| # | Topic | Where it shows up |
|---|---|---|
| 1 | [Cargo, crates and the workspace](01-workspace.md) | `Cargo.toml`, `crates/` |
| 2 | [Enums and `match`](02-enums-and-match.md) | track statuses |
| 3 | [Errors: `Result`, `?` and `anyhow`](03-errors.md) | opening the database |
| 4 | [Ownership and borrowing](04-ownership-and-borrowing.md) | a real compile error we hit |
| 5 | [serde: settings from TOML, env and the database](05-serde.md) | `config.rs` |
| 6 | [Closures, statics and regexes](06-closures-and-statics.md) | the title parser |
| 7 | [GPUI: entities, contexts and async](07-gpui.md) | the app window |
| 8 | [Traits, fakes and threads](08-traits-and-threads.md) | the pipeline and the worker |
| 9 | [Blocking code in an async UI](09-blocking-code-in-an-async-ui.md) | actions, cover art, the Windows build |
| 10 | [Numbers in bulk: slices, iterators and the FFT](10-fft-and-slices.md) | the fake-lossless check |
| 11 | [Binary file formats, described instead of parsed](11-binary-formats.md) | the Pioneer analysis files |
| 12 | [Feature flags and native libraries](12-features-and-native-libraries.md) | why rusqlite had to move |
| 13 | [Running a neural network: ONNX, tract and tensors](13-running-a-neural-network.md) | the sound model |
| 14 | [Drawing your own element: GPUI's canvas](14-drawing-with-canvas.md) | waveforms and the player |
| 15 | [Learning from a few examples](15-learning-from-a-few-examples.md) | sound tags taught by example |
| 16 | [When one step fails: `?`, panics and `catch_unwind`](16-when-one-step-fails.md) | the worker that stopped |
| 17 | [Threads that share work: lanes, claims and `Drop`](17-threads-that-share-work.md) | analysis in parallel |
| 18 | [Trusting what comes from outside: callbacks into C, paths and checksums](18-trusting-what-comes-from-outside.md) | the audit fixes |
| 19 | [Failing without breaking things: undo, `Weak`, and locks you never give back](19-failing-without-breaking-things.md) | the second audit's fixes |
| 20 | [Milliseconds and pixels: a beat grid that fits, a waveform that glides](20-milliseconds-and-pixels.md) | the new beat grid and the smooth waveform |
| 21 | [Ears on top of a model: finding a hoover with one multiplication](21-ears-on-top-of-a-model.md) | sounds in a track, and the new energy rating |
| 22 | [Work you can see: a guard, a queue, and tests that click](22-work-you-can-see.md) | seeing and steering the analysis, the volume, tests of the pages |

## Running things

```sh
cargo test                  # all tests (core logic; fast)
cargo run -p unz-app        # the desktop app, from the repository root
cargo clippy                # extra lints: worth reading, often teaches idioms

# rebuild and restart the app whenever a .rs file is saved
# (once: cargo install watchexec-cli)
watchexec -r -e rs -- cargo run -p unz-app
```

The first build takes a few minutes (it compiles GPUI). After that, rebuilds take seconds.

## Exercises

Each note ends with one. They are real improvements, sized to be finished in one sitting,
and each comes with a way to know you're done (usually a test that passes). Nothing breaks
if you skip them.

## Further reading

- [The Rust Book](https://doc.rust-lang.org/book/): the official guide. The chapter
  numbers in these notes refer to it.
- [Rust by Example](https://doc.rust-lang.org/rust-by-example/): the same topics as small programs.
- [GPUI Kit docs](https://gpui-kit.com): the UI library.
