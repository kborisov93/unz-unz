# 18. Trusting what comes from outside: callbacks into C, paths and checksums

Code: `crates/unz-core/src/mcp.rs` (`read_only`), `crates/unz-core/src/library.rs`
(`plain_name`), `crates/unz-core/src/slskd_manager.rs` (`stop_leftover`, `KNOWN_SHA256`),
`crates/unz-core/src/lib.rs` (`check_download`).

An audit of the app found a few places where text from outside was trusted a little too
much: SQL from an AI assistant, folder names from a Soulseek peer, programs from a
download. Each fix uses a bit of Rust worth knowing.

## A closure that SQLite calls: the authorizer

The MCP server's `query` tool runs whatever SQL the assistant sends. `PRAGMA query_only`
stopped writes, but `SELECT * FROM app_settings` still read your Soulseek password, and
what the tool returns goes to the assistant's servers.

SQLite can ask *us* about every table and column a statement touches, while it compiles
the statement: an *authorizer*. In C you'd register a function pointer plus a `void*` for
your data. Rust passes a closure:

```rust
conn.authorizer(Some(move |ctx: AuthContext<'_>| match ctx.action {
    AuthAction::Read { table_name, .. } if listed(PRIVATE_TABLES, table_name) => Authorization::Deny,
    AuthAction::Attach { .. } | AuthAction::Detach { .. } => Authorization::Deny,
    _ => Authorization::Allow,
}))?;
```

- The closure *is* the function pointer and the `void*` in one: what it captures
  (`listed`) travels with it ([note 6](06-closures-and-statics.md)).
- rusqlite asks for `FnMut(AuthContext) -> Authorization + Send + 'static`. `'static` means
  the closure may not borrow anything that could disappear while SQLite still holds it,
  hence `move`: it owns what it uses. In C nothing stops you from passing a pointer to a
  local that's gone by the time the callback runs.
- `AuthAction` is an enum with data in each variant ([note 2](02-enums-and-match.md)), and
  `match` with `if` guards reads like the rule it is.
- SQLite reports the table itself even when it's read inside a sub-select or a `WITH`, so
  those can't sneak around the rule; the test `query_cannot_read_the_passwords_or_other_files`
  tries them.

## A name that is only a name: `Path::components`

A finished download is looked for at `<downloads>/<peer's folder>/<file>`. The peer chose
that folder name. `..` would step out of the downloads folder, and on Windows joining
`C:` *replaces* the path. Rather than listing bad names, `plain_name` asks the path itself:

```rust
fn plain_name(name: &str) -> bool {
    let mut parts = Path::new(name).components();
    matches!(parts.next(), Some(Component::Normal(_))) && parts.next().is_none()
}
```

`components()` splits a path the way the system will read it: `Prefix` (a drive),
`RootDir`, `CurDir` (`.`), `ParentDir` (`..`) or `Normal`. Exactly one `Normal` part means a
plain name on every system, without us knowing each system's rules.

## Remembering a process: a small struct on disk

If the app crashes, the slskd it started keeps running. At the next start it answered
with our API key and was taken for "someone else's slskd", so new settings never reached it.
Now the app notes both process ids when it starts slskd:

```rust
#[derive(Serialize, Deserialize)]
struct Started { slskd: u32, owner: u32 }
```

`serde` turns it into `{"slskd":1234,"owner":5678}` and back ([note 5](05-serde.md)); a file
that doesn't parse is just deleted. At the next start, if the owner is gone and the
process is still slskd (`sysinfo` reads its name and program file), it's stopped. Both checks
matter: the app and `unz run` may run at once, and process ids get reused.

## Checking a download

`check_download` hashes a file without reading it all into memory:

```rust
let mut hasher = Sha256::new();
std::io::copy(&mut File::open(file)?, &mut hasher)?;
```

`io::copy` works because the hasher implements `Write`: any "thing you can write bytes into"
will do, the way a C++ template takes anything with the right methods
([note 8](08-traits-and-threads.md)). slskd's checksums are built into the program
(`KNOWN_SHA256`), so a file changed on GitHub after a release of unz-unz is refused.

## Exercise

`every_download_of_the_default_version_has_a_checksum` fails if someone raises `[slskd]
version` without new checksums. Change the default version in `config.rs` to `0.26.3` and
run `cargo test checksum` to see the message; then put it back. For more: GitHub's API
lists each release file's `digest`. Write a small `unz` command that prints the
`KNOWN_SHA256` lines for a given slskd version.
