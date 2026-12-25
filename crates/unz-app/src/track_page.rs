//! One track: where it came from, the files found on Soulseek with their scores,
//! what was downloaded, and what you can do about it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::DropdownMenu as _;
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;
use unz_core::actions::{self, CandidateRow, TrackDetail};
use unz_core::analysis::{self, key::Key};
use unz_core::models::{Track, TrackStatus};
use unz_core::quality;
use unz_core::sound::{self, Sound, tags::TrackTag};
use unz_core::store;
use unz_core::tagging::{self, Field, TagState, clean, online};

use crate::cover::{CoverState, cover};
use crate::data::{AppData, FileState, ago, duration, local_time, quality_chip, size, status_chip};
use crate::player::{OpenTrack, PlayState, PlayerBar};
use crate::waveform_view::{WaveData, WaveView};

/// Asks the workspace to go back to the page you came from (or to close the
/// panel beside the track list).
pub struct GoBack;

/// Asks the workspace to show the docked track as a page of its own.
pub struct Expand;

pub struct TrackPage {
    data: Entity<AppData>,
    player: Entity<PlayerBar>,
    track_id: Option<i64>,
    /// The track's row in the list when the page last read it (see `new`).
    seen_row: Option<String>,
    detail: Option<Arc<TrackDetail>>,
    /// The file's tags and what was found for them.
    tags: Option<Arc<TagState>>,
    /// What the sound model heard, the user's sound tags, similar tracks.
    sound: Option<Arc<SoundState>>,
    /// Typing a new sound tag.
    new_tag: Entity<InputState>,
    artist: Entity<InputState>,
    title: Entity<InputState>,
    mix: Entity<InputState>,
    query: Entity<InputState>,
    /// The track the edit fields were filled for (so a refresh doesn't undo your typing).
    filled_for: Option<i64>,
    show_misses: bool,
    /// Beside the track list (narrow, with close and expand buttons) or a page of its own.
    docked: bool,
    /// Sections opened or closed by hand; the others follow the track's state.
    flipped: std::collections::HashSet<&'static str>,
    _subscriptions: Vec<Subscription>,
}

/// What the sound panel shows.
pub struct SoundState {
    heard: Option<Sound>,
    tags: Vec<TrackTag>,
    /// Every sound tag there is, to add with one click.
    known: Vec<String>,
    /// Tracks that sound alike: id, "artist – title", similarity.
    like: Vec<(i64, String, f32)>,
}

impl EventEmitter<GoBack> for TrackPage {}
impl EventEmitter<OpenTrack> for TrackPage {}
impl EventEmitter<Expand> for TrackPage {}

impl TrackPage {
    pub fn new(data: Entity<AppData>, player: Entity<PlayerBar>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let artist = input("Artist", window, cx);
        let title = input("Title", window, cx);
        let mix = input("Mix (optional)", window, cx);
        let query = input("e.g. artist title remixer", window, cx);
        let new_tag = input("Add a tag: hypnotic, broken beat…", window, cx);
        // the database changed (a download moved on...): read this track again
        let subscriptions = vec![
            // read the track again only when its row changed, not on every refresh
            // its covers show whether they play
            cx.subscribe(&player, |_, _, _: &PlayState, cx| cx.notify()),
            // whether its file is being analysed
            cx.observe(&data.read(cx).activity(), |_, _, cx| cx.notify()),
            cx.observe(&data, |this, _, cx| {
                let row = this.track_id.and_then(|id| {
                    let snapshot = this.data.read(cx).snapshot();
                    snapshot
                        .tracks
                        .iter()
                        .find(|r| r.track.id == id)
                        .map(|r| format!("{r:?}"))
                });
                if row != this.seen_row {
                    this.seen_row = row;
                    this.reload(cx);
                }
            }),
            cx.subscribe(&new_tag, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    let tag = input.read(cx).value().trim().to_string();
                    this.answer_tag(tag, true, cx);
                }
            }),
        ];
        TrackPage {
            data,
            player,
            track_id: None,
            seen_row: None,
            detail: None,
            sound: None,
            new_tag,
            tags: None,
            artist,
            title,
            mix,
            query,
            filled_for: None,
            show_misses: false,
            docked: false,
            flipped: Default::default(),
            _subscriptions: subscriptions,
        }
    }

    pub fn open(&mut self, track_id: i64, cx: &mut Context<Self>) {
        if self.track_id != Some(track_id) {
            self.detail = None;
            self.tags = None;
            self.sound = None;
            self.show_misses = false;
            self.flipped.clear();
        }
        self.track_id = Some(track_id);
        self.reload(cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(track_id) = self.track_id else { return };
        // similar tracks: only once per track (it reads every embedding)
        let like = self.sound.as_ref().is_none_or(|s| s.like.is_empty());
        let db = self.data.read(cx).db().clone();
        let settings = self.data.read(cx).settings().clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let conn = db.connect()?;
                    let detail = actions::track_detail(&conn, track_id)?;
                    let tags = match &detail {
                        Some(d) => tagging::tag_state(&conn, &settings, &d.track)?,
                        None => None,
                    };
                    let sound = match &detail {
                        Some(d) => Some(sound_state(&conn, &d.track, like)?),
                        None => None,
                    };
                    anyhow::Ok((detail, tags, sound))
                })
                .await;
            this.update(cx, |page, cx| {
                if page.track_id == Some(track_id) {
                    match result {
                        Ok((detail, tags, sound)) => {
                            page.detail = detail.map(Arc::new);
                            page.tags = tags.map(Arc::new);
                            if let Some(mut sound) = sound {
                                // similar tracks are worked out once per track
                                if sound.like.is_empty()
                                    && let Some(old) = &page.sound
                                {
                                    sound.like = old.like.clone();
                                }
                                page.sound = Some(Arc::new(sound));
                            }
                        }
                        Err(e) => log::warn!("reading track {track_id}: {e:#}"),
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Says a sound tag fits this track (or not), or adds a new one.
    fn answer_tag(&mut self, tag: String, yes: bool, cx: &mut Context<Self>) {
        let Some(id) = self.track_id else { return };
        if tag.is_empty() {
            return;
        }
        self.data
            .update(cx, |d, cx| d.change(cx, move |c| sound::tags::answer(c, id, &tag, yes)));
        cx.notify();
    }

    fn forget_tag(&mut self, tag: String, cx: &mut Context<Self>) {
        let Some(id) = self.track_id else { return };
        self.data
            .update(cx, |d, cx| d.change(cx, move |c| sound::tags::forget(c, id, &tag)));
    }

    /// Style, the tags (sounds that were heard, and the user's own) and suggestions, and similar tracks.
    fn sound_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        let state = self.sound.clone()?;
        let theme = cx.theme().clone();
        let heard = state.heard.as_ref();
        let mut panel = panel(cx).gap_3();

        // what the model heard
        match heard {
            Some(h) if !h.styles.is_empty() => {
                let styles = h.styles.iter().take(3).filter(|(_, v)| *v >= 0.05).map(|(name, v)| {
                    h_flex().gap_1().child(div().text_sm().child(name.clone())).child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("{:.0}%", v * 100.0)),
                    )
                });
                panel = panel.child(
                    h_flex()
                        .gap_4()
                        .flex_wrap()
                        .child(
                            div()
                                .w(px(64.))
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child("Style"),
                        )
                        .children(styles),
                );
            }
            _ => {
                panel = panel.child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("Not heard yet: the sound model listens to library files in the background."),
                );
            }
        }

        // the user's tags: those that apply, then suggestions to confirm
        let applied: Vec<&TrackTag> = state.tags.iter().filter(|t| t.applies()).collect();
        let suggested: Vec<&TrackTag> = state.tags.iter().filter(|t| t.origin == "suggested").collect();
        let tag_row = h_flex()
            .gap_2()
            .flex_wrap()
            .child(
                div()
                    .w(px(64.))
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child("Tags"),
            )
            .children(applied.iter().map(|t| {
                let tag = t.tag.clone();
                let (from_genre, heard) = (t.origin == "genre", t.origin == "heard");
                h_flex()
                    .gap_1()
                    .pl_2()
                    .rounded(px(4.))
                    .bg(theme.accent)
                    .text_color(theme.accent_foreground)
                    .text_sm()
                    .child(t.tag.clone())
                    // where it's clearest: listen for yourself
                    .children(t.at_s.map(|at| {
                        Button::new(SharedString::from(format!("listen-{}", t.tag)))
                            .label(duration_text(at))
                            .ghost()
                            .xsmall()
                            .tooltip("Play from where it's clearest")
                            .on_click(cx.listener(move |this, _, window, cx| this.play_at(at, window, cx)))
                    }))
                    .child(
                        Button::new(SharedString::from(format!("forget-{}", t.tag)))
                            .icon(IconName::X)
                            .ghost()
                            .xsmall()
                            .tooltip(if heard {
                                "It isn't in there (heard by the app)"
                            } else if from_genre {
                                "Take it off (it came from the file's genre)"
                            } else {
                                "Take it off"
                            })
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if heard {
                                    this.answer_tag(tag.clone(), false, cx);
                                } else {
                                    this.forget_tag(tag.clone(), cx);
                                }
                            })),
                    )
            }))
            .when(applied.is_empty(), |row| {
                row.child(div().text_sm().text_color(theme.muted_foreground).child("none yet"))
            });
        panel = panel.child(tag_row);

        if !suggested.is_empty() {
            panel = panel.child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div()
                            .w(px(64.))
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child("Maybe"),
                    )
                    .children(suggested.iter().map(|t| {
                        let (yes, no) = (t.tag.clone(), t.tag.clone());
                        h_flex()
                            .gap_1()
                            .pl_2()
                            .rounded(px(4.))
                            .border_1()
                            .border_color(theme.border)
                            .text_sm()
                            .child(t.tag.clone())
                            .child(
                                Button::new(SharedString::from(format!("yes-{}", t.tag)))
                                    .icon(IconName::Check)
                                    .ghost()
                                    .xsmall()
                                    .tooltip("Yes, it fits")
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.answer_tag(yes.clone(), true, cx)),
                                    ),
                            )
                            .child(
                                Button::new(SharedString::from(format!("no-{}", t.tag)))
                                    .icon(IconName::X)
                                    .ghost()
                                    .xsmall()
                                    .tooltip("No, it doesn't (the tag learns from this too)")
                                    .on_click(
                                        cx.listener(move |this, _, _, cx| this.answer_tag(no.clone(), false, cx)),
                                    ),
                            )
                    })),
            );
        }

        // add a tag: type one, or click one that exists
        let on_track: Vec<&str> = state.tags.iter().map(|t| t.tag.as_str()).collect();
        let quick: Vec<String> = state
            .known
            .iter()
            .filter(|k| !on_track.contains(&k.as_str()))
            .take(10)
            .cloned()
            .collect();
        panel = panel.child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(div().w(px(64.)))
                .child(div().w(px(220.)).child(Input::new(&self.new_tag).small()))
                .child(
                    Button::new("add-tag")
                        .label("Add")
                        .small()
                        .on_click(cx.listener(|this, _, window, cx| {
                            let tag = this.new_tag.read(cx).value().trim().to_string();
                            this.new_tag.update(cx, |i, cx| i.set_value("", window, cx));
                            this.answer_tag(tag, true, cx);
                        })),
                )
                .children(quick.into_iter().map(|tag| {
                    let name = tag.clone();
                    Button::new(SharedString::from(format!("quick-{tag}")))
                        .label(tag)
                        .ghost()
                        .xsmall()
                        .tooltip("This track has it too")
                        .on_click(cx.listener(move |this, _, _, cx| this.answer_tag(name.clone(), true, cx)))
                })),
        );
        panel = panel.child(div().text_xs().text_color(theme.muted_foreground).child(format!(
            "The app hears {} by itself. Your own tags learn from examples: after {} tracks, the app suggests it for others that sound alike. \
                     Each yes or no teaches it more.",
            sound::ears::names().map(str::to_lowercase).collect::<Vec<_>>().join(", "),
            sound::tags::MIN_EXAMPLES
        )));

        if !state.like.is_empty() {
            panel = panel.child(div().text_sm().text_color(theme.muted_foreground).child("Sounds like"));
            for (id, name, similarity) in state.like.iter().take(6) {
                let id = *id;
                panel = panel.child(
                    h_flex()
                        .id(SharedString::from(format!("like-{id}")))
                        .gap_3()
                        .text_sm()
                        .cursor_pointer()
                        .hover(|s| s.underline())
                        .child(
                            div()
                                .w(px(40.))
                                .text_color(theme.muted_foreground)
                                .child(format!("{:.0}%", similarity * 100.0)),
                        )
                        .child(div().truncate().child(name.clone()))
                        .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenTrack(id)))),
                );
            }
        }
        Some(panel)
    }

    pub fn set_docked(&mut self, docked: bool, cx: &mut Context<Self>) {
        self.docked = docked;
        cx.notify();
    }

    /// A section's title line, which opens and closes it. Returns whether it's open.
    fn section(&self, key: &'static str, title: String, open_by_default: bool, cx: &mut Context<Self>) -> (Div, bool) {
        let open = open_by_default != self.flipped.contains(key);
        let header = h_flex().mt_2().child(
            Button::new(SharedString::from(format!("section-{key}")))
                .icon(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .label(title)
                .ghost()
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.flipped.remove(key) {
                        this.flipped.insert(key);
                    }
                    cx.notify();
                })),
        );
        (header, open)
    }

    /// Puts the track's current values in the edit fields, once per track.
    fn fill_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = self.detail.clone() else { return };
        if self.filled_for == Some(detail.track.id) {
            return;
        }
        self.filled_for = Some(detail.track.id);
        let t = &detail.track;
        let values = [
            (&self.artist, t.artist.clone()),
            (&self.title, t.title.clone()),
            (&self.mix, t.mix.clone().unwrap_or_default()),
            (&self.query, t.search_override.clone().unwrap_or_default()),
        ];
        for (input, value) in values {
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
    }

    /// Plays the track from a place in it (or jumps there, if it's playing).
    fn play_at(&mut self, secs: f64, window: &mut Window, cx: &mut Context<Self>) {
        if self.track_id.is_none() || self.player.read(cx).playing() != self.track_id {
            self.play(window, cx);
        }
        self.player.update(cx, |p, cx| p.jump(secs, cx));
    }

    fn play(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(detail) = &self.detail else { return };
        let t = &detail.track;
        let Some(path) = t.local_path.clone() else { return };
        let label = format!("{} – {}", t.artist, t.full_title());
        let hint = t
            .file_duration_s
            .or(detail.library_file.as_ref().and_then(|f| f.duration_s));
        let id = t.id;
        self.player
            .update(cx, |p, cx| p.play(PathBuf::from(path), label, id, hint, window, cx));
    }
}

/// A rounded box around a section.
/// Reads what the sound panel shows; `like`: also work out similar tracks.
fn sound_state(conn: &rusqlite::Connection, track: &Track, like: bool) -> anyhow::Result<SoundState> {
    let heard = match &track.local_path {
        Some(path) => sound::stored(conn, path)?,
        None => None,
    };
    let like = if like && heard.is_some() {
        sound::tags::more_like_this(conn, track.id, 6)?
            .into_iter()
            .filter_map(|(id, similarity)| {
                let t = unz_core::store::track(conn, id).ok().flatten()?;
                Some((id, format!("{} – {}", t.artist, t.full_title()), similarity))
            })
            .collect()
    } else {
        Vec::new()
    };
    Ok(SoundState {
        heard,
        tags: sound::tags::of_track(conn, track.id)?,
        known: sound::tags::all(conn)?.into_iter().map(|t| t.name).collect(),
        like,
    })
}

fn panel(cx: &App) -> Div {
    v_flex()
        .p_4()
        .gap_2()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
}

/// A two-column list of names and values.
fn key_values(rows: Vec<(String, String)>, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    v_flex().gap_1().children(rows.into_iter().map(|(k, v)| {
        h_flex()
            .gap_3()
            .items_start()
            .child(div().w(px(140.)).flex_none().text_sm().text_color(muted).child(k))
            .child(div().flex_1().min_w_0().text_sm().child(v))
    }))
}

/// A number from the score details, without needless decimals.
fn num(detail: &serde_json::Map<String, Value>, key: &str) -> String {
    match detail.get(key) {
        Some(Value::Number(n)) => {
            let x = n.as_f64().unwrap_or(0.0);
            if x.fract() == 0.0 {
                format!("{x:.0}")
            } else {
                format!("{x:.1}")
            }
        }
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
        None => "?".into(),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Good,
    Failed,
    Miss,
}

impl TrackPage {
    fn candidate_table(&self, rows: &[CandidateRow], kind: Kind, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let settings = self.data.read(cx).settings().matching.clone();
        let Some(track_id) = self.track_id else { return div() };
        let lines = rows.iter().enumerate().map(|(i, c)| {
            let score_color = if c.score >= settings.auto_threshold {
                theme.green
            } else if c.score >= settings.review_threshold {
                theme.yellow
            } else {
                theme.red
            };
            let length_diff = c
                .detail
                .get("length_diff_s")
                .and_then(Value::as_f64)
                .filter(|d| *d > 0.0);
            let why = match kind {
                Kind::Failed => c.fail_reason.clone().unwrap_or_default(),
                _ => c.reject_reason.clone().unwrap_or_else(|| {
                    let d = &c.detail;
                    format!(
                        "title {} · artist {} · mix {} · len {} · fmt {} · peer {}",
                        num(d, "title"),
                        num(d, "artist"),
                        num(d, "mix"),
                        num(d, "length"),
                        num(d, "format"),
                        num(d, "peer")
                    )
                }),
            };
            let peer = format!(
                "{} · {} · {} KB/s",
                c.username,
                if c.peer_free_slot {
                    "free slot".to_string()
                } else {
                    format!("queue {}", c.peer_queue)
                },
                c.peer_speed / 1024
            );
            let length = match length_diff {
                Some(d) => format!("{} ±{d:.0}s", duration(c.length_s)),
                None => duration(c.length_s),
            };
            let candidate_id = c.id;
            let button = Button::new(SharedString::from(format!("pick-{candidate_id}")))
                .label("Download")
                .xsmall()
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.data.update(cx, |data, cx| data.pick(track_id, candidate_id, cx));
                }));
            let button = if kind == Kind::Good && i == 0 {
                button.primary()
            } else {
                button
            };
            h_flex()
                .px_3()
                .py_2()
                .gap_3()
                .items_start()
                .when(i > 0, |row| row.border_t_1())
                .border_color(theme.border)
                .child(
                    div()
                        .w(px(28.))
                        .flex_none()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(score_color)
                        .child(format!("{:.0}", c.score)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_0p5()
                        .child(
                            h_flex()
                                .gap_2()
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .child(c.file_name().to_string()),
                                )
                                .child(
                                    div()
                                        .flex_none()
                                        .text_xs()
                                        .text_color(theme.muted_foreground)
                                        .child(format!("{} · {} · {length}", c.quality(), size(Some(c.size)))),
                                ),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(format!("{} · {peer}", c.folder())),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(if kind == Kind::Failed {
                                    theme.danger
                                } else {
                                    theme.muted_foreground
                                })
                                .child(why),
                        ),
                )
                .child(div().flex_none().child(button))
        });
        v_flex()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .children(lines)
    }

    /// What the spectrum says, when the file sounds worse than it should, with
    /// the picture and what you can do. `None` for a good file.
    fn quality_notice(&self, detail: &TrackDetail, cx: &mut Context<Self>) -> Option<Div> {
        let t = &detail.track;
        let path = t.local_path.as_ref()?;
        let grade = t.quality_grade.as_deref();
        if !t.upgrading() && !matches!(grade, Some("audible" | "transparent")) {
            return None;
        }
        let theme = cx.theme().clone();
        let id = t.id;
        let note = detail
            .analysis
            .as_ref()
            .and_then(|a| a.quality_note.clone())
            .unwrap_or_default();
        let (color, title, text) = match (t.quality_search.as_deref(), grade) {
            (Some("recheck"), _) => (
                theme.yellow,
                "Searching again",
                "Soulseek is searched again for this track; new files will be tried one by one.".to_string(),
            ),
            (Some("upgrading"), Some("audible")) => (
                theme.yellow,
                "Looking for a better version",
                "You can hear what this file lost. It stays until a better file comes; the other files found \
                 are downloaded and checked one by one."
                    .to_string(),
            ),
            (Some("upgrading"), _) => (
                theme.muted_foreground,
                "Looking for real lossless",
                "Made from a good MP3, so it sounds fine. A real lossless file will replace it if one comes."
                    .to_string(),
            ),
            (_, Some("audible")) if t.quality_accepted => (
                theme.yellow,
                "Low quality, but on USB sticks",
                "You accepted it, so it goes on sticks. The flag stays.".to_string(),
            ),
            (_, Some("audible")) => (
                theme.red,
                "Low quality",
                "No better version found. It stays off USB sticks unless you accept it.".to_string(),
            ),
            _ => (
                theme.muted_foreground,
                "Made from an MP3",
                "It sounds like a good MP3 (you won't hear the difference); no real lossless version found."
                    .to_string(),
            ),
        };
        let picture = quality::spectrogram_path(&self.data.read(cx).settings().data_dir(), Path::new(path));
        let picture = picture.exists().then_some(picture);
        let buttons = h_flex()
            .gap_2()
            .flex_wrap()
            .when(grade == Some("audible") && !t.upgrading(), |row| {
                let accepted = t.quality_accepted;
                let button = Button::new("accept")
                    .icon(if accepted { IconName::Ban } else { IconName::Check })
                    .label(if accepted {
                        "Keep off USB sticks"
                    } else {
                        "Put on USB sticks anyway"
                    })
                    .small()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.data.update(cx, |d, cx| {
                            d.change(cx, move |c| actions::accept_quality(c, id, !accepted))
                        });
                    }));
                row.child(if accepted { button.ghost() } else { button.warning() })
            })
            .when(!t.upgrading(), |row| {
                row.child(
                    Button::new("look-again")
                        .icon(IconName::RefreshCw)
                        .label("Look for a better version")
                        .small()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.data.update(cx, |d, cx| {
                                d.change(cx, move |c| actions::look_for_better(c, &[id]).map(|_| ()))
                            });
                        })),
                )
            });
        Some(
            v_flex()
                .p_3()
                .gap_2()
                .rounded(theme.radius)
                .border_1()
                .border_color(color.opacity(0.5))
                .bg(color.opacity(0.08))
                .child(
                    h_flex()
                        .gap_2()
                        .text_color(color)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(Icon::new(IconName::TriangleAlert).small())
                        .child(title),
                )
                .when(!note.is_empty(), |col| col.child(div().text_sm().child(note)))
                .child(div().text_xs().text_color(theme.muted_foreground).child(text))
                .child(buttons)
                .when_some(picture, |col, picture| {
                    col.child(img(picture).w_full().h(px(120.)).rounded(px(4.)))
                }),
        )
    }
}

impl Render for TrackPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.fill_inputs(window, cx);
        let theme = cx.theme().clone();
        let nav = if self.docked {
            h_flex()
                .gap_1()
                .flex_none()
                .child(
                    Button::new("expand")
                        .icon(IconName::Maximize2)
                        .ghost()
                        .small()
                        .tooltip("Open as a page")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Expand))),
                )
                .child(
                    Button::new("close")
                        .icon(IconName::X)
                        .ghost()
                        .small()
                        .tooltip("Close")
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(GoBack))),
                )
        } else {
            h_flex().flex_none().child(
                Button::new("back")
                    .icon(IconName::ArrowLeft)
                    .label("Back")
                    .ghost()
                    .small()
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(GoBack))),
            )
        };
        let Some(detail) = self.detail.clone() else {
            return v_flex()
                .gap_4()
                .child(h_flex().child(div().flex_1()).child(nav))
                .child(div().text_color(theme.muted_foreground).child("Loading…"))
                .into_any_element();
        };
        let t = &detail.track;
        let id = t.id;
        let playing = self.player.read(cx).playing() == Some(id);

        // ---- the title, its status and what you can do
        let mut facts = vec![];
        if t.duration_s.is_some() {
            facts.push(duration(t.duration_s));
        }
        let own_file = t.kind == store::FILE_KIND;
        if own_file {
            facts.push("a file of your library, not from a list".into());
        } else if t.kind != "track" {
            facts.push(t.kind.clone());
        }
        let state = {
            let data = self.data.read(cx);
            let row = data.snapshot().row(id);
            row.map_or(FileState::None, |r| {
                data.activity().read(cx).state_of(r, data.settings())
            })
        };
        match &state {
            FileState::Analysing => facts.push("being analysed now".into()),
            FileState::Next(n) => facts.push(format!("no. {n} to be analysed next")),
            FileState::Waiting => facts.push("waiting for the analysis".into()),
            FileState::Failed(e) => facts.push(format!("can't be analysed: {e}")),
            FileState::Done | FileState::None => {}
        }
        let lists = self.data.clone();
        if let Some(e) = &t.error {
            facts.push(e.clone());
        }
        if t.next_attempt_at.is_some() && matches!(t.status, TrackStatus::NotFound | TrackStatus::Failed) {
            facts.push(format!("next search {}", ago(t.next_attempt_at)));
        }
        let actions_row = h_flex()
            .gap_1()
            .flex_wrap()
            .when(t.local_path.is_some(), |row| {
                row.child(
                    Button::new("play")
                        .icon(IconName::Play)
                        .label(if playing { "Play again" } else { "Play" })
                        .small()
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| this.play(window, cx))),
                )
                .child(
                    Button::new("reveal")
                        .icon(IconName::FolderOpen)
                        .label("Show in folder")
                        .small()
                        .ghost()
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(path) = this.detail.as_ref().and_then(|d| d.track.local_path.clone()) {
                                cx.reveal_path(std::path::Path::new(&path));
                            }
                        })),
                )
            })
            .child(
                Button::new("to-playlist")
                    .icon(IconName::ListPlus)
                    .label("Add to playlist")
                    .small()
                    .ghost()
                    .dropdown_menu(move |menu, _, cx| {
                        crate::playlists_page::add_menu(menu, &lists, vec![id], |_| {}, cx)
                    }),
            )
            .when(!matches!(state, FileState::None | FileState::Analysing), |row| {
                let asked = matches!(state, FileState::Next(_));
                row.child(
                    Button::new("analyse")
                        .icon(IconName::ListStart)
                        .label(match state {
                            FileState::Next(_) => "Don't analyse next",
                            FileState::Waiting => "Analyse next",
                            _ => "Analyse again",
                        })
                        .small()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.data.update(cx, |d, cx| match asked {
                                true => d.analyse_later(&[id], cx),
                                false => d.analyse_next(&[id], cx),
                            });
                        })),
                )
            })
            .when(t.status == TrackStatus::InLibrary, |row| {
                row.child(
                    Button::new("anyway")
                        .icon(IconName::Download)
                        .label("Download anyway")
                        .small()
                        .ghost()
                        .tooltip("Search and download it even though you have a copy")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.data
                                .update(cx, |d, cx| d.change(cx, move |c| actions::download_anyway(c, id)));
                        })),
                )
            })
            .when(!own_file, |row| {
                row.child(
                    Button::new("again")
                        .icon(IconName::RefreshCw)
                        .label("Search again")
                        .small()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.data
                                .update(cx, |d, cx| d.change(cx, move |c| actions::search_again(c, id, None)));
                        })),
                )
            })
            .when(!own_file && t.status != TrackStatus::Ignored, |row| {
                row.child(
                    Button::new("ignore")
                        .icon(IconName::Ban)
                        .label("Ignore")
                        .small()
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.data
                                .update(cx, |d, cx| d.change(cx, move |c| actions::ignore(c, id)));
                        })),
                )
            });

        let sources = detail.items.iter().enumerate().map(|(i, item)| {
            v_flex()
                .gap_0p5()
                .text_sm()
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().flex_none().text_color(theme.muted_foreground).child(format!(
                            "from {}{}:",
                            item.source_name,
                            item.position.map(|p| format!(" #{}", p + 1)).unwrap_or_default()
                        )))
                        .child(div().flex_1().min_w_0().truncate().child(item.raw_title.clone()))
                        .when(item.removed, |row| {
                            row.child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(theme.yellow)
                                    .child("(removed from the list)"),
                            )
                        }),
                )
                .when_some(item.url.clone(), |col, url| {
                    col.child(
                        h_flex()
                            .gap_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(crate::text::selectable(("source-url", i), &url)),
                            )
                            .children(link_buttons(("source", i), &url, item.source_kind)),
                    )
                })
        });

        let from = detail
            .items
            .first()
            .map(|item| format!("from {}", item.source_name))
            .unwrap_or_default();
        // the first source's page: always in reach, not only in "Where it's from"
        let link = detail
            .items
            .iter()
            .find_map(|item| item.url.clone().map(|url| (url, item.source_kind)));
        let top = v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child({
                        // the cover plays the file (when there is one), like Spotify's
                        let picture = self.data.read(cx).snapshot().picture(t);
                        let state = self.player.read(cx).state_of(t.id);
                        let has_file = t.local_path.is_some();
                        let me = cx.entity().downgrade();
                        cover(
                            "track-cover",
                            picture,
                            96.0,
                            state,
                            move |_, window, cx| {
                                me.update(cx, |page, cx| match state {
                                    CoverState::Idle if has_file => page.play(window, cx),
                                    CoverState::Idle => {}
                                    _ => page.player.update(cx, |p, cx| p.toggle(cx)),
                                })
                                .ok();
                            },
                            cx,
                        )
                    })
                    .child(
                        v_flex()
                            .gap_1()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_xl().font_weight(FontWeight::SEMIBOLD).child(t.full_title()))
                            .child(div().text_color(theme.muted_foreground).child(t.artist.clone()))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .flex_wrap()
                                    .child(status_chip(t.status, cx))
                                    .children(quality_chip(t, cx))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(theme.muted_foreground)
                                            .child(facts.join(" · ")),
                                    )
                                    .child(div().text_xs().text_color(theme.muted_foreground).child(from))
                                    .when_some(link, |row, (url, kind)| row.children(link_buttons("top", &url, kind))),
                            ),
                    )
                    .child(nav),
            )
            .child(actions_row);
        let sources: Vec<_> = sources.collect(); // done now: the closure borrows `theme`
        // ---- the file we have
        let file = t.local_path.as_ref().map(|path| {
            let lf = detail.library_file.as_ref();
            let format = t.file_format.clone().or(lf.and_then(|f| f.ext.clone()));
            let bit_depth = t.file_bit_depth.or(lf.and_then(|f| f.bit_depth));
            let rate = t.file_sample_rate.or(lf.and_then(|f| f.sample_rate));
            let kbps = t.file_bitrate.or(lf.and_then(|f| f.bitrate));
            let mut quality = format.unwrap_or_else(|| "?".into());
            if let Some(d) = bit_depth {
                quality += &format!(" · {d}-bit");
            }
            if let Some(r) = rate {
                quality += &format!(" · {:.1} kHz", r as f64 / 1000.0);
            }
            if let Some(k) = kbps {
                quality += &format!(" · {k} kbps");
            }
            let mut length = duration(t.file_duration_s.or(lf.and_then(|f| f.duration_s)));
            if t.duration_s.is_some() {
                length += &format!("  (source {})", duration(t.duration_s));
            }
            let mut rows = vec![
                ("Path".to_string(), path.clone()),
                ("Format".into(), quality),
                ("Size".into(), size(t.file_size.or(lf.and_then(|f| f.size)))),
                ("Length".into(), length),
            ];
            if let Some(user) = &t.soulseek_user {
                rows.push((
                    "From".into(),
                    format!("{user}  {}", t.soulseek_path.clone().unwrap_or_default()),
                ));
                rows.push(("Imported".into(), local_time(t.imported_at, "%Y-%m-%d %H:%M")));
            } else if t.status == TrackStatus::InLibrary {
                rows.push((
                    "Note".into(),
                    "Already in your library, so it was not downloaded.".into(),
                ));
            }
            let analysis = detail.analysis.as_ref();
            if let Some(a) = analysis
                && let Some(q) = &a.quality
            {
                let verdict = match q.as_str() {
                    "fake" => "Fake",
                    "suspect" => "Check by ear",
                    "error" => "Could not be read",
                    _ => "Good",
                };
                rows.push((
                    "Quality".into(),
                    format!("{verdict}: {}", a.quality_note.clone().unwrap_or_default()),
                ));
            }
            let picture = quality::spectrogram_path(&self.data.read(cx).settings().data_dir(), Path::new(path));
            let shown_above = t.upgrading() || matches!(t.quality_grade.as_deref(), Some("audible" | "transparent"));
            let picture = (picture.exists() && !shown_above).then_some(picture);
            let tags = actions::sorted(&detail.file_tags);
            v_flex()
                .gap_3()
                .child(panel(cx).child(key_values(rows, cx)))
                .when_some(picture, |col, picture| {
                    col.child(
                        panel(cx)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("Spectrum: time left to right, pitch bottom to top (0 to 22 kHz). A sharp flat edge near the top means sound was cut away by an MP3 encoder."),
                            )
                            .child(img(picture).w_full().h(px(200.)).rounded(px(4.))),
                    )
                })
                .when(!tags.is_empty(), |row| {
                    row.child(
                        panel(cx)
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child("Tags in the file"),
                            )
                            .child(key_values(
                                tags.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
                                cx,
                            )),
                    )
                })
        });

        // ---- what the sites say
        let site_info = detail.items.iter().filter(|i| !i.meta.is_empty()).map(|item| {
            let mut rows = vec![("added to list".to_string(), local_time(item.added_at, "%Y-%m-%d"))];
            rows.extend(actions::sorted(&item.meta).into_iter().map(|(k, v)| (k.to_string(), v)));
            panel(cx)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child(format!("What {} says about it", item.source_name)),
                )
                .child(key_values(rows, cx))
        });
        let site_info: Vec<Div> = site_info.collect(); // done now: the closure borrows `cx`

        // ---- fixing the title, or the search words
        let edit = v_flex()
            .gap_3()
            .child(
                panel(cx)
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child("Fix the parsed title (searches again)"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(div().flex_1().min_w(px(140.)).child(Input::new(&self.artist)))
                            .child(div().flex_1().min_w(px(140.)).child(Input::new(&self.title)))
                            .child(div().flex_1().min_w(px(120.)).child(Input::new(&self.mix)))
                            .child(Button::new("save-title").label("Save").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    let artist = this.artist.read(cx).value().to_string();
                                    let title = this.title.read(cx).value().to_string();
                                    let mix = this.mix.read(cx).value().to_string();
                                    this.data.update(cx, |d, cx| {
                                        d.change(cx, move |c| actions::edit_track(c, id, &artist, &title, &mix))
                                    });
                                },
                            ))),
                    ),
            )
            .child(
                panel(cx)
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(match &t.search_override {
                                Some(words) => format!("Search Soulseek with your own words (now: {words})"),
                                None => "Search Soulseek with your own words".to_string(),
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.query)))
                            .child(Button::new("search-words").label("Search").on_click(cx.listener(
                                move |this, _, _, cx| {
                                    let words = this.query.read(cx).value().to_string();
                                    this.data.update(cx, |d, cx| {
                                        d.change(cx, move |c| actions::search_again(c, id, Some(&words)))
                                    });
                                },
                            ))),
                    ),
            );

        // ---- the files found
        let good = if detail.good.is_empty() {
            div()
                .text_color(theme.muted_foreground)
                .child(if t.status == TrackStatus::New {
                    "No acceptable files found yet."
                } else {
                    "No acceptable files found."
                })
                .into_any_element()
        } else {
            self.candidate_table(&detail.good, Kind::Good, cx).into_any_element()
        };
        // open from the start when nothing else was found (a click flips it either way)
        let show_misses = self.show_misses != detail.good.is_empty();
        let misses = (!detail.misses.is_empty()).then(|| {
            v_flex()
                .gap_2()
                .child(
                    h_flex().child(
                        Button::new("misses")
                            .icon(if show_misses {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            })
                            .label(format!(
                                "Near misses ({}): files the matcher rejected, with the reason",
                                detail.misses.len()
                            ))
                            .ghost()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_misses = !this.show_misses;
                                cx.notify();
                            })),
                    ),
                )
                .when(show_misses, |col| {
                    col.child(self.candidate_table(&detail.misses, Kind::Miss, cx))
                })
        });

        let downloads = (!detail.downloads.is_empty()).then(|| {
            panel(cx).children(detail.downloads.iter().enumerate().map(|(i, d)| {
                v_flex()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .child(div().flex_1().min_w_0().truncate().child(d.file_name.clone()))
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(ago(d.started_at)),
                            ),
                    )
                    .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                        "{} · {}{} · {:.0}%",
                        d.username,
                        d.state,
                        d.slskd_state.as_ref().map(|s| format!(" ({s})")).unwrap_or_default(),
                        d.progress
                    )))
                    .when_some(d.error.clone(), |col, e| {
                        col.child(
                            div()
                                .text_xs()
                                .text_color(theme.danger)
                                .child(crate::text::selectable(("download-error", i), &e)),
                        )
                    })
            }))
        });

        // ---- analysis: tempo, key, energy, waveform, cues
        let notation = self.data.read(cx).settings().analysis.key_notation;
        let analysis = t.local_path.clone().map(|path| {
            let done = detail.analysis.as_ref().filter(|a| a.version > 0);
            let analyze = Button::new("analyze")
                .label(if done.is_some() { "Analyze again" } else { "Analyze now" })
                .small()
                .on_click(cx.listener(move |this, _, _, cx| {
                    let path = PathBuf::from(&path);
                    this.data.update(cx, |d, cx| {
                        d.run(cx, move |db, settings| {
                            let mut settings = settings.clone();
                            settings.analysis.enabled = true;
                            analysis::process(&db.connect()?, &path, &settings)?;
                            Ok(Some("Analyzed.".into()))
                        })
                    });
                }));
            let Some(a) = done else {
                return panel(cx).child(
                    h_flex()
                        .gap_3()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child("Not analyzed yet. The worker analyzes library files in the background."),
                        )
                        .child(div().flex_none().child(analyze)),
                );
            };
            let key = a.key.as_deref().and_then(Key::parse);
            let mut facts = vec![
                a.bpm.map_or("no steady beat".into(), |b| format!("{b:.2} BPM")),
                key.map_or("key unknown".into(), |k| {
                    let written = k.written(notation);
                    if written == k.musical() {
                        written
                    } else {
                        format!("{written} ({})", k.musical())
                    }
                }),
            ];
            if let Some(e) = a.energy {
                facts.push(format!("energy {e}/10"));
            }
            if let Some(l) = a.loudness {
                facts.push(format!("loudness {l:.1} dB"));
            }
            if let Some(g) = a.grid_offset_s {
                facts.push(format!("first downbeat at {g:.3} s"));
            }
            let wave = WaveData::from_analysis(a);
            let cues = wave.cues.clone();
            let bar = a.bpm.map(|b| 240.0 / b);
            let cue_rows = cues.iter().map(|c| {
                let what = match (c.hot_letter(), c.loop_s) {
                    (Some(l), _) => format!("Hot cue {l}"),
                    (None, Some(len)) => match bar {
                        Some(bar) => format!("Loop, {:.0} bars", len / bar),
                        None => "Loop".into(),
                    },
                    (None, None) => "Memory cue".into(),
                };
                h_flex()
                    .gap_3()
                    .text_sm()
                    .child(div().w(px(60.)).child(duration_text(c.time_s)))
                    .child(div().w(px(120.)).text_color(theme.muted_foreground).child(what))
                    .child(div().child(c.label.clone()))
            });
            panel(cx)
                .child(
                    h_flex()
                        .gap_3()
                        .child(div().flex_1().min_w_0().text_sm().child(facts.join(" · ")))
                        .child(div().flex_none().child(analyze)),
                )
                .child(WaveView::whole("track-wave", &wave, 90.0).render(cx))
                .children(cue_rows)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Cue points are placed automatically at phrase changes; check them by ear."),
                )
        });

        let notice = self.quality_notice(&detail, cx);
        let has_file = t.local_path.is_some();
        let busy = !has_file || t.upgrading() || t.status == TrackStatus::NeedsReview;

        let mut col = v_flex().gap_3().pb_6().child(top).children(notice);
        if let Some(sound) = self.sound_panel(cx) {
            col = col.child(sound);
        }
        if let Some(a) = analysis {
            col = col.child(a);
        }

        // ---- the rest folds away; open by default only when it needs you
        // open by itself only when something could fill an empty tag, or names could be tidier
        let offers = self.tags.as_ref().is_some_and(|state| {
            state.writable
                && (state.clean.is_some()
                    || state
                        .found
                        .iter()
                        .any(|f| !state.current.iter().any(|(field, _)| *field == f.field)))
        });
        if let Some(state) = self.tags.clone() {
            let (header, open) = self.section("tags", "Tags".into(), offers, cx);
            col = col.child(header);
            if open {
                col = col.child(self.tags_panel(id, &state, cx));
            }
        }
        if let Some(file) = file {
            let (header, open) = self.section("file", "File".into(), false, cx);
            col = col.child(header).when(open, |c| c.child(file));
        }
        let (header, open) = self.section(
            "from",
            format!("Where it's from ({})", detail.items.len()),
            !has_file,
            cx,
        );
        col = col
            .child(header)
            .when(open, |c| c.child(panel(cx).children(sources)).children(site_info));
        let found = detail.good.len() + detail.failed.len();
        let (header, open) = self.section(
            "search",
            format!(
                "Search and downloads ({found} files, {} downloads)",
                detail.downloads.len()
            ),
            busy,
            cx,
        );
        col = col.child(header);
        if open {
            col = col
                .child(edit)
                .child(
                    div()
                        .text_sm()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("Files found ({})", detail.good.len())),
                )
                .child(good)
                .when(!detail.failed.is_empty(), |c| {
                    c.child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Tried and failed ({})", detail.failed.len())),
                    )
                    .child(self.candidate_table(&detail.failed, Kind::Failed, cx))
                })
                .children(misses)
                .when_some(downloads, |c, downloads| {
                    c.child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Downloads"))
                        .child(downloads)
                });
        }
        col.into_any_element()
    }
}

impl TrackPage {
    /// The file's tags beside what the analysis and the lookups found, with a
    /// button to use a found value, and tidier names when there are some.
    fn tags_panel(&self, track_id: i64, state: &TagState, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let looked_up = match &state.looked_up {
            Some(at) => format!("Looked up online {}.", ago_text(at)),
            None => "Not looked up online yet.".into(),
        };
        let lookup = Button::new("lookup")
            .label("Look up online")
            .small()
            .on_click(cx.listener(move |this, _, _, cx| {
                this.data.update(cx, |d, cx| {
                    d.run(cx, move |db, settings| {
                        let mut settings = settings.clone();
                        settings.tagging.online = true;
                        let web = online::UreqWeb::default();
                        let outcome = online::tag_track(&db.connect()?, &settings, &web, track_id, true)?;
                        let mut text = if outcome.matched.is_empty() {
                            "Not found online.".to_string()
                        } else {
                            let names: Vec<&str> = outcome.matched.iter().map(|o| tagging::origin_label(o)).collect();
                            format!("Found on {}.", names.join(", "))
                        };
                        if let Some(e) = outcome.errors.first() {
                            text.push_str(&format!(" ({e})"));
                        }
                        Ok(Some(text))
                    })
                });
            }));
        let header = h_flex()
            .gap_3()
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(if state.writable {
                        looked_up
                    } else {
                        format!("{looked_up} This file is outside the download folder, so its tags are only read.")
                    }),
            )
            .child(lookup);

        let rows = Field::ALL.into_iter().filter_map(|field| {
            let current = state.current.iter().find(|(f, _)| *f == field).map(|(_, v)| v.clone());
            let found: Vec<_> = state.found.iter().filter(|f| f.field == field).collect();
            if current.is_none() && found.is_empty() {
                return None;
            }
            let mut offers = h_flex().gap_2().flex_wrap().flex_1();
            for (i, f) in found.iter().enumerate() {
                let same = current.as_deref().map(str::trim) == Some(f.value.trim());
                let label = format!("{} · {}", f.value, tagging::origin_label(&f.origin));
                let chip = div()
                    .text_sm()
                    .text_color(if same { theme.muted_foreground } else { theme.foreground })
                    .child(label);
                offers = offers.child(h_flex().gap_1().child(chip).when(!same && state.writable, |row| {
                    let value = f.value.clone();
                    row.child(
                        Button::new(SharedString::from(format!("use-{}-{i}", field.as_str())))
                            .label("Use")
                            .xsmall()
                            .ghost()
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let value = value.clone();
                                this.data.update(cx, |d, cx| {
                                    d.run(cx, move |db, settings| {
                                        tagging::apply_value(&db.connect()?, settings, track_id, field, &value)?;
                                        Ok(Some(format!("{} set to {value}.", field.label())))
                                    })
                                });
                            })),
                    )
                }));
            }
            Some(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(
                        div()
                            .w(px(96.))
                            .flex_none()
                            .text_sm()
                            .text_color(theme.muted_foreground)
                            .child(field.label()),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(div().text_sm().child(current.unwrap_or_else(|| "—".into())))
                            .child(offers),
                    ),
            )
        });

        let tidy = state.clean.clone().map(|p| {
            let mut lines = Vec::new();
            if p.names.artist != p.old_artist {
                lines.push(format!("artist: {} → {}", or_dash(&p.old_artist), p.names.artist));
            }
            if p.names.full_title() != p.old_title {
                lines.push(format!("title: {} → {}", or_dash(&p.old_title), p.names.full_title()));
            }
            if let Some(name) = &p.new_name {
                lines.push(format!("file name: {name}"));
            }
            h_flex()
                .gap_3()
                .items_start()
                .child(
                    div()
                        .w(px(96.))
                        .flex_none()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child("Tidier names"),
                )
                .child(v_flex().flex_1().text_sm().children(lines))
                .child(
                    Button::new("tidy")
                        .label("Tidy up")
                        .small()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            let p = p.clone();
                            this.data.update(cx, |d, cx| {
                                d.run(cx, move |db, settings| {
                                    let conn = db.connect()?;
                                    clean::apply(&conn, settings, &p)?;
                                    if settings.library.write_playlists {
                                        unz_core::playlists::write_all(&conn, &settings.library_dir)?;
                                    }
                                    Ok(Some("Names tidied.".into()))
                                })
                            });
                        })),
                )
        });

        panel(cx)
            .child(header)
            .child(
                div()
                    .text_xs()
                    .text_color(theme.muted_foreground)
                    .child("Each tag as it is in the file, then what was found for it (Use writes it)."),
            )
            .children(rows)
            .children(tidy)
    }
}

fn or_dash(text: &str) -> &str {
    if text.is_empty() { "—" } else { text }
}

/// "2026-12-13 10:00:00" (UTC) → "3 days ago".
fn ago_text(stored: &str) -> String {
    chrono::NaiveDateTime::parse_from_str(stored, "%Y-%m-%d %H:%M:%S%.f")
        .map(|t| ago(Some(t)))
        .unwrap_or_else(|_| stored.to_string())
}

/// "Open on YouTube" and a button that copies the link.
fn link_buttons(id: impl Into<ElementId>, url: &str, kind: unz_core::models::SourceKind) -> [Button; 2] {
    let id: ElementId = id.into();
    let (open_url, copy_url) = (url.to_owned(), url.to_owned());
    [
        Button::new((id.clone(), "open"))
            .icon(IconName::ExternalLink)
            .label(format!("Open on {}", site_name(kind)))
            .ghost()
            .xsmall()
            .on_click(move |_, _, cx| cx.open_url(&open_url)),
        Button::new((id, "copy"))
            .icon(IconName::Copy)
            .tooltip("Copy the link")
            .ghost()
            .xsmall()
            .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()))),
    ]
}

fn site_name(kind: unz_core::models::SourceKind) -> &'static str {
    match kind {
        unz_core::models::SourceKind::Youtube => "YouTube",
        unz_core::models::SourceKind::Soundcloud => "SoundCloud",
        unz_core::models::SourceKind::BandcampWishlist => "Bandcamp",
        unz_core::models::SourceKind::Spotify => "Spotify",
    }
}

/// "3:07" from seconds.
fn duration_text(secs: f64) -> String {
    format!("{}:{:02}", (secs / 60.0) as u64, secs as u64 % 60)
}
