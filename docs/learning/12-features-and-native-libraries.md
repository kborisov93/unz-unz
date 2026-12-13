# 12. Feature flags and native libraries: why rusqlite had to move

Code: `crates/unz-core/Cargo.toml`.

## Features

A crate can have optional parts, switched on by *features* in `Cargo.toml`:

```toml
rbox = { version = "0.3.2", default-features = false,
         features = ["anlz", "device-library", "one-library", "bundled-vendored-openssl"] }
image = { version = "0.25", default-features = false, features = ["png", "jpeg"] }
```

`default-features = false` drops what the crate turns on by default, then we list what we use.
That keeps the build smaller (image without its dozen other formats) and is like `./configure
--without-x --with-y`, but per dependency and resolved by cargo.

Features are *additive*: if any crate in the build turns a feature on, everyone gets it. Cargo
builds each crate once per build, with the union of the features everybody asked for. So a
feature must never remove something; otherwise one crate's choice would break another.

## A C library, once per program

rusqlite is a Rust layer over SQLite, which is C. The C part comes from a separate crate,
`libsqlite3-sys`, whose `Cargo.toml` says:

```toml
links = "sqlite3"
```

That line tells cargo "this crate provides the native symbol set `sqlite3`". Two copies of
SQLite in one program would collide at link time (two `sqlite3_open` symbols), so cargo
refuses any build that would contain two different versions of a crate with the same `links`.

That's what happened when rbox came in:

- our rusqlite (0.44) wanted `libsqlite3-sys 0.41`;
- rbox's OneLibrary pins `libsqlite3-sys = "=0.38"` (exactly that version) with SQLCipher,
  SQLite plus encryption, because Pioneer's `exportLibrary.db` is encrypted.

Cargo can't pick one version for both, and can't have two. The fix was to move *our* rusqlite
back to 0.40, the release built on `libsqlite3-sys 0.38`, and ask for the same SQLCipher build:

```toml
rusqlite = { version = "0.40", features = ["bundled-sqlcipher-vendored-openssl"] }
```

`cargo tree -i libsqlite3-sys -e features` shows who asks for what. Our own database isn't
encrypted; SQLCipher opens normal SQLite files unchanged.

## "bundled" and "vendored"

- *bundled*: compile SQLite from C source that ships inside the crate, instead of using the
  system's `libsqlite3.so`. Same version everywhere, no system package needed.
- *vendored-openssl*: the same for OpenSSL, which SQLCipher needs for its encryption. OpenSSL's
  build is driven by Perl scripts, which is why the first build on Windows needs Strawberry Perl
  (`Start unz-unz.bat` checks for it). Linux and macOS have Perl already.

The `build.rs` scripts of `-sys` crates do the compiling with the `cc` crate: Rust's build
system running a C compiler, before compiling the Rust that links to the result.

## Exercise

Run `cargo tree -d` (duplicates): it lists crates built in two versions. Pick one that unz-core
depends on directly, find which crate pulls the second version (`cargo tree -i <name>@<version>`),
and see if a version bump in our `Cargo.toml` removes the duplicate. Done when
`cargo tree -d` is shorter and `cargo test` passes, or you can say why it can't be.
