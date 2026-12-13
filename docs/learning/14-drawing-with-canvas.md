# 14. Drawing your own element: GPUI's canvas

Code: `crates/unz-app/src/waveform_view.rs`, `crates/unz-app/src/player.rs`.

## When divs aren't enough

Most of the window is `div()`s with styles, like HTML. A waveform is 600 coloured bars that change
30 times a second; as divs that's 1800 elements per frame. `canvas` gives you a rectangle and a
closure that paints into it directly:

```rust
let picture = canvas(
    move |bounds, _, _| drawn_paint.set(bounds),   // prepaint: the layout is known
    move |bounds, _, window, _| {                  // paint: draw into `bounds`
        window.paint_quad(fill(Bounds::new(point(x, y), size(w, h)), color));
    },
)
.size_full();
```

Two closures, two phases. GPUI first lays out every element (who gets which rectangle), then
paints. The first closure runs when the rectangle is known and can return data for the second;
the second draws. `paint_quad(fill(...))` is a filled rectangle; the GPU draws thousands of them
cheaply, which is why bars are rectangles and not paths.

The closures are `move`: they own what they use (the waveform data, colours), because they run
later, after `render` has returned ([note 6](06-closures-and-statics.md)). That's why
`WaveData` holds its big parts in `Arc`s: cloning it into each frame's closure copies a pointer,
not the waveform.

## Time to pixels

Everything is one mapping, from seconds to x:

```rust
let x_of = |t: f64| bounds.origin.x + px(((t - from) / span) as f32 * width);
```

The overview shows `from = 0` to `span = duration`. The deck's zoomed view shows a few bars either
side of the playhead (`from = now − 4 bars`), so the same code scrolls as `now` moves. Each bar
of the picture takes the loudest of the slices between two times (`slice_between`), so it works
at any zoom without a separate "zoomed" waveform. The grid uses the same mapping: beats when
they're at least 6 px apart, else bars, else 8-bar phrases.

## Clicks: where was I drawn?

A click arrives in window coordinates. To turn it into a time you need the rectangle the canvas
got, which only exists after layout. The prepaint closure stores it; the click handler reads it:

```rust
let drawn: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
let drawn_paint = drawn.clone();          // one handle for the canvas, one for the click
// ... canvas(move |bounds, _, _| drawn_paint.set(bounds), ...)
.on_mouse_down(MouseButton::Left, move |event, window, cx| {
    let b = drawn.get();
    let x = f32::from(event.position.x - b.origin.x) / f32::from(b.size.width);
    seek(from + span * x as f64, window, cx);
})
```

`Rc<Cell<T>>` is shared, single-threaded, mutable storage for a `Copy` value: `Rc` so two closures
can hold it, `Cell` so either can change it through a shared reference. Everything here runs on
the UI thread, so the thread-safe `Arc<Mutex<T>>` would be wasted work. (C++: a
`shared_ptr<Bounds>` that both lambdas capture.)

## Smooth when it matters

The player wakes up every 250 ms to move the seek bar. A scrolling waveform at 4 frames a second
judders, so the tick picks its next wait from what's on screen:

```rust
let smooth = bar.view == View::Deck && !bar.player.paused() && !bar.wave.is_empty();
Duration::from_millis(if smooth { 33 } else { 250 })
```

About 30 frames a second only while the deck is open and playing; otherwise the window stays idle.

## Exercise

The overview draws the whole waveform every frame although only the playhead moves. Split it:
draw the bars in one canvas and the playhead as a separate 2 px `div` placed with `.left(relative(at))`,
like the cue marks. Then the bars' canvas only repaints when the track changes. Done when the deck
still plays smoothly and `cargo clippy -p unz-app` is clean.
