# 8. Traits, fakes and threads

Code: `crates/unz-core/src/pipeline.rs`, `sources.rs`, `sync.rs`, `worker.rs`.

## A trait so tests don't need the network

The pipeline talks to slskd, and slskd talks to the real Soulseek network. Tests must not
do that. So the pipeline doesn't take an `SlskdClient`; it takes anything that can do
the four things it needs:

```rust
pub trait Soulseek {
    fn search(&self, text: &str, limits: &SearchLimits) -> Result<Vec<SearchResponse>>;
    fn enqueue_download(&self, username: &str, filename: &str, size: i64) -> Result<()>;
    fn downloads(&self) -> Result<Vec<Transfer>>;
    fn cancel_download(&self, username: &str, transfer_id: &str) -> Result<()>;
}

pub struct Pipeline<S: Soulseek> { client: S, /* ... */ }
```

`SlskdClient` implements it for real; the tests have a `FakeSlskd` that returns prepared
answers and records what was asked. `Pipeline<S>` is *generic*: the compiler makes one copy
of the pipeline code for each `S` it's used with, so there's no cost at run time.
(Book ch. 10.2.)

The sources do the same with `trait Fetcher`. There, `sync_all` doesn't know in advance
which kind of source comes next, so it uses `Box<dyn Fetcher>`: a pointer to *some* type
that implements `Fetcher`, decided at run time (book ch. 18.2). Rule of thumb: generics
when the type is fixed when you write the code, `dyn` when it depends on data.

## `RefCell`: changing things behind `&self`

The trait methods take `&self` (a shared borrow), but the fake wants to *record* each
call, which means changing itself. `RefCell` moves the borrow check from compile time to
run time:

```rust
struct FakeFetcher { known_seen: RefCell<Option<HashSet<String>>> }
// inside fn fetch(&self, ...):
*self.known_seen.borrow_mut() = Some(known.clone());
```

If two `borrow_mut()`s were alive at once, the program would panic instead of failing to
compile. Fine for small test fakes; in real code prefer designs that don't need it.
(Book ch. 15.5.)

## Threads that share state

The worker runs on its own thread so the window never freezes. The window needs to read
what the worker is doing, so both hold the same state:

```rust
let state = Arc::new(Mutex::new(WorkerState::default()));
let for_thread = state.clone();          // a second handle, not a copy of the data
thread::spawn(move || run(&for_thread));  // `move`: the thread owns its handle
// later, on the window's side:
let snapshot = state.lock().unwrap().clone();
```

- `Arc` ("atomically reference counted") lets several threads own one value; it's freed
  when the last handle goes.
- `Mutex` lets only one thread at a time look inside. `lock()` returns a guard; the lock
  is released when the guard goes out of scope. Keep that scope short.
- The compiler refuses to send something to another thread unless it's safe (`Send`).
  That's why this file has no data races: they don't compile. (Book ch. 16.)

To stop the worker quickly even while it sleeps between ticks, it waits on a `Condvar`
with a timeout instead of `thread::sleep`; `Drop for Worker` sets the stop flag and wakes
it. `Drop` is Rust's "destructor": it runs when the value goes away, so closing the window
stops the worker and then slskd, in that order (fields are dropped top to bottom).

## Blocking code, on purpose

Rust has `async`, but this project uses plain blocking calls (`ureq`, `std::process`) on
background threads. One search at a time doesn't need thousands of concurrent
connections, and blocking code reads top to bottom. `thread::scope` runs the six yt-dlp
lookups in parallel and guarantees they've finished before the function returns, so the
threads can borrow local variables.

## Exercise

`sync.rs` has no test for a source whose item changes *position* in the list. Add one:
sync `[a, b]`, then `[b, a]`, and check that `source_items.position` is 0 for `b` and
1 for `a` afterwards. Done when `cargo test sync` passes with your new test.
