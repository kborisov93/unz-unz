//! The player at the bottom of the window. It belongs to the workspace, not to
//! a page, so the music keeps playing while you move around the app.
//!
//! Two sizes: **Mini**, one line (play, title, seek bar), and **Deck**, like a
//! CDJ's screen: the picture, the track's facts, a few bars around the playhead
//! with the beat grid, and the whole track below (click anywhere to go there).

use std::path::PathBuf;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use unz_core::analysis::key::Key;
use unz_core::store::{self, TrackRow};

use crate::audio::Player;
use crate::cover::{CoverState, cover};
use crate::data::{AppData, quality_chip};
use crate::waveform_view::{Seek, WaveData, WaveView, Zoom};

/// Asks the workspace to show a track's page (a click on the title).
pub struct OpenTrack(pub i64);

/// A track started, stopped, paused or carried on: covers elsewhere show it.
pub struct PlayState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum View {
    Mini,
    Deck,
}

impl View {
    fn name(self) -> &'static str {
        match self {
            View::Mini => "mini",
            View::Deck => "deck",
        }
    }
}

/// Bars shown either side of the playhead in the deck's zoomed waveform, at first
/// and at most and least (the mouse wheel changes it).
const ZOOM_BARS: f64 = 4.0;
const ZOOM_RANGE: (f64, f64) = (0.5, 16.0);
/// Seconds in a bar when the tempo isn't known.
const BAR_SECONDS: f64 = 2.0;

/// Where the music is, as a clock that runs by itself. See `PlayerBar::position`.
#[derive(Debug, Clone, Copy)]
struct Clock {
    shown: f64,
    /// Seconds it has run since it was set.
    ran: f64,
}

impl Clock {
    /// `dt` seconds later, when the player says it's at `reported`.
    fn tick(self, dt: f64, reported: f64) -> Clock {
        let shown = self.shown + dt;
        let off = reported - shown;
        if off.abs() > 0.25 {
            return Clock {
                shown: reported,
                ran: 0.0,
            };
        }
        // Drawn towards the player's answer: quickly at first, then so gently that
        // the steps in the answer don't show.
        let slowly = (self.ran + dt).clamp(0.2, 3.0);
        Clock {
            shown: shown + off * (1.0 - (-dt / slowly).exp()),
            ran: self.ran + dt,
        }
    }
}

pub struct PlayerBar {
    data: Entity<AppData>,
    player: Player,
    /// The seek bar, 0-1 of the track.
    seek: Entity<SliderState>,
    /// The length when the file doesn't say (some MP3s), from the database.
    duration_hint: Option<f64>,
    /// While you drag the seek bar, it isn't moved along with the music.
    dragging: bool,
    error: Option<SharedString>,
    view: View,
    /// What the analysis found in the file playing (empty until read).
    wave: WaveData,
    /// What covers last showed, to tell them when it changes.
    shown_state: Option<(i64, bool)>,
    /// The position shown, and when. See `position`.
    clock: Option<(Clock, Instant)>,
    /// Bars either side of the playhead in the zoomed waveform.
    zoom_bars: f64,
    /// The volume control, 0-1.
    volume: Entity<SliderState>,
    muted: bool,
    _tick: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OpenTrack> for PlayerBar {}
impl EventEmitter<PlayState> for PlayerBar {}

impl PlayerBar {
    pub fn new(data: Entity<AppData>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let seek = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.001));
        let subscription = cx.subscribe_in(&seek, window, |this, _, event, _, cx| match event {
            SliderEvent::Change(_) => this.dragging = true,
            SliderEvent::Release(value) => {
                this.dragging = false;
                this.clock = None;
                if let Some(length) = this.length() {
                    this.player.seek(value.start() as f64 * length);
                }
                cx.notify();
            }
        });
        let level = data.read(cx).settings().ui.volume.unwrap_or(1.0).clamp(0.0, 1.0);
        let volume = cx.new(|_| SliderState::new().min(0.).max(1.).step(0.01).default_value(level));
        let volume_changed = cx.subscribe(&volume, |this, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
            let level = value.start();
            this.muted = false; // moving it is asking to hear something
            this.player.set_volume(level);
            if matches!(event, SliderEvent::Release(_)) {
                this.data.update(cx, |d, cx| {
                    d.change(cx, move |c| unz_core::config::save(c, "ui.volume", level.into()))
                });
            }
            cx.notify();
        });
        let mut player = Player::default();
        player.set_volume(level);
        let view = match data.read(cx).settings().ui.player_view.as_str() {
            "deck" => View::Deck,
            _ => View::Mini,
        };
        PlayerBar {
            data,
            player,
            seek,
            volume,
            muted: false,
            duration_hint: None,
            dragging: false,
            error: None,
            view,
            wave: WaveData::default(),
            clock: None,
            zoom_bars: ZOOM_BARS,
            shown_state: None,
            _tick: None,
            _subscriptions: vec![subscription, volume_changed],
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
        self.wave = WaveData::default();
        self.clock = None;
        if let Err(e) = self.player.play(&path, label, track_id) {
            self.error = Some(format!("Can't play it: {e:#}").into());
        }
        self.read_wave(path, track_id, cx);
        self.tell_covers(cx);
        // move the seek bar and the time along with the music, four times a second
        // (the deck's zoomed waveform draws itself again for every frame of the
        // screen, see `deck`)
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
                    bar.tell_covers(cx); // a track that ends pauses by itself
                    cx.notify();
                });
                if still_here.is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    /// Reads the waveform, grid and cues of the file, off the UI thread.
    fn read_wave(&mut self, path: PathBuf, track_id: i64, cx: &mut Context<Self>) {
        let db = self.data.read(cx).db().clone();
        cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let conn = db.connect()?;
                    anyhow::Ok(store::file_analysis(&conn, &path.to_string_lossy())?)
                })
                .await;
            this.update(cx, |bar, cx| {
                if bar.playing() != Some(track_id) {
                    return;
                }
                match found {
                    Ok(Some(a)) => bar.wave = WaveData::from_analysis(&a),
                    Ok(None) => {}
                    Err(e) => log::warn!("reading the analysis of track {track_id}: {e:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The track playing now, if any.
    pub fn playing(&self) -> Option<i64> {
        self.player.loaded().map(|l| l.track_id)
    }

    /// Where the music is, for drawing. The player only learns it when the
    /// sound system takes the next chunk of audio (every 10-150 ms), so its
    /// answer moves in steps; a scrolling waveform would stutter. So the shown
    /// position runs on its own clock, nudged a little towards the player's
    /// answer each frame, and set to it outright after a seek or a pause.
    fn position(&mut self) -> f64 {
        let reported = self.player.position();
        if self.player.paused() {
            self.clock = None;
            return reported;
        }
        let now = Instant::now();
        let clock = match self.clock {
            Some((clock, since)) => clock.tick(now.duration_since(since).as_secs_f64(), reported),
            None => Clock {
                shown: reported,
                ran: 0.0,
            },
        };
        self.clock = Some((clock, now));
        clock.shown
    }

    fn length(&self) -> Option<f64> {
        self.player
            .loaded()
            .and_then(|l| l.duration_s)
            .or(self.duration_hint)
            .or(Some(self.wave.duration_s))
            .filter(|d| *d > 0.0)
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.player.stop();
        self._tick = None;
        self.error = None;
        self.wave = WaveData::default();
        self.tell_covers(cx);
        cx.notify();
    }

    fn set_view(&mut self, view: View, cx: &mut Context<Self>) {
        self.view = view;
        let name = view.name();
        self.data.update(cx, |d, cx| {
            d.change(cx, move |c| unz_core::config::save(c, "ui.player_view", name.into()))
        });
        cx.notify();
    }

    /// A click on a waveform: go there.
    fn seeker(cx: &mut Context<Self>) -> Seek {
        let bar = cx.entity().downgrade();
        Rc::new(move |t, _, cx| {
            bar.update(cx, |bar, cx| {
                bar.player.seek(t);
                bar.clock = None;
                cx.notify();
            })
            .ok();
        })
    }

    /// Jumps to a place in the track (`secs` from the start) and plays on from there.
    pub fn jump(&mut self, secs: f64, cx: &mut Context<Self>) {
        self.player.seek(secs);
        self.clock = None;
        if self.player.paused() {
            self.player.toggle_pause();
        }
        self.tell_covers(cx);
        cx.notify();
    }

    /// The mouse wheel on the zoomed waveform: closer, or more of the track.
    fn zoomer(cx: &mut Context<Self>) -> Zoom {
        let bar = cx.entity().downgrade();
        Rc::new(move |closer, _, cx| {
            bar.update(cx, |bar, cx| {
                bar.zoom_bars = (bar.zoom_bars * 0.8f64.powf(closer)).clamp(ZOOM_RANGE.0, ZOOM_RANGE.1);
                cx.notify();
            })
            .ok();
        })
    }

    /// How a track's cover should look.
    pub fn state_of(&self, track_id: i64) -> CoverState {
        match self.playing() {
            Some(id) if id == track_id && self.player.paused() => CoverState::Paused,
            Some(id) if id == track_id => CoverState::Playing,
            _ => CoverState::Idle,
        }
    }

    /// Pause, or carry on.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        self.player.toggle_pause();
        self.tell_covers(cx);
        cx.notify();
    }

    /// Lets the covers elsewhere know when the track or its pause changed.
    fn tell_covers(&mut self, cx: &mut Context<Self>) {
        let now = self.playing().map(|id| (id, self.player.paused()));
        if now != self.shown_state {
            self.shown_state = now;
            cx.emit(PlayState);
        }
    }

    /// The playing track's picture, which plays and pauses it.
    fn own_cover(&self, track_id: i64, side: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        let picture = self
            .row(cx)
            .and_then(|r| self.data.read(cx).snapshot().picture(&r.track));
        let me = cx.entity().downgrade();
        cover(
            "player-cover",
            picture,
            side,
            self.state_of(track_id),
            move |_, _, cx| {
                me.update(cx, |bar, cx| bar.toggle(cx)).ok();
            },
            cx,
        )
    }

    /// Silence, or back to the volume it had.
    fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        let level = self.volume.read(cx).value().start();
        self.player.set_volume(if self.muted { 0.0 } else { level });
        cx.notify();
    }

    fn play_button(&self, cx: &mut Context<Self>) -> Button {
        let paused = self.player.paused();
        Button::new("player-pause")
            .icon(if paused { IconName::Play } else { IconName::Pause })
            .ghost()
            .small()
            .tooltip(if paused { "Play" } else { "Pause" })
            .on_click(cx.listener(|this, _, _, cx| this.toggle(cx)))
    }

    /// The mute button and the volume.
    fn volume_control(&self, cx: &mut Context<Self>) -> Div {
        let level = self.volume.read(cx).value().start();
        let silent = self.muted || level == 0.0;
        let icon = match level {
            _ if silent => IconName::VolumeX,
            l if l < 0.5 => IconName::Volume1,
            _ => IconName::Volume2,
        };
        h_flex()
            .flex_none()
            .gap_1()
            .child(
                Button::new("player-mute")
                    .icon(icon)
                    .ghost()
                    .small()
                    .tooltip(if self.muted { "Sound on" } else { "Mute" })
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx))),
            )
            .child(
                div()
                    .w(px(90.))
                    .when(self.muted, |d| d.opacity(0.4))
                    .child(Slider::new(&self.volume).accessibility_label("Volume")),
            )
    }

    fn close_button(&self, cx: &mut Context<Self>) -> Button {
        Button::new("player-stop")
            .icon(IconName::X)
            .ghost()
            .small()
            .tooltip("Close the player")
            .on_click(cx.listener(|this, _, _, cx| this.stop(cx)))
    }

    fn view_button(&self, cx: &mut Context<Self>) -> Button {
        let (icon, tip, other) = match self.view {
            View::Mini => (IconName::Maximize2, "Bigger player, with the waveform", View::Deck),
            View::Deck => (IconName::Minimize2, "Smaller player", View::Mini),
        };
        Button::new("player-view")
            .icon(icon)
            .ghost()
            .small()
            .tooltip(tip)
            .on_click(cx.listener(move |this, _, _, cx| this.set_view(other, cx)))
    }

    /// The track playing, as the list knows it.
    fn row(&self, cx: &App) -> Option<TrackRow> {
        let id = self.playing()?;
        self.data.read(cx).snapshot().row(id).cloned()
    }

    fn mini(&mut self, label: SharedString, track_id: i64, cx: &mut Context<Self>) -> AnyElement {
        let muted = cx.theme().muted_foreground;
        let length = self.length();
        h_flex()
            .h(px(56.))
            .px_6()
            .gap_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().secondary)
            .child(self.own_cover(track_id, 40.0, cx))
            .child(self.play_button(cx))
            .child(
                div()
                    .id("player-title")
                    .w(px(320.))
                    .truncate()
                    .cursor_pointer()
                    .hover(|s| s.underline())
                    .child(label)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenTrack(track_id)))),
            )
            .child(
                div()
                    .w(px(44.))
                    .text_sm()
                    .text_color(muted)
                    .child(clock(self.position())),
            )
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
            .child(self.volume_control(cx))
            .child(self.view_button(cx))
            .child(self.close_button(cx))
            .into_any_element()
    }

    fn deck(&mut self, label: SharedString, track_id: i64, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if !self.player.paused() && !self.wave.is_empty() {
            // again for the screen's next frame: the waveform scrolls
            window.request_animation_frame();
        }
        let theme = cx.theme().clone();
        let row = self.row(cx);
        let snapshot = self.data.read(cx).snapshot();
        let notation = snapshot.settings.analysis.key_notation;
        let at = self.position();
        let length = self.length();

        // title, artist and the facts a DJ looks at
        let (title, artist) = match &row {
            Some(r) => (r.track.full_title(), r.track.artist.clone()),
            None => (label.to_string(), String::new()),
        };
        let mut facts: Vec<String> = Vec::new();
        if let Some(r) = &row {
            if let Some(bpm) = r.file.bpm.or(self.wave.bpm) {
                facts.push(format!("{bpm:.1} BPM"));
            }
            if let Some(key) = r.file.key.as_deref().and_then(Key::parse) {
                facts.push(key.written(notation));
            }
            if let Some(e) = r.file.energy {
                facts.push(format!("energy {e}/10"));
            }
            let file = r.track.quality();
            if !file.is_empty() {
                facts.push(file);
            }
        }
        let chip = row.as_ref().and_then(|r| quality_chip(&r.track, cx));

        let seek = Self::seeker(cx);
        let waves = if self.wave.is_empty() {
            v_flex().child(
                div()
                    .h(px(60.))
                    .flex()
                    .items_center()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("No waveform yet: the file hasn't been analyzed."),
            )
        } else {
            let around = self.zoom_bars * self.wave.bpm.map_or(BAR_SECONDS, |bpm| 240.0 / bpm);
            v_flex()
                .gap_2()
                .child(
                    WaveView::around("deck-zoom", &self.wave, at, around, 96.0)
                        .on_seek(seek.clone())
                        .on_zoom(Self::zoomer(cx))
                        .render(cx),
                )
                .child(
                    WaveView::whole("deck-whole", &self.wave, 40.0)
                        .playhead(Some(at))
                        .on_seek(seek)
                        .render(cx),
                )
        };

        v_flex()
            .px_6()
            .py_3()
            .gap_3()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(
                h_flex()
                    .gap_4()
                    .items_start()
                    .child(self.own_cover(track_id, 148.0, cx))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_2()
                            .child(
                                h_flex()
                                    .gap_3()
                                    .items_start()
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                div()
                                                    .id("deck-title")
                                                    .text_lg()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .truncate()
                                                    .cursor_pointer()
                                                    .hover(|s| s.underline())
                                                    .child(title)
                                                    .on_click(
                                                        cx.listener(move |_, _, _, cx| cx.emit(OpenTrack(track_id))),
                                                    ),
                                            )
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .text_sm()
                                                    .text_color(theme.muted_foreground)
                                                    .child(div().truncate().child(artist))
                                                    .when(!facts.is_empty(), |r| r.child("·"))
                                                    .child(div().flex_none().child(facts.join(" · ")))
                                                    .children(chip),
                                            ),
                                    )
                                    .when_some(self.error.clone(), |row, e| {
                                        row.child(
                                            div()
                                                .max_w(px(280.))
                                                .truncate()
                                                .text_xs()
                                                .text_color(theme.danger)
                                                .child(e),
                                        )
                                    })
                                    .child(self.play_button(cx))
                                    .child(self.volume_control(cx))
                                    .child(self.view_button(cx))
                                    .child(self.close_button(cx)),
                            )
                            .child(waves),
                    ),
            )
            .child(div().text_sm().text_color(theme.muted_foreground).child(match length {
                Some(length) => format!("{} / {}  ·  −{}", clock(at), clock(length), clock(length - at)),
                None => clock(at),
            }))
            .into_any_element()
    }
}

impl Render for PlayerBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        let label: SharedString = loaded.label.clone().into();
        match self.view {
            View::Mini => self.mini(label, loaded.track_id, cx),
            View::Deck => self.deck(label, loaded.track_id, window, cx),
        }
    }
}

/// 83.2 -> "1:23"; 0 -> "0:00".
fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0);
    format!("{}:{:02}", (s / 60.0) as u64, (s % 60.0) as u64)
}

#[cfg(test)]
mod tests {
    use super::Clock; // not all of it: GPUI has a `test` of its own

    #[test]
    fn the_clock_runs_evenly_though_the_player_answers_in_steps() {
        // the sound server takes 100 ms at a time, 60 frames a second are drawn
        let (dt, chunk) = (1.0 / 60.0, 0.1);
        let answer = |t: f64| (t / chunk).ceil() * chunk;
        let mut clock = Clock {
            shown: answer(0.0),
            ran: 0.0,
        };
        let mut steps = Vec::new();
        for frame in 1..=600 {
            let next = clock.tick(dt, answer(frame as f64 * dt));
            steps.push(next.shown - clock.shown);
            clock = next;
        }
        for step in &steps[180..] {
            assert!((step / dt - 1.0).abs() < 0.03, "a step of {:.1} ms", step * 1000.0);
        }
        assert!((clock.shown - 10.05).abs() < 0.03, "at {}", clock.shown);
        // a jump in the track is followed at once
        assert_eq!(clock.tick(dt, 200.0).shown, 200.0);
    }
}
