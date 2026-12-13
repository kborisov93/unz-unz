//! Draws a track's waveform like a CDJ's 3-band view: bass in blue, mids in
//! orange, highs in white, mirrored around the middle line. On top: the beat
//! grid (bars brighter), cue points with their letter, and where the music is.
//!
//! The same drawing serves the whole track (the overview) and a few bars
//! around the playhead (the zoomed view in the player's deck).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use unz_core::analysis::cues::Cue;
use unz_core::analysis::waveform::{SLICES_PER_SECOND, Slice, Waveform};
use unz_core::store::FileAnalysis;

/// Everything a waveform shows about one file, shared (cheap to clone each frame).
#[derive(Clone, Default)]
pub struct WaveData {
    pub wave: Arc<Waveform>,
    pub cues: Arc<Vec<Cue>>,
    pub duration_s: f64,
    pub bpm: Option<f64>,
    /// Where the first downbeat is: the grid's start.
    pub grid_offset_s: Option<f64>,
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
            grid_offset_s: a.grid_offset_s,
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

/// The part of the track shown and what to draw on it.
pub struct WaveView {
    data: WaveData,
    /// Seconds, start and end; may reach past the track's ends (drawn empty).
    from_s: f64,
    to_s: f64,
    playhead_s: Option<f64>,
    height: f32,
    seek: Option<Seek>,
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

        let picture = canvas(
            move |bounds, _, _| drawn_paint.set(bounds),
            move |bounds, _, window, _| {
                let width = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let centre = h / 2.0;
                let x_of = |t: f64| bounds.origin.x + px(((t - from) / span) as f32 * width);
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.origin.x, bounds.origin.y + px(centre)),
                        size(bounds.size.width, px(1.0)),
                    ),
                    line,
                ));

                // the waveform, one column every 2 pixels
                let columns = (width / 2.0).max(1.0) as usize;
                let w = width / columns as f32;
                let colors = [
                    hsla(0.58, 0.85, 0.55, 0.85),
                    hsla(0.08, 0.9, 0.55, 0.85),
                    hsla(0.0, 0.0, 0.95, 0.85),
                ];
                // Each bar covers a fixed stretch of the track (bar k: k·step to
                // (k+1)·step seconds), not a stretch of the view: when the view
                // scrolls, the bars slide along instead of changing shape.
                let step = span / columns as f64;
                let first = (from / step).floor() as i64;
                for k in first..=first + columns as i64 {
                    let a = k as f64 * step;
                    let s = slice_between(&data.wave, data.per_second, a, a + step);
                    let x = x_of(a);
                    // widest first, so the narrower bands draw on top
                    for (value, color) in [s.low, s.mid, s.high].into_iter().zip(colors) {
                        let half = value as f32 / 255.0 * centre;
                        if half < 0.5 {
                            continue;
                        }
                        window.paint_quad(fill(
                            Bounds::new(
                                point(x, bounds.origin.y + px(centre - half)),
                                size(px(w.max(1.0)), px(2.0 * half)),
                            ),
                            color,
                        ));
                    }
                }

                // the beat grid: beats when there's room, else bars, else 8-bar phrases
                if let (Some(bpm), Some(offset)) = (data.bpm, data.grid_offset_s) {
                    let beat = 60.0 / bpm;
                    let beat_px = beat / span * width as f64;
                    let step = [1i64, 4, 32].into_iter().find(|n| beat_px * *n as f64 >= 6.0);
                    if let Some(step) = step {
                        let first = ((from.max(0.0) - offset) / beat).ceil() as i64;
                        let first = first + (step - first.rem_euclid(step)) % step;
                        let mut k = first;
                        loop {
                            let t = offset + k as f64 * beat;
                            if t > to.min(data.duration_s) {
                                break;
                            }
                            let strong = if step == 1 {
                                k.rem_euclid(4) == 0
                            } else {
                                k.rem_euclid(32) == 0
                            };
                            let alpha = if strong { 0.45 } else { 0.18 };
                            window.paint_quad(fill(
                                Bounds::new(point(x_of(t), bounds.origin.y), size(px(1.0), bounds.size.height)),
                                hsla(0.0, 0.0, 1.0, alpha),
                            ));
                            k += step;
                        }
                    }
                }

                if let Some(at) = playhead.filter(|t| (from..=to).contains(t)) {
                    window.paint_quad(fill(
                        Bounds::new(
                            point(x_of(at) - px(1.0), bounds.origin.y),
                            size(px(2.0), bounds.size.height),
                        ),
                        playhead_color,
                    ));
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
                let (color, text) = match c.hot_letter() {
                    Some(letter) => (theme.green, letter.to_string()),
                    None if c.loop_s.is_some() => (theme.yellow, "↻".to_string()),
                    None => (theme.red, String::new()),
                };
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left(relative(at))
                    .w(px(1.))
                    .bg(color)
                    .child(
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
