//! The user's own playlists, like in Rekordbox: any tracks, in any order. They're
//! put together here and in the Tracks page, and exported on the USB page.

use std::collections::HashSet;

use gpui_kit::assets::IconName;
use gpui_kit::base::TestSupportExt as _; // lets the tests find these by their id
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use unz_core::analysis::key::Key;
use unz_core::own_playlists::{self, OwnPlaylist};
use unz_core::store::TrackRow;

use crate::cover::{CoverState, cover};
use crate::data::{AppData, FileState, duration, quality_chip};
use crate::player::{OpenTrack, PlayState, PlayerBar};

/// Asks the workspace for the USB page, with only this playlist ticked.
pub struct PutOnUsb(pub i64);

/// Asks the workspace for the library, to pick tracks from.
pub struct PickTracks;

const ROW: f32 = 48.0;

/// What a playlist can be sorted by: the column of the track list, and its name.
const SORTS: [(&str, &str); 5] = [
    ("bpm", "BPM"),
    ("key", "Key"),
    ("energy", "Energy"),
    ("artist", "Artist"),
    ("title", "Title"),
];

/// The menu entries that put these rows (tracks or library files) into a playlist.
/// `after` runs once one was chosen.
pub fn add_menu(
    menu: PopupMenu,
    data: &Entity<AppData>,
    ids: Vec<i64>,
    after: impl Fn(&mut App) + Clone + 'static,
    cx: &App,
) -> PopupMenu {
    let entry = |name: String, playlist: Option<i64>| {
        let (data, ids, after) = (data.clone(), ids.clone(), after.clone());
        PopupMenuItem::new(name).on_click(move |_, _, cx| {
            let ids = ids.clone();
            data.update(cx, |d, cx| d.add_to_playlist(playlist, ids, cx));
            after(cx);
        })
    };
    let mut menu = menu.item(entry("New playlist".into(), None).icon(IconName::Plus));
    let playlists = data.read(cx).snapshot().playlists.clone();
    if !playlists.is_empty() {
        menu = menu.separator();
    }
    for p in playlists.iter() {
        menu = menu.item(entry(p.name.clone(), Some(p.id)));
    }
    menu.scrollable(true).max_h(px(420.))
}

/// A row on its way to another place.
#[derive(Clone)]
struct Dragged {
    track: i64,
    label: SharedString,
}

impl Render for Dragged {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_3()
            .py_1()
            .rounded(cx.theme().radius)
            .bg(cx.theme().accent)
            .text_color(cx.theme().accent_foreground)
            .text_sm()
            .child(self.label.clone())
    }
}

pub struct PlaylistsPage {
    data: Entity<AppData>,
    player: Entity<PlayerBar>,
    chosen: Option<i64>,
    /// The chosen playlist's name, to change it.
    name: Entity<InputState>,
    /// The playlist and the name the field was filled with.
    filled: Option<(i64, String)>,
    /// The playlists there were when a new one was asked for: the other one is chosen.
    before_new: Option<HashSet<i64>>,
    /// "Delete" was clicked once.
    sure: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OpenTrack> for PlaylistsPage {}
impl EventEmitter<PutOnUsb> for PlaylistsPage {}
impl EventEmitter<PickTracks> for PlaylistsPage {}

impl PlaylistsPage {
    pub fn new(data: Entity<AppData>, player: Entity<PlayerBar>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("Name"));
        let subscriptions = vec![
            cx.observe(&data, |this, _, cx| this.data_changed(cx)),
            cx.observe(&data.read(cx).activity(), |_, _, cx| cx.notify()),
            cx.subscribe(&player, |_, _, _: &PlayState, cx| cx.notify()),
            cx.subscribe(&name, |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.rename(cx);
                }
            }),
        ];
        PlaylistsPage {
            data,
            player,
            chosen: None,
            name,
            filled: None,
            before_new: None,
            sure: false,
            _subscriptions: subscriptions,
        }
    }

    fn data_changed(&mut self, cx: &mut Context<Self>) {
        let playlists = self.data.read(cx).snapshot().playlists.clone();
        if let Some(before) = &self.before_new
            && let Some(new) = playlists.iter().find(|p| !before.contains(&p.id))
        {
            self.chosen = Some(new.id);
            self.before_new = None;
        }
        if !playlists.iter().any(|p| Some(p.id) == self.chosen) {
            self.chosen = playlists.first().map(|p| p.id);
            self.sure = false;
        }
        cx.notify();
    }

    pub fn choose(&mut self, id: i64, cx: &mut Context<Self>) {
        self.chosen = Some(id);
        self.sure = false;
        cx.notify();
    }

    fn playlist(&self, cx: &App) -> Option<OwnPlaylist> {
        let id = self.chosen?;
        let snapshot = self.data.read(cx).snapshot();
        snapshot.playlists.iter().find(|p| p.id == id).cloned()
    }

    fn create(&mut self, cx: &mut Context<Self>) {
        let ids = self.data.read(cx).snapshot().playlists.iter().map(|p| p.id).collect();
        self.before_new = Some(ids);
        self.data.update(cx, |d, cx| {
            d.change(cx, |c| {
                own_playlists::create(c, &own_playlists::free_name(c)?).map(|_| ())
            })
        });
    }

    fn rename(&mut self, cx: &mut Context<Self>) {
        let Some((id, old)) = self.filled.clone() else { return };
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() || name == old {
            return;
        }
        self.filled = Some((id, name.clone())); // once: Enter and leaving the field both come here
        self.data
            .update(cx, |d, cx| d.change(cx, move |c| own_playlists::rename(c, id, &name)));
    }

    /// Changes the chosen playlist.
    fn edit(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&rusqlite::Connection, i64) -> anyhow::Result<()> + Send + 'static,
    ) {
        if let Some(id) = self.chosen {
            self.data.update(cx, |d, cx| d.change(cx, move |c| change(c, id)));
        }
    }

    fn sort(&mut self, by: &'static str, cx: &mut Context<Self>) {
        let mut rows = self.rows(cx);
        rows.sort_by(|a, b| crate::tracks::compare(a, b, by));
        let order: Vec<i64> = rows.iter().map(|r| r.track.id).collect();
        self.edit(cx, move |c, id| own_playlists::set(c, id, &order));
    }

    /// The chosen playlist's tracks.
    fn rows(&self, cx: &App) -> Vec<TrackRow> {
        let Some(playlist) = self.playlist(cx) else {
            return Vec::new();
        };
        let snapshot = self.data.read(cx).snapshot();
        playlist
            .tracks
            .iter()
            .filter_map(|id| snapshot.row(*id).cloned())
            .collect()
    }

    fn render_lists(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = cx.theme().clone();
        let playlists = self.data.read(cx).snapshot().playlists.clone();
        v_flex()
            .w(px(240.))
            .h_full()
            .flex_none()
            .gap_2()
            .child(
                Button::new("playlist-new")
                    .icon(IconName::Plus)
                    .label("New playlist")
                    .on_click(cx.listener(|this, _, _, cx| this.create(cx))),
            )
            .child(
                v_flex()
                    .id("playlist-names")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(playlists.iter().map(|p| {
                        let id = p.id;
                        let chosen = self.chosen == Some(id);
                        h_flex()
                            .id(("playlist", id as u64))
                            .gap_2()
                            .px_2()
                            .py_1p5()
                            .rounded(theme.radius)
                            .cursor_pointer()
                            .when(chosen, |el| el.bg(theme.accent).text_color(theme.accent_foreground))
                            .hover(|s| s.bg(theme.accent.opacity(0.6)))
                            .child(Icon::new(IconName::ListMusic).small())
                            .child(div().flex_1().min_w_0().truncate().text_sm().child(p.name.clone()))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .child(p.tracks.len().to_string()),
                            )
                            // drop a track of the open playlist on another one: it's added there
                            .drag_over::<Dragged>({
                                let blue = theme.blue;
                                move |s, _, _, _| s.bg(blue.opacity(0.25))
                            })
                            .on_drop(cx.listener(move |this, d: &Dragged, _, cx| {
                                let track = d.track;
                                this.data
                                    .update(cx, |data, cx| data.add_to_playlist(Some(id), vec![track], cx));
                            }))
                            .on_click(cx.listener(move |this, _, _, cx| this.choose(id, cx)))
                            .test_support()
                    })),
            )
    }

    fn render_head(
        &self,
        playlist: &OwnPlaylist,
        rows: &[TrackRow],
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let id = playlist.id;
        let minutes = rows
            .iter()
            .filter_map(|r| r.track.file_duration_s.or(r.track.duration_s))
            .sum::<f64>()
            / 60.0;
        let mut facts = vec![match rows.len() {
            1 => "1 track".to_string(),
            n => format!("{n} tracks"),
        }];
        if minutes >= 60.0 {
            facts.push(format!("{} h {:02} min", minutes as u64 / 60, minutes as u64 % 60));
        } else if minutes >= 1.0 {
            facts.push(format!("{} min", minutes as u64));
        }
        let missing = rows.iter().filter(|r| r.track.local_path.is_none()).count();
        let low = rows.iter().filter(|r| r.track.held_back()).count();
        let mut left_off = Vec::new();
        if missing > 0 {
            left_off.push(format!("{missing} without a file yet"));
        }
        if low > 0 {
            left_off.push(format!("{low} of low quality"));
        }
        let mut notes = Vec::new();
        if !left_off.is_empty() {
            notes.push(format!("Not on the stick for now: {}.", left_off.join(", ")));
        }
        let waiting = {
            let data = self.data.read(cx);
            let activity = data.activity().read(cx);
            rows.iter()
                .filter(|r| {
                    !matches!(
                        activity.state_of(r, data.settings()),
                        FileState::Done | FileState::None | FileState::Failed(_)
                    )
                })
                .count()
        };
        if waiting > 0 {
            notes.push(format!(
                "{waiting} not analysed yet, so without BPM, beat grid and cues on the stick."
            ));
        }
        let me = cx.entity().downgrade();
        let ids: Vec<i64> = rows.iter().map(|r| r.track.id).collect();
        v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(280.)).child(Input::new(&self.name)))
                    .child(
                        div()
                            .text_sm()
                            .text_color(cx.theme().muted_foreground)
                            .child(facts.join(" · ")),
                    )
                    .child(div().flex_1())
                    .child(
                        Button::new("playlist-usb")
                            .icon(IconName::Usb)
                            .label("Put on USB")
                            .small()
                            .primary()
                            .on_click(cx.listener(move |_, _, _, cx| cx.emit(PutOnUsb(id)))),
                    )
                    .child(
                        Button::new("playlist-pick")
                            .icon(IconName::Plus)
                            .label("Add tracks")
                            .small()
                            .tooltip("Opens your library: tick tracks there and choose \"Add to playlist\"")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(PickTracks))),
                    )
                    .child(
                        Button::new("playlist-sort")
                            .icon(IconName::ArrowUpDown)
                            .label("Sort")
                            .small()
                            .ghost()
                            .tooltip("Puts the tracks in order; you can still move them afterwards")
                            .dropdown_menu(move |mut menu, _, _| {
                                for (by, name) in SORTS {
                                    let me = me.clone();
                                    menu = menu.item(PopupMenuItem::new(format!("By {name}")).on_click(
                                        move |_, _, cx| {
                                            me.update(cx, |this, cx| this.sort(by, cx)).ok();
                                        },
                                    ));
                                }
                                menu
                            }),
                    )
                    .child(
                        Button::new("playlist-analyse")
                            .icon(IconName::ListStart)
                            .small()
                            .ghost()
                            .tooltip("Analyse these tracks next")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let ids = this.not_analysed(&ids, cx);
                                this.data.update(cx, |d, cx| d.analyse_next(&ids, cx));
                            })),
                    )
                    .child(
                        Button::new("playlist-delete")
                            .icon(IconName::Trash)
                            .small()
                            .map(|b| match self.sure {
                                true => b.danger().label("Delete it?"),
                                false => b.ghost().tooltip("Delete the playlist (the tracks stay)"),
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.sure {
                                    this.edit(cx, own_playlists::delete);
                                }
                                this.sure = !this.sure;
                                cx.notify();
                            })),
                    ),
            )
            .when(!notes.is_empty(), |el| {
                el.child(div().text_xs().text_color(cx.theme().yellow).child(notes.join(" ")))
            })
    }

    /// Those that still need the analysis; all of them if none does.
    fn not_analysed(&self, ids: &[i64], cx: &App) -> Vec<i64> {
        let data = self.data.read(cx);
        let activity = data.activity().read(cx);
        let waiting: Vec<i64> = ids
            .iter()
            .copied()
            .filter(|id| {
                data.snapshot().row(*id).is_some_and(|r| {
                    matches!(
                        activity.state_of(r, data.settings()),
                        FileState::Waiting | FileState::Next(_)
                    )
                })
            })
            .collect();
        if waiting.is_empty() { ids.to_vec() } else { waiting }
    }

    fn render_row(&self, n: usize, row: &TrackRow, last: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let t = &row.track;
        let id = t.id;
        let label = SharedString::from(format!("{} – {}", t.artist, t.full_title()));
        let state = self.player.read(cx).state_of(id);
        let notation = self.data.read(cx).settings().analysis.key_notation;
        let number = |text: String, w: f32| {
            div()
                .w(px(w))
                .flex_none()
                .text_sm()
                .text_color(theme.muted_foreground)
                .child(text)
        };
        let picture = self.data.read(cx).snapshot().picture(t);
        let (player, file, name, hint) = (
            self.player.clone(),
            t.local_path.clone(),
            label.to_string(),
            t.file_duration_s,
        );
        let move_button = |key: &'static str, icon: IconName, tip: &'static str, up: bool| {
            Button::new((key, id as u64))
                .icon(icon)
                .ghost()
                .xsmall()
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.step(id, up, cx);
                }))
        };
        h_flex()
            .id(("playlist-row", id as u64))
            .group("playlist-row")
            .h(px(ROW))
            .w_full()
            .px_2()
            .gap_3()
            .border_t_1()
            .border_color(theme.border.opacity(0.5))
            .hover(|s| s.bg(theme.accent.opacity(0.4)))
            .cursor_pointer()
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenTrack(id))))
            .on_drag(
                Dragged {
                    track: id,
                    label: label.clone(),
                },
                |d, _, _, cx| cx.new(|_| d.clone()),
            )
            .drag_over::<Dragged>({
                let blue = theme.blue;
                move |s, _, _, _| s.border_color(blue).bg(blue.opacity(0.12))
            })
            .on_drop(cx.listener(move |this, d: &Dragged, _, cx| {
                let track = d.track;
                this.edit(cx, move |c, list| own_playlists::move_before(c, list, track, Some(id)));
            }))
            .child(
                Icon::new(IconName::GripVertical)
                    .small()
                    .text_color(theme.muted_foreground),
            )
            .child(number((n + 1).to_string(), 28.0))
            .child(cover(
                ("playlist-cover", id as u64),
                picture,
                36.0,
                state,
                move |_, window, cx| match (state, &file) {
                    (CoverState::Idle, Some(path)) => {
                        let (path, name) = (path.clone().into(), name.clone());
                        player.update(cx, |p, cx| p.play(path, name, id, hint, window, cx));
                    }
                    (CoverState::Idle, None) => {}
                    _ => player.update(cx, |p, cx| p.toggle(cx)),
                },
                cx,
            ))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().text_sm().child(t.full_title()))
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(t.artist.clone()),
                    ),
            )
            .children(quality_chip(t, cx))
            .when(t.local_path.is_none(), |el| {
                el.child(
                    div()
                        .text_xs()
                        .text_color(theme.yellow)
                        .child(format!("no file yet ({})", t.status.label().to_lowercase())),
                )
            })
            .child(number(
                row.file.bpm.map(|b| format!("{b:.1}")).unwrap_or_default(),
                48.0,
            ))
            .child(number(
                row.file
                    .key
                    .as_deref()
                    .and_then(Key::parse)
                    .map(|k| k.written(notation))
                    .unwrap_or_default(),
                40.0,
            ))
            .child(number(
                row.file.energy.map(|e| format!("E{e}")).unwrap_or_default(),
                32.0,
            ))
            .child(number(duration(t.file_duration_s.or(t.duration_s)), 44.0))
            .child(
                h_flex()
                    .flex_none()
                    .child(move_button("row-up", IconName::ArrowUp, "Up", true).when(n == 0, |b| b.invisible()))
                    .child(move_button("row-down", IconName::ArrowDown, "Down", false).when(last, |b| b.invisible()))
                    .child(
                        Button::new(("row-out", id as u64))
                            .icon(IconName::X)
                            .ghost()
                            .xsmall()
                            .tooltip("Take it out of the playlist")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.edit(cx, move |c, list| own_playlists::remove(c, list, &[id]));
                            })),
                    ),
            )
            .test_support()
            .into_any_element()
    }

    /// One place up or down.
    fn step(&mut self, track: i64, up: bool, cx: &mut Context<Self>) {
        self.edit(cx, move |c, list| {
            let mut order = own_playlists::tracks(c, list)?;
            let Some(at) = order.iter().position(|id| *id == track) else {
                return Ok(());
            };
            let to = if up {
                at.saturating_sub(1)
            } else {
                (at + 1).min(order.len() - 1)
            };
            order.swap(at, to);
            own_playlists::set(c, list, &order)
        });
    }
}

impl Render for PlaylistsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.chosen.is_none() {
            self.chosen = self.data.read(cx).snapshot().playlists.first().map(|p| p.id);
        }
        let muted = cx.theme().muted_foreground;
        let playlist = self.playlist(cx);
        // the name field follows the playlist chosen (and its name), but not while typing
        let wanted = playlist.as_ref().map(|p| (p.id, p.name.clone()));
        if wanted != self.filled {
            let other = wanted.as_ref().map(|w| w.0) != self.filled.as_ref().map(|f| f.0);
            let typing = self.name.read(cx).focus_handle(cx).is_focused(window);
            if other || !typing {
                let name = wanted.as_ref().map(|w| w.1.clone()).unwrap_or_default();
                self.name.update(cx, |s, cx| s.set_value(name, window, cx));
                self.filled = wanted;
            }
        }
        let right: AnyElement = match playlist {
            None => v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap_2()
                .text_color(muted)
                .child("No playlists yet.")
                .child(
                    div()
                        .text_sm()
                        .child("Make one here, or tick tracks on the Tracks page and choose \"Add to playlist\"."),
                )
                .into_any_element(),
            Some(playlist) => {
                let rows = self.rows(cx);
                let head = self.render_head(&playlist, &rows, cx);
                let n = rows.len();
                let list: AnyElement = if rows.is_empty() {
                    div()
                        .p_6()
                        .text_sm()
                        .text_color(muted)
                        .child(
                            "Empty. Choose \"Add tracks\", tick tracks in your library, then \"Add to playlist\"; \
                             or right-click a track anywhere on the Tracks page.",
                        )
                        .into_any_element()
                } else {
                    // one more than the tracks: a place to drop one at the end
                    uniform_list(
                        "playlist-rows",
                        n + 1,
                        cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                            range
                                .map(|i| match rows.get(i) {
                                    Some(row) => this.render_row(i, row, i + 1 == n, cx),
                                    None => this.render_end(cx),
                                })
                                .collect()
                        }),
                    )
                    .flex_1()
                    .min_h_0()
                    .into_any_element()
                };
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .gap_3()
                    .child(head)
                    .child(list)
                    .into_any_element()
            }
        };
        h_flex()
            .size_full()
            .items_start()
            .gap_6()
            .child(self.render_lists(cx))
            .child(right)
    }
}

impl PlaylistsPage {
    fn render_end(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        div()
            .id("playlist-end")
            .h(px(ROW))
            .w_full()
            .border_t_1()
            .border_color(theme.border.opacity(0.5))
            .drag_over::<Dragged>(move |s, _, _, _| s.border_color(theme.blue).bg(theme.blue.opacity(0.12)))
            .on_drop(cx.listener(|this, d: &Dragged, _, cx| {
                let track = d.track;
                this.edit(cx, move |c, list| own_playlists::move_before(c, list, track, None));
            }))
            .test_support()
            .into_any_element()
    }
}
