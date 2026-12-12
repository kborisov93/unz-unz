# 4. Ownership and borrowing

**The idea.** Every value has one owner, and the value is freed when its owner goes out of
scope (C++ RAII, enforced everywhere). Other code can *borrow* it:

- `&T`, a shared borrow: any number at once, read-only.
- `&mut T`, an exclusive borrow: exactly one, and no shared borrows alongside it.

The compiler checks this at compile time, the *borrow checker*. It rules out
use-after-free, iterator invalidation and data races, at no run-time cost. The price is
that some code a C++ programmer would write doesn't compile, and you rearrange it a little.

**A real one from this project.** First version of `render_sidebar` in
[`workspace.rs`](../../crates/unz-app/src/workspace.rs) (line 63):

```rust
let snapshot = self.data.read(cx).snapshot();       // borrows cx for reading...
let review = snapshot.count(TrackStatus::NeedsReview);
...
.child(item(Page::Overview, IconName::LayoutDashboard, cx))   // ...cx.listener() needs cx for writing
...
.child(format!("{} tracks", snapshot.tracks.len()))           // ...and snapshot is still used here
```

```
error[E0502]: cannot borrow `*cx` as mutable because it is also borrowed as immutable
```

`snapshot` is a reference *into* data that `cx` gives access to. While `snapshot` is
alive, `cx` can't be lent out for writing, because writing could change or move what
`snapshot` points at. In C++ this would compile, and it's exactly the kind of dangling
reference that crashes later. The fix: copy out the two numbers we need, so the borrow ends
before `cx` is used for writing:

```rust
let (review, total) = (snapshot.count(TrackStatus::NeedsReview), snapshot.tracks.len());
```

**`String` vs `&str`.** `String` owns its text (like `std::string`); `&str` borrows someone
else's (like `std::string_view`, but checked). Functions that only read take `&str`, e.g.
`fold(text: &str)` in [`normalize.rs`](../../crates/unz-core/src/normalize.rs); functions
that build new text return `String`.

**Sharing instead of copying: `Arc`.** The track list is loaded into an `Arc<Vec<TrackRow>>`
([`data.rs`](../../crates/unz-app/src/data.rs)). `Arc` is `std::shared_ptr`: `.clone()`
copies a pointer and bumps a counter, not the 200 tracks. The overview and the table both
hold one.

**Read more:** Rust Book ch. 4 (ownership), ch. 15 (smart pointers: `Box`, `Rc`, `Arc`).

### Exercise

In [`tracks.rs`](../../crates/unz-app/src/tracks.rs), `TracksTable::matches` (line 146)
builds and `fold`s a search string for *every row on every keystroke*. Store the folded
text once instead: add a `search_text: Vec<String>` field, fill it in `set_rows` (one entry
per row, same order), and make `matches` look up `self.search_text[i]`. You'll have to
change `matches(&self, row: &TrackRow)` to take the index. The borrow checker will tell
you if the `filter` closure in `update_visible` holds a borrow too long. Type `orbit` in the
search box before and after; it should feel the same, just cheaper.
