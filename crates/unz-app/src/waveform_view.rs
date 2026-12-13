//! Draws a track's waveform like a CDJ's 3-band view: bass in blue, mids in
//! orange, highs in white, mirrored around the middle line. Cue points sit on
//! top as thin lines with their letter.

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::*;
use unz_core::analysis::cues::Cue;
use unz_core::analysis::waveform::{Slice, Waveform};

/// `width_columns` bars across; `duration_s` places the cues.
pub fn waveform(wave: &Waveform, cues: &[Cue], duration_s: f64, height: f32, cx: &App) -> Div {
    let columns: Vec<Slice> = wave.overview(600);
    let theme = cx.theme();
    let low = hsla(0.58, 0.85, 0.55, 1.0);
    let mid = hsla(0.08, 0.9, 0.55, 1.0);
    let high = hsla(0.0, 0.0, 0.95, 1.0);
    let line = theme.border;
    let picture = canvas(
        move |_, _, _| (),
        move |bounds, _, window, _| {
            let n = columns.len().max(1) as f32;
            let w = f32::from(bounds.size.width) / n;
            let h = f32::from(bounds.size.height);
            let centre = h / 2.0;
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.origin.x, bounds.origin.y + px(centre)),
                    size(bounds.size.width, px(1.0)),
                ),
                line,
            ));
            for (i, s) in columns.iter().enumerate() {
                let x = bounds.origin.x + px(i as f32 * w);
                // widest first, so the narrower bands draw on top
                for (value, color) in [(s.low, low), (s.mid, mid), (s.high, high)] {
                    let half = value as f32 / 255.0 * centre;
                    if half < 0.5 {
                        continue;
                    }
                    window.paint_quad(fill(
                        Bounds::new(
                            point(x, bounds.origin.y + px(centre - half)),
                            size(px(w.max(1.0)), px(2.0 * half)),
                        ),
                        color.opacity(0.85),
                    ));
                }
            }
        },
    )
    .size_full();

    let marks = cues
        .iter()
        .filter(|_| duration_s > 0.0)
        .map(|c| {
            let at = (c.time_s / duration_s).clamp(0.0, 1.0) as f32;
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

    div()
        .relative()
        .w_full()
        .h(px(height))
        .rounded(px(4.))
        .bg(hsla(0.0, 0.0, 0.05, 1.0))
        .overflow_hidden()
        .child(picture)
        .children(marks)
}
