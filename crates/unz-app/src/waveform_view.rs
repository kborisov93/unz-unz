//! Draws a track's waveform like a CDJ's 3-band view: bass in blue, mids in
//! orange, highs in white, mirrored around the middle line. On top: the beat
//! grid (bars brighter), cue points with their letter, and where the music is.
//!
//! The same drawing serves the whole track (the overview) and a few bars
//! around the playhead (the zoomed view in the player's deck), which scrolls.
//!
//! **Scrolling smoothly.** GPUI rounds every rectangle to whole pixels, each by
//! itself. Bars that slide by a third of a pixel then jump one after the other,
//! and change their width while they do. So the scrolling view never moves a
//! rectangle: it has one for each column of pixels on the screen, and works out how
//! tall the wave is at just that place (`Scroll::heights`). Lines are drawn over
//! two columns, each as strong as the part of the line that's in it (`cover`).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use unz_core::analysis::cues::Cue;
use unz_core::analysis::grid::BeatGrid;
use unz_core::analysis::waveform::{SLICES_PER_SECOND, Slice, Waveform};
use unz_core::store::FileAnalysis;

/// Everything a waveform shows about one file, shared (cheap to clone each frame).
#[derive(Clone, Default)]
pub struct WaveData {
    pub wave: Arc<Waveform>,
    pub cues: Arc<Vec<Cue>>,
    pub duration_s: f64,
    pub bpm: Option<f64>,
    pub grid: Option<Arc<BeatGrid>>,
    /// Slices in a second of music (fewer in a thumbnail).
    pub per_second: f64,
}

impl WaveData {
    pub fn from_analysis(a: &FileAnalysis) -> WaveData {
        let wave = a.waveform.as_deref().and_then(Waveform::from_bytes).unwrap_or_default();
        let cues: Vec<Cue> = a
            .cues
            .as_deref()
            .and_then(|c| serde_json::from_str(c).ok())
            .unwrap_or_default();
        // the waveform's own length when the file doesn't say
        let duration_s = a.duration_s.unwrap_or(wave.slices.len() as f64 / SLICES_PER_SECOND);
        WaveData {
            wave: Arc::new(wave),
            cues: Arc::new(cues),
            duration_s,
            bpm: a.bpm.filter(|b| *b > 0.0),
            grid: a.grid().map(Arc::new),
            per_second: SLICES_PER_SECOND,
        }
    }

    /// The same, with only `columns` slices: small enough to keep one for
    /// every track in the list.
    pub fn thumbnail(&self, columns: usize) -> WaveData {
        let wave = Waveform {
            slices: self.wave.overview(columns),
        };
        let per_second = if self.duration_s > 0.0 {
            wave.slices.len() as f64 / self.duration_s
        } else {
            1.0
        };
        WaveData {
            wave: Arc::new(wave),
            per_second,
            ..self.clone()
        }
    }

    pub fn is_empty(&self) -> bool {
        self.wave.slices.is_empty()
    }
}

/// A click on the waveform: go to this second.
pub type Seek = Rc<dyn Fn(f64, &mut Window, &mut App)>;

/// The wheel turned on the waveform: closer (1.0) or further away (-1.0).
pub type Zoom = Rc<dyn Fn(f64, &mut Window, &mut App)>;

/// The part of the track shown and what to draw on it.
pub struct WaveView {
    data: WaveData,
    /// Seconds, start and end; may reach past the track's ends (drawn empty).
    from_s: f64,
    to_s: f64,
    playhead_s: Option<f64>,
    height: f32,
    seek: Option<Seek>,
    zoom: Option<Zoom>,
    /// Moves with the music, so it's drawn for that (see the top of this file).
    scrolls: bool,
    id: SharedString,
}

impl WaveView {
    /// The whole track.
    pub fn whole(id: impl Into<SharedString>, data: &WaveData, height: f32) -> WaveView {
        WaveView {
            data: data.clone(),
            from_s: 0.0,
            to_s: data.duration_s.max(0.001),
            playhead_s: None,
            height,
            seek: None,
            zoom: None,
            scrolls: false,
            id: id.into(),
        }
    }

    /// `seconds` either side of the playhead, which stays in the middle.
    pub fn around(id: impl Into<SharedString>, data: &WaveData, at_s: f64, seconds: f64, height: f32) -> WaveView {
        WaveView {
            data: data.clone(),
            from_s: at_s - seconds,
            to_s: at_s + seconds,
            playhead_s: Some(at_s),
            height,
            seek: None,
            zoom: None,
            scrolls: true,
            id: id.into(),
        }
    }

    pub fn playhead(mut self, at_s: Option<f64>) -> Self {
        self.playhead_s = at_s;
        self
    }

    pub fn on_seek(mut self, seek: Seek) -> Self {
        self.seek = Some(seek);
        self
    }

    pub fn on_zoom(mut self, zoom: Zoom) -> Self {
        self.zoom = Some(zoom);
        self
    }

    pub fn render(self, cx: &App) -> Stateful<Div> {
        let theme = cx.theme();
        let (from, to) = (self.from_s, self.to_s);
        let span = (to - from).max(0.001);
        let data = self.data.clone();
        let line = theme.border;
        let playhead_color = hsla(0.0, 0.0, 1.0, 0.95);
        // where the canvas was drawn, for turning a click into a time
        let drawn: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
        let drawn_paint = drawn.clone();
        let playhead = self.playhead_s;
        let scrolls = self.scrolls;
        let mark = |c: &Cue| match c.hot_letter() {
            Some(letter) => (theme.green, letter.to_string()),
            None if c.loop_s.is_some() => (theme.yellow, "↻".to_string()),
            None => (theme.red, String::new()),
        };
        let cue_lines: Vec<(f64, Hsla)> = self.data.cues.iter().map(|c| (c.time_s, mark(c).0)).collect();

        let picture = canvas(
            move |bounds, _, _| drawn_paint.set(bounds),
            move |bounds, _, window, _| {
                let width = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let centre = h / 2.0;
                // everything across is in the screen's own pixels
                let scale = window.scale_factor();
                let left = (f32::from(bounds.origin.x) * scale).round();
                let wide = (width * scale).round().max(1.0);
                let column = |window: &mut Window, i: f32, count: f32, half: f32, color: Hsla| {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(px((left + i) / scale), bounds.origin.y + px(centre - half)),
                            size(px(count / scale), px(2.0 * half)),
                        ),
                        color,
                    ));
                };
                // a line from top to bottom, `thick` points wide, starting at a time
                let upright = |window: &mut Window, t: f64, thick: f32, color: Hsla| {
                    let x = ((t - from) / span) as f32 * wide;
                    let thick = (thick * scale).round().max(1.0);
                    for (i, share) in cover(x, thick, scrolls) {
                        if i >= 0.0 && i < wide {
                            column(window, i, 1.0, centre, color.opacity(share));
                        }
                    }
                };
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.origin.x, bounds.origin.y + px(centre)),
                        size(bounds.size.width, px(1.0)),
                    ),
                    line,
                ));

                let colors = [
                    hsla(0.58, 0.85, 0.55, 0.85),
                    hsla(0.08, 0.9, 0.55, 0.85),
                    hsla(0.0, 0.0, 0.95, 0.85),
                ];
                // widest first, so the narrower bands draw on top
                let mut bands = |i: f32, count: f32, values: [f32; 3]| {
                    for (value, color) in values.into_iter().zip(colors) {
                        let half = value / 255.0 * centre;
                        if half >= 0.5 {
                            column(window, i, count, half, color);
                        }
                    }
                };
                if scrolls {
                    let view = Scroll::new(&data, from, span, wide as usize);
                    for (i, values) in view.heights().enumerate() {
                        bands(i as f32, 1.0, values);
                    }
                } else {
                    // one bar every 2 points
                    let bar = (2.0 * scale).round();
                    for k in 0..(wide / bar).ceil() as usize {
                        let at = |k: usize| from + span * (k as f32 * bar / wide) as f64;
                        let s = slice_between(&data.wave, data.per_second, at(k), at(k + 1));
                        bands(k as f32 * bar, bar, [s.low, s.mid, s.high].map(f32::from));
                    }
                }

                // the beat grid: beats when there's room, else bars, else 8-bar phrases
                if let Some(grid) = &data.grid {
                    let beat_px = 60.0 / grid.bpm / span * width as f64;
                    let step = [1i64, 4, 32].into_iter().find(|n| beat_px * *n as f64 >= 6.0);
                    if let Some(step) = step {
                        let strong = if step == 1 { 4 } else { 32 };
                        let first = (grid.beat_at(from.max(0.0)) / step as f64).ceil() as i64 * step;
                        let end = to.min(data.duration_s);
                        for k in (first..).step_by(step as usize) {
                            let t = grid.time_of(k as f64);
                            if t > end {
                                break;
                            }
                            let alpha = if k.rem_euclid(strong) == 0 { 0.45 } else { 0.18 };
                            upright(window, t, 1.0, hsla(0.0, 0.0, 1.0, alpha));
                        }
                    }
                }
                for (t, color) in &cue_lines {
                    upright(window, *t, 1.0, *color);
                }

                if let Some(at) = playhead.filter(|t| (from..=to).contains(t)) {
                    if scrolls {
                        // always in the middle: it stands still while the rest moves
                        column(
                            window,
                            (wide / 2.0).floor(),
                            (2.0 * scale).round(),
                            centre,
                            playhead_color,
                        );
                    } else {
                        upright(window, at, 2.0, playhead_color);
                    }
                }
            },
        )
        .size_full();

        let marks = self
            .data
            .cues
            .iter()
            .filter(|c| (from..=to).contains(&c.time_s))
            .map(|c| {
                let at = ((c.time_s - from) / span) as f32;
                let (color, text) = mark(c);
                div().absolute().top_0().left(relative(at)).child(
                    div()
                        .absolute()
                        .top_0()
                        .left(px(2.))
                        .text_xs()
                        .text_color(color)
                        .child(text),
                )
            })
            .collect::<Vec<_>>();

        let duration = self.data.duration_s;
        div()
            .id(self.id)
            .relative()
            .w_full()
            .h(px(self.height))
            .rounded(px(4.))
            .bg(hsla(0.0, 0.0, 0.05, 1.0))
            .overflow_hidden()
            .child(picture)
            .children(marks)
            .when_some(self.zoom, |el, zoom| {
                el.on_scroll(move |event, window, cx| {
                    let turned = f32::from(event.delta.pixel_delta(px(20.)).y);
                    if turned != 0.0 {
                        zoom(turned.signum() as f64, window, cx);
                    }
                    cx.stop_propagation();
                })
            })
            .when_some(self.seek, move |el, seek| {
                el.cursor_pointer()
                    .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                        let b = drawn.get();
                        let width = f32::from(b.size.width);
                        if width <= 0.0 {
                            return;
                        }
                        let x = f32::from(event.position.x - b.origin.x) / width;
                        let t = (from + span * x as f64).clamp(0.0, duration);
                        seek(t, window, cx);
                    })
            })
    }
}

/// The loudest of the slices between two times (seconds); empty outside the track.
fn slice_between(wave: &Waveform, per_second: f64, from_s: f64, to_s: f64) -> Slice {
    let n = wave.slices.len() as i64;
    let a = (from_s * per_second).floor() as i64;
    let b = ((to_s * per_second).floor() as i64).max(a + 1);
    let (a, b) = (a.clamp(0, n), b.clamp(0, n));
    wave.slices[a as usize..b as usize]
        .iter()
        .fold(Slice::default(), |acc, s| Slice {
            peak: acc.peak.max(s.peak),
            low: acc.low.max(s.low),
            mid: acc.mid.max(s.mid),
            high: acc.high.max(s.high),
        })
}

/// The columns of pixels a line covers that starts at `x`, and how much of each. A
/// line that doesn't move goes on the nearest whole pixels, which is sharper.
fn cover(x: f32, thick: f32, moves: bool) -> impl Iterator<Item = (f32, f32)> {
    let x = if moves { x } else { x.round() };
    let first = x.floor();
    (0..=thick as usize)
        .map(move |n| {
            let i = first + n as f32;
            (i, (x + thick).min(i + 1.0) - x.max(i))
        })
        .filter(|(_, share)| *share > 0.01)
}

/// The wave in a view that scrolls, a value for each column of pixels.
///
/// The track is divided into bars of a fixed length, wherever the view is; each
/// has the loudest value in it. Between the middles of two bars the height goes
/// in a straight line. So the picture is always the same, only its place changes.
struct Scroll {
    bars: Vec<[f32; 3]>,
    /// The first column's place among the bars, and how much further the next is.
    start: f64,
    step: f64,
    columns: usize,
}

impl Scroll {
    fn new(data: &WaveData, from_s: f64, span_s: f64, columns: usize) -> Scroll {
        let column_s = span_s / columns.max(1) as f64;
        // at least as long as one slice of the stored wave, and one and a half pixels
        let bar_s = (1.0 / data.per_second.max(1.0)).max(1.5 * column_s);
        let first = (from_s / bar_s).floor() as i64 - 1;
        let last = ((from_s + span_s) / bar_s).ceil() as i64 + 1;
        let bars = (first..=last)
            .map(|k| {
                let s = slice_between(
                    &data.wave,
                    data.per_second,
                    k as f64 * bar_s,
                    (k + 1) as f64 * bar_s - 1e-9,
                );
                [s.low, s.mid, s.high].map(f32::from)
            })
            .collect();
        Scroll {
            bars,
            // from the middle of the first bar to the middle of the first column
            start: (from_s + column_s / 2.0) / bar_s - first as f64 - 0.5,
            step: column_s / bar_s,
            columns,
        }
    }

    fn heights(&self) -> impl Iterator<Item = [f32; 3]> {
        (0..self.columns).map(|i| {
            let at = self.start + i as f64 * self.step;
            let k = at as usize;
            match (self.bars.get(k), self.bars.get(k + 1)) {
                (Some(a), Some(b)) => std::array::from_fn(|n| a[n] + (b[n] - a[n]) * at.fract() as f32),
                _ => [0.0; 3],
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Arc, SLICES_PER_SECOND, Scroll, Slice, WaveData, Waveform, cover};

    /// 20 seconds with one hit, 30 ms long, at 10 s.
    fn one_hit() -> WaveData {
        let mut slices = vec![Slice::default(); 3000];
        for s in &mut slices[1500..1505] {
            s.low = 200;
        }
        WaveData {
            wave: Arc::new(Waveform { slices }),
            duration_s: 20.0,
            per_second: SLICES_PER_SECOND,
            ..Default::default()
        }
    }

    #[test]
    fn a_hit_scrolls_evenly_by_parts_of_a_pixel() {
        let data = one_hit();
        for seconds in [2.0, 8.0, 16.0] {
            let (columns, span) = (1000, seconds);
            let places: Vec<(f64, f64)> = (0..40)
                .map(|frame| {
                    // a third of a pixel per frame
                    let from = 10.0 - span / 2.0 + frame as f64 * span / columns as f64 / 3.0;
                    let view = Scroll::new(&data, from, span, columns);
                    let (mut sum, mut at) = (0.0, 0.0);
                    for (i, h) in view.heights().enumerate() {
                        sum += h[0] as f64;
                        at += h[0] as f64 * i as f64;
                    }
                    (at / sum, sum)
                })
                .collect();
            for pair in places.windows(2) {
                let moved = pair[0].0 - pair[1].0;
                assert!((moved - 1.0 / 3.0).abs() < 0.12, "{seconds} s: moved {moved:.2} pixels");
                assert!(
                    (pair[1].1 / pair[0].1 - 1.0).abs() < 0.12,
                    "{seconds} s: changes its size"
                );
            }
        }
    }

    #[test]
    fn a_moving_line_is_shared_by_two_columns() {
        let parts: Vec<_> = cover(10.25, 1.0, true).collect();
        assert_eq!(parts, [(10.0, 0.75), (11.0, 0.25)]);
        assert_eq!(cover(10.0, 1.0, true).collect::<Vec<_>>(), [(10.0, 1.0)]);
        assert_eq!(cover(10.4, 2.0, false).collect::<Vec<_>>(), [(10.0, 1.0), (11.0, 1.0)]);
    }
}
