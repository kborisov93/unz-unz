# 7. GPUI: entities, contexts and async

**The model.** GPUI (the UI framework from the Zed editor, styled by GPUI Kit) keeps
long-lived state in *entities* and redraws from them.

- `cx.new(|cx| Thing::new(...))` creates an entity and returns an `Entity<Thing>`, a
  handle (like a `shared_ptr`) owned by the app. You never hold `&mut Thing` for long;
  you call `entity.update(cx, |thing, cx| ...)` or `entity.read(cx)`.
- A view implements `Render`. Its `render` builds a fresh tree of elements each time,
  `div().gap_2().child(...)`, in the style of CSS/Tailwind. It's a description, not live
  objects.
- After changing state, call `cx.notify()`: "I changed, redraw me and tell my observers".
- `cx.observe(&other, ...)` runs a callback whenever `other` notifies;
  `cx.subscribe(&other, ...)` receives the typed events it emits (e.g. `InputEvent::Change`).

**In unz-unz.**

- [`data.rs`](../../crates/unz-app/src/data.rs): `AppData` is the one entity holding
  the latest database snapshot. Its `reload` (line 103) is the async pattern:

  ```rust
  cx.spawn(async move |this, cx| {                         // a task on the UI thread
      let result = cx.background_spawn(async move {          // the query on a worker thread
          load(&db, &base)
      }).await;
      this.update(cx, |data, cx| { ...; cx.notify(); })      // back on the UI thread
  })
  ```

  `this` is a *weak* handle: if the window has closed, `update` returns an error instead
  of touching freed state. The background part may only use things that are `Send`
  (safe to move to another thread), so it gets clones of `Database` and `Settings` and
  opens its own SQLite connection.
- [`tracks.rs`](../../crates/unz-app/src/tracks.rs): `TracksView` *observes* `AppData` and
  *subscribes* to the search box. Either way it calls `apply`, which hands rows to the
  `DataTable`'s delegate. The table only renders the rows on screen (virtualization), via
  `render_td(row, column)`.
- [`workspace.rs`](../../crates/unz-app/src/workspace.rs): buttons take
  `cx.listener(|this, event, window, cx| ...)`, a closure that gets `&mut Workspace` back
  when clicked, so the button doesn't need to own a pointer to the view.

**Compared with C++ GUI toolkits.** Qt has signals/slots and long-lived widget objects you
mutate. GPUI is closer to React: state lives in entities, and the visible tree is rebuilt
from it. Because `render` is a plain function of the state, the borrow checker can verify
it.

**Read more:** Rust Book ch. 16 (threads, `Send`/`Sync`), ch. 17 (async/await);
[GPUI Kit getting started](https://gpui-kit.com/docs/getting-started).

### Exercise

Add a "Downloading" filter button to the track list. It's one line in the `FILTERS`
table at the top of [`tracks.rs`](../../crates/unz-app/src/tracks.rs). Run the app
(`cargo run -p unz-app`) and check that its count matches the Overview card. Then give the
sidebar's **Tracks** item a number the way **Review** has one: look at the `.suffix(...)` on
the Review item in [`workspace.rs`](../../crates/unz-app/src/workspace.rs), and show how many
tracks are not found.
