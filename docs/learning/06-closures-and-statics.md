# 6. Closures, statics and regexes

**Closures.** `|m: &Captures| { ... }` is an anonymous function that can use variables from
around it, like a C++ lambda. The difference is that Rust works out *how* it captures each
variable (borrow, mutable borrow, or move) and checks it. `move |..|` forces taking
ownership, which is needed when the closure outlives the current function, as with
callbacks in the UI.

**In unz-unz.** [`normalize.rs`](../../crates/unz-core/src/normalize.rs), `strip_groups`
(line 146): `GROUP_RE.replace_all(&text, |m: &Captures| { ... })` calls the closure for every
`(...)` or `[...]` group in a title and replaces it with what the closure returns. The
closure *mutably* borrows `mix`, a local variable outside it, to remember a "(Halvard Edit)"
it found. That's allowed because nothing else touches `mix` while `replace_all` runs.
Python needed `nonlocal mix` for the same thing.

**Statics and `LazyLock`.** A regex should be compiled once, not on every call. The
`re!` macro (line 24) declares

```rust
static MIX_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(...).unwrap());
```

A `static` lives for the whole program. `LazyLock` runs the closure the first time
`MIX_RE` is used, thread-safely, and hands out the same `Regex` afterwards. It's the C++
function-local `static` (the "magic static"), declared at module level.

**Porting from Python safely: golden tests.** The parser is a line-by-line port of
`normalize.py`. To be sure it behaves *identically*, the Python version wrote its output for
70 realistic titles to `tests/fixtures/normalize_golden.json`, and
[`tests/normalize_golden.rs`](../../crates/unz-core/tests/normalize_golden.rs) checks the Rust
output against every one. It passed on the first run. A port without such a test would
silently differ on some odd title.

**Read more:** Rust Book ch. 13.1 (closures); [regex crate docs](https://docs.rs/regex) (syntax
is close to Python's, without look-around and back-references).

### Exercise

`fold("Rhäa")` gives `"rhaa"`. Add three of your own titles to the `CASES` table in the
`tests` module at the bottom of `normalize.rs`, in the same format: a remix with
"feat.", a vinyl position like "B2.", and something with a catalog number in brackets.
Predict the result first, then run `cargo test -p unz-core parses_messy_titles`.
