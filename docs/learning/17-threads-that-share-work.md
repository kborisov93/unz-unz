# 17. Threads that share work: lanes, claims and `Drop`

Code: `crates/unz-core/src/worker.rs` (`Lane`, `analyse_one`), `crates/unz-core/src/analysis/mod.rs` (`claim`).

## The problem

The worker did everything on one thread, in rounds of 10 seconds: search one track, check
the downloads, analyse one file, fetch one picture. Analysing a file takes about 2.5 s of
computing; a search waits up to 15 s for answers. So a library of 3,000 files was analysed
at one file per round: the better part of a day, twice (the sound model came after).

## Lanes

Work that doesn't need Soulseek now runs on threads of its own, each a `Lane`: a loop that
does one piece of work, and sleeps a round only when there was nothing to do.

```rust
fn run(self, mut work: impl FnMut(&Connection, &Settings, &mut Vec<String>) -> bool) {
    while !self.control.stopped() {
        let busy = work(&conn, &settings, &mut errors);
        if !busy { self.control.sleep(tick); }
    }
}
```

- `work` is a *closure* ([note 6](06-closures-and-statics.md)) passed in by the caller:
  the analysis lanes get `analyse_one`, the lookup lane a closure that also keeps a
  little state of its own (`tried`). `FnMut` because it may change what it captured.
- Each thread opens its **own database connection**: a SQLite connection may only be
  used by one thread at a time. SQLite's WAL mode lets them read while another writes,
  and `busy_timeout` makes a writer wait for its turn instead of failing.
- `Arc<Control>` is shared by all threads ([note 8](08-traits-and-threads.md)): one
  `stop` flag and one `Condvar` wake them all when the app closes.

## Claims: two threads, one file?

Four analysis lanes ask the database "which file is next?" at the same moment and may all
get the same answer. A shared set of files being worked on fixes that:

```rust
static CLAIMED: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

pub fn claim(path: &Path) -> Option<Claim> {
    let mut set = CLAIMED.lock().unwrap();
    set.get_or_insert_with(HashSet::new)
        .insert(path.to_path_buf())          // false if it was already there
        .then(|| Claim(path.to_path_buf()))  // Some(Claim) only for the first
}
```

The lane that gets `None` just asks again; the query skips claimed files.

## Letting go with `Drop`

Who removes the file from the set when the work is done, or fails, or panics halfway?
Nobody has to remember: `Claim` implements `Drop`, which Rust runs when the value goes out
of scope, on every path out, including a panic unwinding through it. It's C++'s RAII, the
way `std::lock_guard` unlocks a mutex.

```rust
impl Drop for Claim {
    fn drop(&mut self) {
        if let Some(set) = CLAIMED.lock().unwrap().as_mut() {
            set.remove(&self.0);
        }
    }
}

let Some(_claim) = analysis::claim(&path) else { return true };
// ... work on the file; the claim ends at the closing brace
```

`_claim`, not `_`: a variable named `_` is dropped *immediately*, which would let go of
the file before the work starts. A leading underscore only says "unused, on purpose".

## Exercise

`analysis_pace` in `worker.rs` times the lanes on a folder of music (it's `#[ignore]`d:
run it as its comment says, on copies). Try `UNZ_BENCH_THREADS=1, 2, 4, 8`: where does
it stop getting faster, and why might more threads than cores not help?
