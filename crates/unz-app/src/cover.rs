//! A track's picture that is also its play button, like Spotify's: big
//! covers get a round green button in the corner, small ones an icon over the
//! picture. The button shows when the pointer is over the cover, and stays
//! while the track is loaded but paused (so you see how to carry on).

use gpui_kit::assets::IconName;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

/// The track's state in the player.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CoverState {
    /// Not the track in the player.
    Idle,
    Playing,
    Paused,
}

/// Below this size, an icon over the picture instead of a button in the corner.
const SMALL: f32 = 80.0;

/// Spotify's green, a colour people read as "play".
fn green() -> Hsla {
    rgb(0x1ed760).into()
}

pub fn cover(
    id: impl Into<ElementId>,
    picture: Option<ImageSource>,
    side: f32,
    playing: CoverState,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> Stateful<Div> {
    let icon = if playing == CoverState::Playing {
        IconName::Pause
    } else {
        IconName::Play
    };
    let shown = playing == CoverState::Paused;
    let radius = px(if side < SMALL { 3.0 } else { 6.0 });
    let base = div()
        .id(id)
        .group("cover")
        .relative()
        .size(px(side))
        .flex_none()
        .rounded(radius)
        .overflow_hidden()
        .cursor_pointer()
        .bg(cx.theme().muted)
        .on_click(move |event, window, cx| {
            cx.stop_propagation(); // a row under it shouldn't open the track too
            on_click(event, window, cx);
        })
        .when_some(picture, |el, picture| el.child(img(picture).size_full()));

    let overlay = if side < SMALL {
        // a dark veil with the icon in the middle
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(hsla(0.0, 0.0, 0.0, 0.5))
            .child(Icon::new(icon).text_color(white()).small())
    } else {
        // a round button in the corner
        let button = (side * 0.3).clamp(32.0, 52.0);
        div().absolute().inset_0().child(
            div()
                .absolute()
                .right(px(8.))
                .bottom(px(8.))
                .size(px(button))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(green())
                .shadow_md()
                .child(Icon::new(icon).text_color(black()).size(px(button * 0.45))),
        )
    };
    base.child(
        overlay
            .opacity(if shown { 1.0 } else { 0.0 })
            .group_hover("cover", |s| s.opacity(1.0)),
    )
}
