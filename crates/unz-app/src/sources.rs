//! The lists we follow: add one, choose where its downloads go, pause or remove it.

use std::collections::HashMap;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use unz_core::actions;
use unz_core::models::SourceKind;

use crate::data::{AppData, Pause, ago};

fn kind_label(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::Youtube => "YouTube",
        SourceKind::Soundcloud => "SoundCloud",
        SourceKind::BandcampWishlist => "Bandcamp wishlist",
        SourceKind::Spotify => "Spotify",
    }
}

pub struct SourcesPage {
    data: Entity<AppData>,
    url: Entity<InputState>,
    /// One folder field per source, made when the source first shows up.
    folders: HashMap<i64, Entity<InputState>>,
    /// The source whose "Remove" was clicked once; a second click removes it.
    confirm_remove: Option<i64>,
    _subscriptions: Vec<Subscription>,
}

impl SourcesPage {
    pub fn new(data: Entity<AppData>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = cx.new(|cx| {
            InputState::new(window, cx).placeholder(
                "YouTube playlist, SoundCloud likes or set, bandcamp.com/<you>/wishlist, or Spotify playlist",
            )
        });
        let subscriptions = vec![
            cx.subscribe_in(&url, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.add(window, cx);
                }
            }),
            cx.observe(&data, |_, _, cx| cx.notify()),
        ];
        SourcesPage {
            data,
            url,
            folders: HashMap::new(),
            confirm_remove: None,
            _subscriptions: subscriptions,
        }
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value().to_string();
        if url.trim().is_empty() {
            return;
        }
        self.data.update(cx, |data, cx| {
            data.run(cx, move |db, _| {
                actions::add_source(&db.connect()?, &url)?;
                Ok(Some("Added. It's read right away.".into()))
            });
            data.sync_now(cx);
        });
        self.url.update(cx, |s, cx| s.set_value("", window, cx));
    }

    /// Saves what the source's folder field holds.
    fn save_folder(&mut self, id: i64, cx: &mut Context<Self>) {
        let Some(input) = self.folders.get(&id) else { return };
        let folder = input.read(cx).value().to_string();
        self.data.update(cx, |d, cx| {
            d.run(cx, move |db, _| {
                actions::set_source_folder(&db.connect()?, id, &folder)?;
                Ok(Some("Folder saved; new downloads of this source go there.".into()))
            })
        });
    }

    /// Makes the folder fields of sources that don't have one yet.
    fn ensure_folder_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sources: Vec<(i64, String)> = self
            .data
            .read(cx)
            .snapshot()
            .sources
            .iter()
            .map(|s| (s.source.id, s.source.folder.clone().unwrap_or_default()))
            .collect();
        for (id, folder) in sources {
            self.folders.entry(id).or_insert_with(|| {
                cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder("(library root)")
                        .default_value(folder)
                })
            });
        }
    }
}

impl Render for SourcesPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_folder_inputs(window, cx);
        let theme = cx.theme().clone();
        let snapshot = self.data.read(cx).snapshot().clone();
        let settings = &snapshot.settings;
        let library = settings.library_dir.display().to_string();

        let add = h_flex()
            .gap_2()
            .child(div().flex_1().child(Input::new(&self.url)))
            .child(
                Button::new("add-source")
                    .icon(IconName::Plus)
                    .label("Add")
                    .primary()
                    .on_click(cx.listener(|this, _, window, cx| this.add(window, cx))),
            );

        let names: Vec<(i64, Option<String>)> = snapshot
            .sources
            .iter()
            .map(|row| (row.source.id, row.source.name.clone()))
            .collect();
        let playlists = unz_core::playlists::playlist_paths(&settings.library_dir, &names);
        let rows = snapshot.sources.iter().map(|row| {
            let s = &row.source;
            let id = s.id;
            let folder_input = self.folders.get(&id).cloned();
            let url = s.url.clone();
            let confirming = self.confirm_remove == Some(id);
            let playlist = settings.library.write_playlists.then(|| {
                playlists
                    .get(&id)
                    .and_then(|p| p.file_name())
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default()
            });
            h_flex()
                .gap_4()
                .p_4()
                .items_start()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .when(!s.enabled, |row| row.opacity(0.6))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1()
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .truncate()
                                .child(s.name.clone().unwrap_or_else(|| "(not synced yet)".into())),
                        )
                        .child(
                            div()
                                .id(SharedString::from(format!("url-{id}")))
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .cursor_pointer()
                                .hover(|s| s.underline())
                                .child(url.clone())
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        )
                        .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                            "{} · {} tracks, {} in your library · synced {}{}",
                            kind_label(s.kind),
                            row.tracks,
                            row.have,
                            ago(s.last_synced_at),
                            if s.enabled { "" } else { " · sync paused" }
                        ))),
                )
                .child(
                    v_flex()
                        .w(px(260.))
                        .gap_1()
                        .child(
                            h_flex()
                                .gap_2()
                                .when_some(folder_input.clone(), |row, input| {
                                    row.child(div().flex_1().child(Input::new(&input).small()))
                                })
                                .child(
                                    Button::new(SharedString::from(format!("folder-{id}")))
                                        .label("Set")
                                        .small()
                                        .on_click(cx.listener(move |this, _, _, cx| this.save_folder(id, cx))),
                                )
                                .child(
                                    crate::folder::choose_button(
                                        SharedString::from(format!("choose-folder-{id}")),
                                        cx,
                                        move |this: &mut Self, path, window, cx| {
                                            let library = this.data.read(cx).settings().library_dir.clone();
                                            // inside the library: as a subfolder name, which moves along with it
                                            let text = match path.strip_prefix(&library) {
                                                Ok(sub) if !sub.as_os_str().is_empty() => crate::folder::text(sub),
                                                _ => crate::folder::text(&path),
                                            };
                                            if let Some(input) = this.folders.get(&id) {
                                                input.update(cx, |s, cx| s.set_value(text, window, cx));
                                            }
                                            this.save_folder(id, cx);
                                        },
                                    )
                                    .label("")
                                    .tooltip("Choose the folder"),
                                ),
                        )
                        .when_some(playlist, |col, name| {
                            col.child(
                                div()
                                    .text_xs()
                                    .text_color(theme.muted_foreground)
                                    .truncate()
                                    .child(format!("playlist: {name}")),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new(SharedString::from(format!("toggle-{id}")))
                                .label(if s.enabled { "Pause sync" } else { "Resume sync" })
                                .small()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.data
                                        .update(cx, |d, cx| d.change(cx, move |c| actions::toggle_source(c, id)));
                                })),
                        )
                        .child({
                            let button = Button::new(SharedString::from(format!("remove-{id}")))
                                .icon(IconName::Trash)
                                .label(if confirming {
                                    "Remove? Its tracks stay"
                                } else {
                                    "Remove"
                                })
                                .small()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.confirm_remove == Some(id) {
                                        this.confirm_remove = None;
                                        this.folders.remove(&id);
                                        this.data
                                            .update(cx, |d, cx| d.change(cx, move |c| actions::delete_source(c, id)));
                                    } else {
                                        this.confirm_remove = Some(id);
                                        cx.notify();
                                    }
                                }));
                            if confirming { button.danger() } else { button.ghost() }
                        }),
                )
        });

        let sync_hours = settings.worker.sync_interval_min as f64 / 60.0;
        let footer = v_flex()
            .gap_2()
            .text_sm()
            .text_color(theme.muted_foreground)
            .child(format!(
                "Downloads go to {library} (change it in Settings), or to the source's folder: a name is a \
                 subfolder of the library, a full path is used as is."
            ))
            .when(settings.library.write_playlists, |col| {
                col.child(
                    h_flex()
                        .gap_2()
                        .child(format!(
                            "Each source also gets a playlist in {library}/_playlists/, in the source's order, \
                             for importing into Rekordbox."
                        ))
                        .child(
                            Button::new("write-playlists")
                                .label("Write playlists now")
                                .small()
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.data.update(cx, |d, cx| d.write_playlists(cx))),
                                ),
                        ),
                )
            })
            .child(
                h_flex()
                    .gap_2()
                    .when(snapshot.sync_paused, |row| {
                        row.child(
                            div()
                                .text_color(theme.yellow)
                                .child("Syncing is paused for all sources."),
                        )
                    })
                    .child(
                        Button::new("pause-sync")
                            .label(if snapshot.sync_paused {
                                "Resume syncing"
                            } else {
                                "Pause syncing all"
                            })
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.data.update(cx, |d, cx| d.toggle_pause(Pause::Sync, cx))
                            })),
                    )
                    .child(
                        Button::new("sync-all")
                            .icon(IconName::RefreshCw)
                            .label("Sync now")
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| this.data.update(cx, |d, cx| d.sync_now(cx)))),
                    ),
            )
            .child(format!(
                "A paused source keeps its tracks; it's just not re-read. New sources are read right away; the \
                 others every {sync_hours:.1} hours unless syncing is paused."
            ));

        v_flex()
            .gap_3()
            .child(add)
            .when(snapshot.sources.is_empty(), |col| {
                col.child(div().text_color(theme.muted_foreground).child("No sources yet."))
            })
            .children(rows)
            .child(footer)
    }
}
