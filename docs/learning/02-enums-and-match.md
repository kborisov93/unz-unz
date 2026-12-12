# 2. Enums and `match`

**The idea.** A Rust `enum` can be a plain list of names like in C, but `match` on it must
cover *every* variant, or it doesn't compile. Add a new status and the compiler lists every
place that has to handle it. A C `switch` would silently fall through to `default`.

Enums can also carry data, one shape per variant. `Option<T>` is just
`enum Option<T> { None, Some(T) }`, Rust's replacement for null pointers. You can't use the
value without first checking which variant it is.

**In unz-unz.**

- [`models.rs`](../../crates/unz-core/src/models.rs): `TrackStatus`, `SourceKind` and
  `DownloadState`. The database stores them as text (`"needs_review"`), so each needs
  `as_str()` and `parse()`. Instead of writing those by hand three times, the
  `text_enum!` macro (line 13) generates them. `macro_rules!` matches on *code* patterns:
  `$variant:ident = $text:literal` captures each line of the enum, and `$(...),+` repeats.
- `TrackStatus::label()` and `has_file()` show the two styles of `match`: one arm per
  variant, or `matches!(self, A | B)` for "is it one of these".
- `TrackStatus::parse` returns `Option<Self>`, because text from the database might be a
  status this version doesn't know. [`store.rs`](../../crates/unz-core/src/store.rs)
  decides what that means: `.unwrap_or(TrackStatus::New)`.
- Fields that can be empty are `Option<String>`, e.g. `Track::mix`. `full_title()` uses
  `match &self.mix { Some(mix) => ..., None => ... }`.

**Compared with C/C++.** Like `enum class` plus `std::variant` plus `std::optional`, but
checked exhaustively and with no way to read the wrong variant.

**Read more:** Rust Book ch. 6 (enums and pattern matching), ch. 19 (patterns), ch. 20.5 (macros).

### Exercise

Add a method `TrackStatus::is_waiting(self) -> bool` that is true for the statuses where
the app is still working on the track (`New`, `Searching`, `Matched`, `Downloading`,
`Downloaded`). Write it as one `matches!`. Add a test in a `#[cfg(test)] mod tests` block at
the end of `models.rs`, then run `cargo test -p unz-core is_waiting`.
