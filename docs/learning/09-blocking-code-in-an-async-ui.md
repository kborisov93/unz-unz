# 9. Blocking code in an async UI, and building for other systems

Code: `crates/unz-app/src/data.rs`, `http.rs`, `player.rs`, `tracks.rs`; `crates/unz-core/src/bandcamp.rs`.

## The window must never wait

GPUI draws the window on one thread. If that thread waits, for a database query, a network
request or a disk, the window freezes. unz-core is written in plain *blocking* Rust (it calls
`ureq` and `rusqlite` and simply waits for the answer), which is simpler to write and test.
The app has to keep that waiting off the window's thread.

`AppData::run` in `data.rs` is the one place that does it:

```rust
pub fn run(&mut self, cx: &mut Context<Self>,
           change: impl FnOnce(&Database, &Settings) -> Result<Option<String>> + Send + 'static) {
    let (db, settings) = (self.db.clone(), self.snapshot.settings.clone());
    cx.spawn(async move |this, cx| {
        let result = cx.background_spawn(async move { change(&db, &settings) }).await;
        this.update(cx, |data, cx| { /* show the result, reload */ }).ok();
    })
    .detach();
}
```

- `cx.spawn` starts a *task* on the window's thread. It can `.await` without blocking: while
  it waits, the thread goes on drawing.
- `cx.background_spawn` runs the closure on a pool of other threads. Blocking there is fine.
- `this` is a *weak* handle to the `AppData`: if the window closed meanwhile, `update` fails
  and the result is dropped instead of crashing.
- `+ Send + 'static` on the closure: it moves to another thread (`Send`), and it may outlive
  the function that started it (`'static`), so it can't borrow anything. It owns clones.
  That is why `db` and `settings` are cloned first (book ch. 16.1).

Every button that changes something calls `data.change(cx, move |conn| actions::ignore(conn, id))`
(a shorter `run`), so no page ever touches the database on the window's thread.

## Turning a blocking call into a future

GPUI fetches cover art itself (`img("https://…")`), through an `HttpClient` the app gives it.
Its `send` must return a *future* (a value that is "ready later"), but `ureq` blocks. `http.rs`
bridges the two with a thread and a one-shot channel:

```rust
let (tx, rx) = futures::channel::oneshot::channel();
std::thread::spawn(move || {
    let result = fetch(&uri);   // blocks this thread only
    tx.send(result).ok();
});
Box::pin(async move { rx.await? })  // ready when the thread sends
```

A channel has two ends: `tx` (transmit) moves into the thread, `rx` (receive) stays in the
future. Awaiting `rx` costs nothing while it waits. `Box::pin` puts the future on the heap
and promises it won't move, which `async` code needs (Rust reference: `Pin`).

## Stopping a click from bubbling up

A row of the track table opens the track when clicked. The ▶ button inside the row must play
the file *without* also opening the track. GPUI sends a click to the innermost element first,
then to each parent, like a browser. `cx.stop_propagation()` in the button's handler ends it
there:

```rust
.on_click(move |_, window, cx| {
    cx.stop_propagation(); // don't open the track as well
    player.update(cx, |p, cx| p.play(path.clone().into(), label.clone(), id, hint, window, cx));
})
```

## Checking the Windows build from Linux

Rust compiles for other systems ("targets") from the same machine. `rustup target add
x86_64-pc-windows-gnu` downloads the standard library for Windows, and then

```sh
cargo check --target x86_64-pc-windows-gnu --workspace
```

type-checks everything as if on Windows, including code under `#[cfg(not(target_os = "linux"))]`,
which a Linux build never looks at. That is how a mistake in the Windows sound output
(`&config` where cpal 0.18 wants `config`) was found without a Windows machine.

Two things need more than Rust:
- Crates with C code (SQLite, the TLS library) compile it with a C compiler for Windows. The
  prebuilt [llvm-mingw](https://github.com/mstorsjo/llvm-mingw) toolchain provides one,
  without installing anything system-wide: unpack it and put its `bin/` on the `PATH`.
- A *release* build of GPUI for Windows precompiles its shaders with `fxc.exe`, a Windows-only
  tool. Debug builds compile them when the app starts, so they build anywhere.

## Exercise

`tracks.rs` shows "retry in 3d" in the Note column, but only for `not_found` and `failed`
tracks. Ignored tracks have no retry, but they do have a reason (`error`, e.g. "longer than
20 minutes"), and it's already shown. Add a tooltip to the Note cell that shows the whole
text when it's cut off (look at how `Button::tooltip` is used, and at `div().id(...).tooltip(...)`
in GPUI). Done when hovering a long note in the running app shows it in full.
