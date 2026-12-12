# 3. Errors: `Result`, `?` and `anyhow`

**The idea.** Rust has no exceptions. A function that can fail returns
`Result<T, E>`, an enum of `Ok(T)` or `Err(E)`. The `?` operator after a call means "if this
is an `Err`, return it from my function right now; otherwise give me the value". So the
happy path reads straight down, and every place that can fail is marked with a `?` you
can see.

[`anyhow`](https://docs.rs/anyhow) provides one error type that can hold any error,
plus `.context("what we were doing")` to add a readable line on top. Printing the error
with `{:#}` shows the whole chain: `Couldn't read the database: opening data/unz.db: unable
to open database file`.

**In unz-unz.**

- [`db.rs`](../../crates/unz-core/src/db.rs), `Database::open` and `connect` (line 39): every
  fallible step ends in `?`, and `with_context(|| format!(...))` names the file, so the
  message says *which* file couldn't be opened.
- [`main.rs`](../../crates/unz-app/src/main.rs): `fn main() -> Result<()>`. If the config
  file is broken, the error travels up through every `?` and Rust prints it and exits.
- [`data.rs`](../../crates/unz-app/src/data.rs), `reload`: here we *don't* want to stop the
  app. The `match result { Ok(..) => ..., Err(e) => ... }` keeps the last good data and
  shows the error in a red bar instead.
- `unwrap()` means "I'm sure this can't fail; crash if it does". It's fine in tests and for
  regexes written in the source (`normalize.rs`), where a failure is a programming mistake
  caught by the first test run. It's not fine for files or the network.

**Compared with C/C++.** Like returning an error code, except that you can't forget to
check it (an unused `Result` is a compiler warning), and the error carries a message.

**Read more:** Rust Book ch. 9 (error handling).

### Exercise

In `config.rs`, `Settings::load_from` reports a broken `config.toml` with its path. Write a
test that puts `library_dir = ` (nothing after the `=`) into a temporary config file and
checks that `load_from` returns an error whose `format!("{e:#}")` contains the file name.
Use the `file_then_environment` test as the template.
