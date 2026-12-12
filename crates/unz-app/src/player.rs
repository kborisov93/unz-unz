//! The player bar at the bottom of the window. It belongs to the workspace, not to
//! a page, so the music keeps playing while you move around the app.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::audio::Player;

/// Asks the workspace to show a track's page (a click on the title).
pub struct OpenTrack(pub i64);

pub struct PlayerBar {
    player: Player,
    /// The seek bar, 0-1 of the track.
    seek: Entity<SliderState>,
    /// The length when the file doesn't say (some MP3s), from the database.
    duration_hint: Option<f64>,
    /// While you drag the seek bar, it isn't moved along with the music.
    dragging: bool,
    error: Option<SharedString>,
    _tick: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OpenTrack> for PlayerBar {}

impl PlayerBar {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let seek = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.001));
        let subscription = cx.subscribe_in(&seek, window, |this, _, event, _, cx| match event {
            SliderEvent::Change(_) => this.dragging = true,
            SliderEvent::Release(value) => {
                this.dragging = false;
                if let Some(length) = this.length() {
                    this.player.seek(value.start() as f64 * length);
                }
                cx.notify();
            }
        });
        PlayerBar {
            player: Player::default(),
            seek,
            duration_hint: None,
            dragging: false,
            error: None,
            _tick: None,
            _subscriptions: vec![subscription],
        }
    }

    /// Plays a file from the start. `duration_hint`: the length we know from the database.
    pub fn play(
        &mut self,
        path: PathBuf,
        label: String,
        track_id: i64,
        duration_hint: Option<f64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.error = None;
        self.duration_hint = duration_hint;
        if let Err(e) = self.player.play(&path, label, track_id) {
            self.error = Some(format!("Can't play it: {e:#}").into());
        }
        // move the seek bar along with the music, four times a second
        self._tick = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(250)).await;
                let still_here = this.update_in(cx, |bar, window, cx| {
                    if !bar.dragging
                        && let Some(length) = bar.length()
                    {
                        let at = (bar.player.position() / length).clamp(0.0, 1.0) as f32;
                        bar.seek.update(cx, |s, cx| s.set_value(at, window, cx));
                    }
                    if let Some(e) = bar.player.error() {
                        bar.error = Some(format!("Can't play it: {e}").into());
                    }
                    cx.notify();
                });
                if still_here.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// The track playing now, if any.
    pub fn playing(&self) -> Option<i64> {
        self.player.loaded().map(|l| l.track_id)
    }

    fn length(&self) -> Option<f64> {
        self.player
            .loaded()
            .and_then(|l| l.duration_s)
            .or(self.duration_hint)
            .filter(|d| *d > 0.0)
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.player.stop();
        self._tick = None;
        self.error = None;
        cx.notify();
    }
}

impl Render for PlayerBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(loaded) = self.player.loaded().cloned() else {
            // nothing plays: show why, if it failed to start
            return match self.error.clone() {
                Some(e) => h_flex()
                    .h(px(44.))
                    .px_6()
                    .gap_3()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_sm()
                            .text_color(cx.theme().danger)
                            .child(e),
                    )
                    .child(
                        Button::new("player-dismiss")
                            .icon(IconName::X)
                            .ghost()
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
                    )
                    .into_any_element(),
                None => div().into_any_element(),
            };
        };
        let paused = self.player.paused();
        let muted = cx.theme().muted_foreground;
        let position = clock(self.player.position());
        let length = self.length();
        h_flex()
            .h(px(56.))
            .px_6()
            .gap_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(
                Button::new("player-toggle")
                    .icon(if paused { IconName::Play } else { IconName::Pause })
                    .primary()
                    .tooltip(if paused { "Play" } else { "Pause" })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.player.toggle_pause();
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .id("player-title")
                    .w(px(320.))
                    .truncate()
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .child(loaded.label.clone())
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenTrack(loaded.track_id)))),
            )
            .child(div().w(px(44.)).text_sm().text_color(muted).child(position))
            .when_some(length, |row, length| {
                row.child(div().flex_1().child(Slider::new(&self.seek)))
                    .child(div().w(px(44.)).text_sm().text_color(muted).child(clock(length)))
            })
            .when(length.is_none(), |row| row.child(div().flex_1()))
            .when_some(self.error.clone(), |row, e| {
                row.child(
                    div()
                        .max_w(px(280.))
                        .truncate()
                        .text_xs()
                        .text_color(cx.theme().danger)
                        .child(e),
                )
            })
            .child(
                Button::new("player-stop")
                    .icon(IconName::X)
                    .ghost()
                    .small()
                    .tooltip("Close the player")
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
            )
            .into_any_element()
    }
}

/// 83.2 -> "1:23"; 0 -> "0:00".
fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0);
    format!("{}:{:02}", (s / 60.0) as u64, (s % 60.0) as u64)
}
