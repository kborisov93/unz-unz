# 1. Cargo, crates and the workspace

**The idea.** A *crate* is one library or program (like one CMake target). Cargo is the
build tool *and* the package manager: `Cargo.toml` lists dependencies by name and version,
and Cargo downloads and builds them, with no system packages and no CMake `find_package`.
A *workspace* is several crates built together, sharing one `target/` folder and one
`Cargo.lock` (exact versions of everything, so builds are repeatable).

**In unz-unz.** [`Cargo.toml`](../../Cargo.toml) at the root declares the workspace:

- [`crates/unz-core`](../../crates/unz-core): everything except the window. Database,
  settings, title parsing, the sources, Soulseek, downloads and the library. It has no UI
  dependency, so its tests are quick.
- [`crates/unz-app`](../../crates/unz-app): the desktop app. It depends on `unz-core` by path:
  `unz-core = { path = "../unz-core" }`.
- [`crates/unz-cli`](../../crates/unz-cli): the `unz` command, which uses the same core. A
  `[[bin]]` section in its `Cargo.toml` names the program `unz` instead of `unz-cli`.

Inside a crate, every file is a *module*. `lib.rs` (or `main.rs`) declares them with
`pub mod normalize;`, which is like an `#include` that also creates a namespace. `pub`
decides what other crates can see; everything else is private by default (the opposite of
C, where everything in a header is visible).

**Compared with C/C++.** No headers, no separate declarations, no linker errors from
missing symbols. The compiler sees the whole crate at once. Unit tests sit next to the
code in a `#[cfg(test)] mod tests` block, compiled only for `cargo test`.

**Profiles.** The root `Cargo.toml` sets `[profile.dev.package."*"] opt-level = 2`. Our own
code builds unoptimized (fast rebuilds), while dependencies like GPUI and SQLite are built
optimized once, so the app isn't sluggish in debug builds.

**Read more:** Rust Book ch. 1 (Cargo), ch. 7 (packages, crates, modules), ch. 14.3 (workspaces).

### Exercise

Run `cargo tree -p unz-core --depth 1` and `cargo tree -p unz-app --depth 1`. Which crates
does each pull in directly? Then run `cargo tree -p unz-app | wc -l` to see how many crates
the UI brings in overall. This is why `unz-core` tests build in seconds.
