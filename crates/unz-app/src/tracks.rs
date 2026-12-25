//! The track list: a search box, status filters and a virtualized table.
//!
//! Two views: **List**, one line per track, and **Waveforms**, taller rows
//! with the picture and a small waveform (with the beat grid and cues).

use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState};
use gpui_kit::component::{ActiveTheme as _, Icon, Sizable as _, Size, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use unz_core::analysis::key::Key;
use unz_core::models::TrackStatus;
use unz_core::normalize::fold;
use unz_core::store::{self, TrackRow};

use crate::cover::{CoverState, cover};
use crate::data::{AppData, FileState, ago, quality_chip, status_chip};
use crate::player::{OpenTrack, PlayState, PlayerBar};
use crate::playlists_page::add_menu;
use crate::waveform_view::{WaveData, WaveView};

/// How the list looks.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListView {
    /// One line per track.
    List,
    /// Taller rows with the picture and the waveform.
    Waveforms,
}

impl ListView {
    fn name(self) -> &'static str {
        match self {
            ListView::List => "list",
            ListView::Waveforms => "waveforms",
        }
    }

    fn parse(name: &str) -> ListView {
        match name {
            "waveforms" => ListView::Waveforms,
            _ => ListView::List,
        }
    }
}

/// Slices in a list waveform: enough for a column a few hundred pixels wide.
const THUMB_COLUMNS: usize = 360;

/// Which tracks the table shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Filter {
    All,
    Status(TrackStatus),
    /// Sounds bad, or looking for a better version.
    LowQuality,
    /// Every music file there is, also those that aren't from a list.
    Library,
}

impl Filter {
    fn matches(self, row: &TrackRow) -> bool {
        // files that are only tracks because they're in a playlist or were opened
        if row.track.kind == store::FILE_KIND {
            return self == Filter::Library;
        }
        match self {
            Filter::Library => row.track.local_path.is_some(),
            Filter::All => true,
            Filter::Status(s) => row.track.status == s,
            Filter::LowQuality => row.track.quality_grade.as_deref() == Some("audible") || row.track.upgrading(),
        }
    }
}

/// The filter buttons above the table, in this order.
const FILTERS: &[(Filter, &str)] = &[
    (Filter::All, "All"),
    (Filter::Library, "Whole library"),
    (Filter::Status(TrackStatus::NeedsReview), "Needs review"),
    (Filter::Status(TrackStatus::NotFound), "Not found"),
    (Filter::Status(TrackStatus::Imported), "Imported"),
    (Filter::Status(TrackStatus::InLibrary), "In library"),
    (Filter::LowQuality, "Low quality"),
    (Filter::Status(TrackStatus::Failed), "Failed"),
    (Filter::Status(TrackStatus::Ignored), "Ignored"),
];

pub struct TracksView {
    data: Entity<AppData>,
    search: Entity<InputState>,
    table: Entity<TableState<TracksTable>>,
    filter: Filter,
    /// Only tracks with this sound tag.
    tag: Option<String>,
    view: ListView,
    /// Small waveforms, by track, with the file they were read from (`None`:
    /// not analyzed). Read in the background once the Waveforms view is on.
    thumbs: HashMap<i64, (String, Option<WaveData>)>,
    reading_thumbs: bool,
    /// This page is the one shown (reading the whole library waits for that).
    shown: bool,
    // Subscriptions end when dropped, so the view keeps them for its lifetime.
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OpenTrack> for TracksView {}

impl TracksView {
    pub fn new(data: Entity<AppData>, player: Entity<PlayerBar>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search artist, title, mix or source"));
        let ui = &data.read(cx).settings().ui;
        let view = ListView::parse(&ui.track_view);
        let mut delegate = TracksTable::new(data.clone(), player.clone(), cx.weak_entity());
        delegate.saved_widths = ui.track_columns.clone();
        delegate.hidden = ui.hidden_columns.clone();
        delegate.set_view(view);
        let table = cx.new(|cx| TableState::new(delegate, window, cx).col_movable(false));
        let subscriptions = vec![
            // the list is drawn only when it changes: covers show what plays
            cx.subscribe(&player, |this, _, _: &PlayState, cx| {
                this.table.update(cx, |_, cx| cx.notify());
                cx.notify();
            }),
            cx.subscribe_in(&search, window, |this, _, event, _, cx| {
                if matches!(event, InputEvent::Change) {
                    this.apply(cx);
                }
            }),
            // which file is being analysed now
            cx.observe(&data.read(cx).activity(), |this, _, cx| {
                this.table.update(cx, |_, cx| cx.notify());
                cx.notify();
            }),
            // new data from the database: hand it to the table
            cx.observe(&data, |this, _, cx| this.apply(cx)),
            // a click on a row opens the track; widened columns are remembered
            cx.subscribe(&table, |this, table, event: &TableEvent, cx| {
                if let TableEvent::ColumnWidthsChanged(widths) = event {
                    let widths = widths.clone();
                    let saved = table.update(cx, |t, _| t.delegate_mut().set_widths(&widths));
                    this.data.update(cx, |d, cx| {
                        d.change(cx, move |c| unz_core::config::save(c, "ui.track_columns", saved))
                    });
                    return;
                }
                let (TableEvent::SelectRow(row) | TableEvent::DoubleClickedRow(row)) = *event else {
                    return;
                };
                let id = table.read(cx).delegate().track_id(row);
                // forget the selection, so coming back and clicking the same row works
                table.update(cx, |t, cx| t.clear_selection(cx));
                if let Some(id) = id {
                    cx.emit(OpenTrack(id));
                }
            }),
        ];
        let mut view = TracksView {
            data,
            search,
            table,
            filter: Filter::All,
            tag: None,
            view,
            thumbs: HashMap::new(),
            reading_thumbs: false,
            shown: false,
            _subscriptions: subscriptions,
        };
        view.apply(cx);
        view
    }

    /// Shows only these tracks.
    pub fn set_tag(&mut self, tag: Option<String>, cx: &mut Context<Self>) {
        self.tag = tag;
        self.apply(cx);
    }

    pub fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
        self.want_library(cx);
        self.apply(cx);
    }

    /// The page is opened or left.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        self.shown = shown;
        self.want_library(cx);
    }

    /// The whole library is read only while it's looked at.
    fn want_library(&self, cx: &mut Context<Self>) {
        let want = self.shown && self.filter == Filter::Library;
        self.data.update(cx, |d, cx| d.show_library(want, cx));
    }

    /// The bar under the filters while tracks are ticked.
    fn render_picked(&self, cx: &mut Context<Self>) -> Option<Div> {
        let picked = self.table.read(cx).delegate().picked.clone();
        if picked.is_empty() {
            return None;
        }
        let ids = picked.ids.clone();
        let table = self.table.downgrade();
        let clear = move |cx: &mut App| {
            table
                .update(cx, |t, cx| {
                    t.delegate_mut().picked = Picked::default();
                    cx.notify();
                })
                .ok();
        };
        let (data, clear_added, clear_asked, for_menu) = (self.data.clone(), clear.clone(), clear.clone(), ids.clone());
        Some(
            h_flex()
                .gap_2()
                .px_3()
                .py_1p5()
                .rounded(cx.theme().radius)
                .bg(cx.theme().accent.opacity(0.6))
                .child(div().text_sm().child(match ids.len() {
                    1 => "1 track ticked".to_string(),
                    n => format!("{n} tracks ticked"),
                }))
                .child(
                    Button::new("picked-add")
                        .icon(IconName::ListPlus)
                        .label("Add to playlist")
                        .small()
                        .primary()
                        .dropdown_menu(move |menu, _, cx| {
                            add_menu(menu, &data, for_menu.clone(), clear_added.clone(), cx)
                        }),
                )
                .child(
                    Button::new("picked-analyse")
                        .icon(IconName::ListStart)
                        .label("Analyse next")
                        .small()
                        .tooltip("Before all others, in this order; also while the analysis is paused")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.data.update(cx, |d, cx| d.analyse_next(&ids, cx));
                            clear_asked(cx);
                            cx.notify();
                        })),
                )
                .child(
                    Button::new("picked-clear")
                        .icon(IconName::X)
                        .label("Untick all")
                        .small()
                        .ghost()
                        .on_click(cx.listener(move |_, _, _, cx| {
                            clear(cx);
                            cx.notify();
                        })),
                ),
        )
    }

    /// Shows or hides a column; remembered.
    fn toggle_column(&mut self, key: &'static str, cx: &mut Context<Self>) {
        let view = self.view;
        let hidden = self.table.update(cx, |table, cx| {
            let d = table.delegate_mut();
            if let Some(i) = d.hidden.iter().position(|h| h == key) {
                d.hidden.remove(i);
            } else {
                d.hidden.push(key.to_owned());
            }
            d.set_view(view);
            let hidden = d.hidden.clone();
            table.refresh(cx);
            hidden
        });
        self.data.update(cx, |d, cx| {
            d.change(cx, move |c| {
                unz_core::config::save(c, "ui.hidden_columns", hidden.into())
            })
        });
        self.apply(cx);
    }

    fn set_view(&mut self, view: ListView, cx: &mut Context<Self>) {
        self.view = view;
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_view(view);
            table.refresh(cx);
        });
        let name = view.name();
        self.data.update(cx, |d, cx| {
            d.change(cx, move |c| unz_core::config::save(c, "ui.track_view", name.into()))
        });
        self.apply(cx);
    }

    /// Reads the waveforms of tracks that have none yet, or whose file is new or
    /// was analysed since, off the UI thread, then hands them to the table.
    fn read_thumbs(&mut self, cx: &mut Context<Self>) {
        if self.view != ListView::Waveforms || self.reading_thumbs {
            return;
        }
        // (track, path, what was read: the path and when it was analysed)
        let wanted: Vec<(i64, String, String)> = self
            .rows(cx)
            .iter()
            .filter_map(|r| {
                let path = r.track.local_path.clone()?;
                let version = format!("{} {path}", r.file.analyzed_at.as_deref().unwrap_or("-"));
                Some((r.track.id, path, version))
            })
            .filter(|(id, _, version)| self.thumbs.get(id).is_none_or(|(read, _)| read != version))
            .collect();
        if wanted.is_empty() {
            return;
        }
        self.reading_thumbs = true;
        let db = self.data.read(cx).db().clone();
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move {
                    let conn = db.connect()?;
                    let mut out = Vec::with_capacity(wanted.len());
                    for (id, path, version) in wanted {
                        let wave = store::file_analysis(&conn, &path)?
                            .map(|a| WaveData::from_analysis(&a))
                            .filter(|w| !w.is_empty())
                            .map(|w| w.thumbnail(THUMB_COLUMNS));
                        out.push((id, version, wave));
                    }
                    anyhow::Ok(out)
                })
                .await;
            this.update(cx, |view, cx| {
                view.reading_thumbs = false;
                match read {
                    Ok(read) => {
                        for (id, version, wave) in read {
                            view.thumbs.insert(id, (version, wave));
                        }
                    }
                    Err(e) => log::warn!("reading waveforms for the list: {e:#}"),
                }
                let thumbs: HashMap<i64, WaveData> = view
                    .thumbs
                    .iter()
                    .filter_map(|(id, (_, w))| Some((*id, w.clone()?)))
                    .collect();
                view.table.update(cx, |table, cx| {
                    table.delegate_mut().thumbs = Arc::new(thumbs);
                    cx.notify();
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The rows the filter picks from (a clone of the Arc, not of the list).
    fn rows(&self, cx: &App) -> Arc<Vec<TrackRow>> {
        let snapshot = self.data.read(cx).snapshot();
        match self.filter {
            Filter::Library => snapshot.files.clone(),
            _ => snapshot.tracks.clone(),
        }
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        self.read_thumbs(cx);
        let rows = self.rows(cx);
        let query = fold(&self.search.read(cx).value());
        let filter = self.filter;
        let tag = self.tag.clone();
        self.table.update(cx, |table, cx| {
            table.delegate_mut().set_rows(rows, query, filter, tag);
            table.refresh(cx);
            cx.notify();
        });
        cx.notify();
    }
}

impl Render for TracksView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.table.read(cx).delegate().visible.len();
        let searching = !self.search.read(cx).value().is_empty();
        let snapshot = self.data.read(cx).snapshot();
        let low = snapshot.wanted().filter(|r| Filter::LowQuality.matches(r)).count();
        let reading = self.filter == Filter::Library && snapshot.files.is_empty() && snapshot.library.0 > 0;
        let flagged: Vec<i64> = snapshot
            .wanted()
            .filter(|r| r.track.flagged())
            .map(|r| r.track.id)
            .collect();
        let filters = FILTERS
            .iter()
            .filter(|(f, _)| *f != Filter::LowQuality || low > 0)
            .map(|&(filter, label)| {
                let count = match filter {
                    Filter::Status(s) => self.data.read(cx).snapshot().count(s),
                    Filter::All => self.data.read(cx).snapshot().wanted().count() as i64,
                    Filter::Library => self.data.read(cx).snapshot().library.0,
                    Filter::LowQuality => low as i64,
                };
                let button = Button::new(SharedString::from(format!("filter-{label}")))
                    .label(format!("{label} {count}"))
                    .small()
                    .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)));
                if self.filter == filter {
                    button.primary()
                } else {
                    button.ghost()
                }
            });
        let filters: Vec<Button> = filters.collect();
        let look_again = (self.filter == Filter::LowQuality && !flagged.is_empty()).then(|| {
            Button::new("look-again-all")
                .icon(IconName::RefreshCw)
                .label(format!("Look again for all {}", flagged.len()))
                .small()
                .tooltip("Search Soulseek again for better versions of every low-quality track")
                .on_click(cx.listener(move |this, _, _, cx| {
                    let ids = flagged.clone();
                    this.data.update(cx, |d, cx| {
                        d.run(cx, move |db, _| {
                            let n = unz_core::actions::look_for_better(&db.connect()?, &ids)?;
                            Ok(Some(format!("Looking for better versions of {n} tracks.")))
                        })
                    });
                }))
        });
        // the tag filter: every tag on some track, with how many
        let mut counts: BTreeMap<String, usize> = BTreeMap::new();
        for row in self.rows(cx).iter() {
            for tag in &row.tags {
                *counts.entry(tag.clone()).or_default() += 1;
            }
        }
        let tag_menu = (!counts.is_empty() || self.tag.is_some()).then(|| {
            let me = cx.entity().downgrade();
            let label = match &self.tag {
                Some(tag) => format!("Tag: {tag}"),
                None => "Any tag".into(),
            };
            let chosen = self.tag.is_some();
            let button = Button::new("tag-filter")
                .icon(IconName::Tag)
                .label(label)
                .small()
                .when(chosen, |b| b.primary())
                .when(!chosen, |b| b.ghost());
            button.dropdown_menu(move |menu, _, _| {
                let any = me.clone();
                let mut menu = menu.item(PopupMenuItem::new("Any tag").on_click(move |_, _, cx| {
                    any.update(cx, |v, cx| v.set_tag(None, cx)).ok();
                }));
                for (tag, n) in &counts {
                    let (me, tag) = (me.clone(), tag.clone());
                    menu = menu.item(PopupMenuItem::new(format!("{tag}  ({n})")).on_click(move |_, _, cx| {
                        me.update(cx, |v, cx| v.set_tag(Some(tag.clone()), cx)).ok();
                    }));
                }
                menu
            })
        });
        let hidden = self.table.read(cx).delegate().hidden.clone();
        let me = cx.entity().downgrade();
        let column_menu = Button::new("columns")
            .icon(IconName::Columns3)
            .label("Columns")
            .small()
            .ghost()
            .dropdown_menu(move |mut menu, _, _| {
                for (key, name) in OPTIONAL {
                    let me = me.clone();
                    let shown = !hidden.iter().any(|h| h == key);
                    menu = menu.item(PopupMenuItem::new(name).checked(shown).on_click(move |_, _, cx| {
                        me.update(cx, |v, cx| v.toggle_column(key, cx)).ok();
                    }));
                }
                menu
            });
        let current = self.view;
        let view_button = |view: ListView, icon: IconName, tip: &'static str| {
            let button = Button::new(SharedString::from(format!("view-{}", view.name())))
                .icon(icon)
                .small()
                .tooltip(tip)
                .on_click(cx.listener(move |this, _, _, cx| this.set_view(view, cx)));
            if view == current {
                button.primary()
            } else {
                button.ghost()
            }
        };
        v_flex()
            .size_full()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(
                        div().w(px(240.)).child(
                            Input::new(&self.search)
                                .prefix(Icon::new(IconName::Search))
                                .cleanable(true),
                        ),
                    )
                    .children(filters)
                    .children(look_again)
                    .child(div().flex_1())
                    .children(tag_menu)
                    .child(column_menu)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(view_button(ListView::List, IconName::List, "List: one line per track"))
                            .child(view_button(
                                ListView::Waveforms,
                                IconName::AudioWaveform,
                                "Waveforms: bigger rows with the picture and the waveform",
                            )),
                    )
                    // only worth saying while searching; the filter buttons already show their counts
                    .when(searching, |row| {
                        row.child(
                            div()
                                .ml_auto()
                                .text_sm()
                                .text_color(cx.theme().muted_foreground)
                                .child(format!("{shown} found")),
                        )
                    }),
            )
            .children(self.render_picked(cx))
            .when(reading, |el| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child("Reading the library…"),
                )
            })
            .child(
                DataTable::new(&self.table)
                    .stripe(true)
                    .when(self.view == ListView::Waveforms, |t| {
                        t.with_size(Size::Size(px(56.))).header_row_height(px(32.))
                    }),
            )
    }
}

/// The rows that are ticked, in the order they were.
#[derive(Clone, Default)]
struct Picked {
    ids: Vec<i64>,
    set: HashSet<i64>,
    /// The one ticked last: Shift takes everything from there.
    last: Option<i64>,
}

impl Picked {
    fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    fn set(&mut self, id: i64, on: bool) {
        if on {
            if self.set.insert(id) {
                self.ids.push(id);
            }
        } else if self.set.remove(&id) {
            self.ids.retain(|i| *i != id);
        }
    }
}

/// Feeds the table: which rows to show, in which order, and how cells look.
pub struct TracksTable {
    rows: Arc<Vec<TrackRow>>,
    /// Indexes into `rows` that pass the search and filter, in display order.
    visible: Vec<usize>,
    columns: Vec<Column>,
    query: String,
    filter: Filter,
    tag: Option<String>,
    sort: Option<(SharedString, ColumnSort)>,
    /// For the play button and the right-click menu.
    data: Entity<AppData>,
    player: Entity<PlayerBar>,
    /// The view, to open a track from the menu.
    table: WeakEntity<TracksView>,
    /// Widths the user gave columns, also those of the other view.
    saved_widths: BTreeMap<String, f32>,
    /// Columns switched off in the Columns menu.
    hidden: Vec<String>,
    /// Small waveforms for the Waveforms view, by track.
    thumbs: Arc<HashMap<i64, WaveData>>,
    picked: Picked,
}

impl TracksTable {
    /// Ticks a row or takes the tick off; with `range`, all rows from the last one too.
    fn pick(&mut self, id: i64, on: bool, range: bool) {
        let at = |id: i64| self.visible.iter().position(|&i| self.rows[i].track.id == id);
        let span = match (range, self.picked.last.and_then(at), at(id)) {
            (true, Some(a), Some(b)) => a.min(b)..=a.max(b),
            (_, _, Some(b)) => b..=b,
            _ => return,
        };
        let ids: Vec<i64> = self.visible[span].iter().map(|&i| self.rows[i].track.id).collect();
        for i in ids {
            self.picked.set(i, on);
        }
        self.picked.last = Some(id);
    }

    /// Ticks every row shown, or none.
    fn pick_all(&mut self, on: bool) {
        self.picked = Picked::default();
        if on {
            self.picked.ids = self.visible.iter().map(|&i| self.rows[i].track.id).collect();
            self.picked.set = self.picked.ids.iter().copied().collect();
        }
    }

    /// The track shown in this row.
    fn track_id(&self, row: usize) -> Option<i64> {
        self.visible
            .get(row)
            .and_then(|&i| self.rows.get(i))
            .map(|r| r.track.id)
    }

    fn new(data: Entity<AppData>, player: Entity<PlayerBar>, table: WeakEntity<TracksView>) -> Self {
        TracksTable {
            rows: Arc::default(),
            visible: Vec::new(),
            columns: columns(ListView::List),
            query: String::new(),
            filter: Filter::All,
            tag: None,
            sort: None,
            data,
            player,
            table,
            saved_widths: BTreeMap::new(),
            hidden: Vec::new(),
            thumbs: Arc::default(),
            picked: Picked::default(),
        }
    }

    /// The columns of a view, at the widths the user gave them.
    fn set_view(&mut self, view: ListView) {
        self.columns = shown_columns(view, &self.hidden);
        for column in &mut self.columns {
            if let Some(&w) = self.saved_widths.get(column.key.as_ref()) {
                column.width = px(w.clamp(30.0, 1200.0));
            }
        }
    }

    /// Keeps widths the user dragged, so the next refresh doesn't snap them back;
    /// returns them for saving.
    fn set_widths(&mut self, widths: &[Pixels]) -> serde_json::Value {
        for (column, w) in self.columns.iter_mut().zip(widths) {
            column.width = *w;
            self.saved_widths.insert(column.key.to_string(), f32::from(*w).round());
        }
        let map: serde_json::Map<String, serde_json::Value> = self
            .saved_widths
            .iter()
            .map(|(k, w)| (k.clone(), (*w).into()))
            .collect();
        map.into()
    }

    fn set_rows(&mut self, rows: Arc<Vec<TrackRow>>, query: String, filter: Filter, tag: Option<String>) {
        self.rows = rows;
        self.query = query;
        self.filter = filter;
        self.tag = tag;
        self.update_visible();
    }

    fn matches(&self, row: &TrackRow) -> bool {
        if !self.filter.matches(row) {
            return false;
        }
        if let Some(tag) = &self.tag
            && !row.tags.contains(tag)
        {
            return false;
        }
        if self.query.is_empty() {
            return true;
        }
        let t = &row.track;
        let haystack = [t.artist.as_str(), t.title.as_str(), t.mix.as_deref().unwrap_or("")]
            .into_iter()
            .chain(row.sources.iter().map(String::as_str))
            .chain(row.tags.iter().map(String::as_str))
            .chain(row.file.sound.style())
            .map(fold)
            .collect::<Vec<_>>()
            .join(" ");
        self.query.split(' ').all(|word| haystack.contains(word))
    }

    fn update_visible(&mut self) {
        let mut visible: Vec<usize> = (0..self.rows.len()).filter(|&i| self.matches(&self.rows[i])).collect();
        if let Some((key, sort)) = &self.sort {
            let rows = &self.rows;
            visible.sort_by(|&a, &b| {
                let order = compare(&rows[a], &rows[b], key);
                if *sort == ColumnSort::Descending {
                    order.reverse()
                } else {
                    order
                }
            });
        }
        self.visible = visible;
    }

    /// The bar above the table shows how many are ticked.
    fn redraw_view(&self, cx: &mut App) {
        let view = self.table.clone();
        cx.defer(move |cx| {
            view.update(cx, |_, cx| cx.notify()).ok();
        });
    }

    fn row(&self, row_ix: usize) -> &TrackRow {
        &self.rows[self.visible[row_ix]]
    }
}

/// A small rounded label for a sound tag.
pub fn tag_chip(tag: &str, cx: &App) -> Div {
    div()
        .flex_none()
        .px_1p5()
        .rounded(px(4.))
        .text_xs()
        .bg(cx.theme().accent)
        .text_color(cx.theme().accent_foreground)
        .child(tag.to_string())
}

/// The table's columns in a view, at their first widths.
/// Columns that can be switched off, with their names in the Columns menu.
const OPTIONAL: [(&str, &str); 11] = [
    ("bpm", "BPM"),
    ("key", "Key"),
    ("energy", "Energy"),
    ("style", "Style"),
    ("tags", "Tags"),
    ("analysis", "Analysis"),
    ("status", "Status"),
    ("quality", "File"),
    ("sources", "From"),
    ("added", "Added"),
    ("note", "Note"),
];

/// The columns of a view, without those switched off.
fn shown_columns(view: ListView, hidden: &[String]) -> Vec<Column> {
    let mut columns = columns(view);
    columns.retain(|c| !hidden.iter().any(|h| h == c.key.as_ref()));
    columns
}

fn columns(view: ListView) -> Vec<Column> {
    let waveforms = view == ListView::Waveforms;
    // the Waveforms view's cover plays the track, so it needs no play button
    let mut columns = vec![Column::new("pick", "").width(36.).resizable(false)];
    columns.push(if waveforms {
        Column::new("art", "").width(56.)
    } else {
        Column::new("play", "").width(40.)
    });
    columns.extend([
        Column::new("artist", "Artist").width(180.).sortable(),
        Column::new("title", "Title").width(260.).sortable(),
    ]);
    if waveforms {
        columns.push(Column::new("wave", "Waveform").width(320.));
    }
    columns.extend([
        Column::new("bpm", "BPM").width(64.).sortable(),
        Column::new("key", "Key").width(54.).sortable(),
        Column::new("energy", "Energy").width(64.).sortable(),
        Column::new("style", "Style").width(130.).sortable(),
        Column::new("tags", "Tags").width(170.),
        Column::new("analysis", "Analysis").width(96.),
        Column::new("status", "Status").width(110.).sortable(),
        Column::new("quality", "File").width(200.).sortable(),
        Column::new("sources", "From").width(130.),
        Column::new("added", "Added").width(96.).sortable().descending(),
        Column::new("note", "Note").width(200.),
    ]);
    columns
}

/// Orders two tracks by one column. Case-insensitive for text.
pub fn compare(ra: &TrackRow, rb: &TrackRow, key: &str) -> Ordering {
    // keys by Camelot number, then A before B: neighbours on the wheel sort together
    let camelot = |r: &TrackRow| {
        r.file
            .key
            .as_deref()
            .and_then(Key::parse)
            .map(|k| (k.camelot_number(), !k.minor))
    };
    match key {
        "bpm" => return ra.file.bpm.unwrap_or(0.0).total_cmp(&rb.file.bpm.unwrap_or(0.0)),
        "key" => return camelot(ra).cmp(&camelot(rb)),
        "energy" => return ra.file.energy.cmp(&rb.file.energy),
        "style" => return ra.file.sound.style().cmp(&rb.file.sound.style()),
        _ => {}
    }
    let (a, b) = (&ra.track, &rb.track);
    match key {
        "artist" => a.artist.to_lowercase().cmp(&b.artist.to_lowercase()),
        "title" => a.title.to_lowercase().cmp(&b.title.to_lowercase()),
        "status" => a.status.cmp(&b.status),
        "quality" => a.quality().cmp(&b.quality()),
        "added" => a.created_at.cmp(&b.created_at),
        _ => Ordering::Equal,
    }
}

impl TableDelegate for TracksTable {
    fn columns_count(&self, _: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _: &App) -> usize {
        self.visible.len()
    }

    fn column(&self, col_ix: usize, _: &App) -> Column {
        self.columns[col_ix].clone()
    }

    /// The tick box in the header takes all rows shown.
    fn render_th(&mut self, col_ix: usize, _: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let column = &self.columns[col_ix];
        if column.key.as_ref() != "pick" {
            return div().w_full().child(column.name.clone()).into_any_element();
        }
        let shown = self.visible.len();
        let ticked = self
            .visible
            .iter()
            .filter(|&&i| self.picked.set.contains(&self.rows[i].track.id))
            .count();
        Checkbox::new("pick-all")
            .accessibility_label("Tick every track shown")
            .checked(shown > 0 && ticked == shown)
            .indeterminate(ticked > 0 && ticked < shown)
            .on_change(cx.listener(|table, on: &bool, _, cx| {
                table.delegate_mut().pick_all(*on);
                table.delegate().redraw_view(cx);
                cx.notify();
            }))
            .into_any_element()
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _: &mut Window, _: &mut Context<TableState<Self>>) {
        self.sort = match sort {
            ColumnSort::Default => None, // back to newest first
            sort => Some((self.columns[col_ix].key.clone(), sort)),
        };
        self.update_visible();
    }

    fn render_td(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> impl IntoElement {
        let row = self.row(row_ix);
        let t = &row.track;
        let id = t.id;
        let muted = cx.theme().muted_foreground;
        let cell = match self.columns[col_ix].key.as_ref() {
            // a click beside the box shouldn't open the track either
            "pick" => div()
                .id(("pick-cell", row_ix))
                .size_full()
                .flex()
                .items_center()
                .on_click(|_, _, cx| cx.stop_propagation())
                .child(
                    Checkbox::new(SharedString::from(format!("pick-{id}")))
                        .accessibility_label("Tick this track")
                        .checked(self.picked.set.contains(&id))
                        .on_change(cx.listener(move |table, on: &bool, window, cx| {
                            let range = window.modifiers().shift;
                            table.delegate_mut().pick(id, *on, range);
                            table.delegate().redraw_view(cx);
                            cx.notify();
                        })),
                )
                .into_any_element(),
            "analysis" => {
                let data = self.data.read(cx);
                let state = data.activity().read(cx).state_of(row, data.settings());
                let theme = cx.theme();
                let (text, color) = match state {
                    FileState::None => (String::new(), muted),
                    FileState::Analysing => ("analysing…".into(), theme.blue),
                    FileState::Next(1) => ("next".into(), theme.yellow),
                    FileState::Next(n) => (format!("next, no. {n}"), theme.yellow),
                    FileState::Waiting => ("waiting".into(), muted.opacity(0.7)),
                    FileState::Done => ("done".into(), theme.green),
                    FileState::Failed(_) => ("can't read it".into(), theme.red),
                };
                div().text_xs().text_color(color).child(text).into_any_element()
            }
            "art" => {
                let picture = self.data.read(cx).snapshot().picture(t);
                let state = self.player.read(cx).state_of(id);
                let player = self.player.clone();
                let file = t.local_path.clone();
                let label = format!("{} – {}", t.artist, t.full_title());
                let hint = t.file_duration_s;
                cover(
                    SharedString::from(format!("cover-{id}")),
                    picture,
                    44.0,
                    state,
                    move |_, window, cx| match (state, &file) {
                        (CoverState::Idle, Some(path)) => {
                            let (path, label) = (path.clone().into(), label.clone());
                            player.update(cx, |p, cx| p.play(path, label, id, hint, window, cx));
                        }
                        (CoverState::Idle, None) => {}
                        _ => player.update(cx, |p, cx| p.toggle(cx)),
                    },
                    cx,
                )
                .into_any_element()
            }
            "wave" => match self.thumbs.get(&id) {
                Some(wave) => div()
                    .w_full()
                    .child(WaveView::whole(SharedString::from(format!("thumb-{id}")), wave, 40.0).render(cx))
                    .into_any_element(),
                None => div().into_any_element(),
            },
            "play" => match t.local_path.clone() {
                Some(path) => {
                    let player = self.player.clone();
                    let label = format!("{} – {}", t.artist, t.full_title());
                    let hint = t.file_duration_s;
                    Button::new(SharedString::from(format!("play-{id}")))
                        .icon(IconName::Play)
                        .ghost()
                        .xsmall()
                        .tooltip("Play the file")
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation(); // don't open the track as well
                            let (path, label) = (path.clone().into(), label.clone());
                            player.update(cx, |p, cx| p.play(path, label, id, hint, window, cx));
                        })
                        .into_any_element()
                }
                None => div().into_any_element(),
            },
            "note" => {
                let mut note = t.error.clone().unwrap_or_default();
                if t.quality_grade.as_deref().is_some_and(|g| g != "good")
                    && let Some(q) = &row.file.quality_note
                {
                    note = q.clone();
                }
                if matches!(t.status, TrackStatus::NotFound | TrackStatus::Failed) && t.next_attempt_at.is_some() {
                    if !note.is_empty() {
                        note += " · ";
                    }
                    note += &format!("retry {}", ago(t.next_attempt_at));
                }
                div()
                    .text_xs()
                    .text_color(muted)
                    .truncate()
                    .child(note)
                    .into_any_element()
            }
            "artist" => div().child(t.artist.clone()).into_any_element(),
            "title" => div().child(t.full_title()).into_any_element(),
            "status" => status_chip(t.status, cx).into_any_element(),
            "bpm" => div()
                .text_color(muted)
                .child(row.file.bpm.map(|b| format!("{b:.1}")).unwrap_or_default())
                .into_any_element(),
            "energy" => div()
                .text_color(muted)
                .child(row.file.energy.map(|e| e.to_string()).unwrap_or_default())
                .into_any_element(),
            "key" => {
                let notation = self.data.read(cx).settings().analysis.key_notation;
                div()
                    .text_color(muted)
                    .child(
                        row.file
                            .key
                            .as_deref()
                            .and_then(Key::parse)
                            .map(|k| k.written(notation))
                            .unwrap_or_default(),
                    )
                    .into_any_element()
            }
            "style" => div()
                .text_color(muted)
                .truncate()
                .child(row.file.sound.style().unwrap_or_default().to_string())
                .into_any_element(),
            "tags" => h_flex()
                .gap_1()
                .overflow_hidden()
                .children(row.tags.iter().map(|tag| tag_chip(tag, cx)))
                .into_any_element(),
            "quality" => h_flex()
                .gap_1()
                .text_color(muted)
                .child(t.quality())
                .children(quality_chip(t, cx))
                .into_any_element(),
            "sources" => div()
                .text_color(muted)
                .truncate()
                .child(row.sources.join(", "))
                .into_any_element(),
            "added" => div()
                .text_color(muted)
                .child(t.created_at.format("%Y-%m-%d").to_string())
                .into_any_element(),
            _ => div().into_any_element(),
        };
        // the taller rows of the Waveforms view: text in the middle, by the picture
        h_flex().size_full().min_w_0().child(cell)
    }

    /// Right-click on a row: what the track page offers, without opening it.
    fn context_menu(
        &mut self,
        row_ix: usize,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<TableState<Self>>,
    ) -> PopupMenu {
        let Some(row) = self.visible.get(row_ix).and_then(|&i| self.rows.get(i)) else {
            return menu;
        };
        let t = &row.track;
        let id = t.id;
        let (data, data2) = (self.data.clone(), self.data.clone());
        let own_file = t.kind == store::FILE_KIND;
        let again = !own_file && !matches!(t.status, TrackStatus::Searching | TrackStatus::Downloading);
        let ignore = !matches!(
            t.status,
            TrackStatus::Ignored | TrackStatus::Imported | TrackStatus::InLibrary
        );
        let play = t.local_path.clone().map(|path| {
            let player = self.player.clone();
            let label = format!("{} – {}", t.artist, t.full_title());
            let hint = t.file_duration_s;
            PopupMenuItem::new("Play")
                .icon(IconName::Play)
                .on_click(move |_, window, cx| {
                    let (path, label) = (path.clone().into(), label.clone());
                    player.update(cx, |p, cx| p.play(path, label, id, hint, window, cx));
                })
        });
        let table = self.table.clone();
        // on a ticked row, these two are for all that are ticked
        let ids = match self.picked.set.contains(&id) {
            true => self.picked.ids.clone(),
            false => vec![id],
        };
        let many = if ids.len() > 1 {
            format!(" ({} tracks)", ids.len())
        } else {
            String::new()
        };
        let state = {
            let data = self.data.read(cx);
            data.activity().read(cx).state_of(row, data.settings())
        };
        let analyse = (state != FileState::None || ids.len() > 1).then(|| {
            let (data, ids) = (self.data.clone(), ids.clone());
            let later = matches!(state, FileState::Next(_));
            let text = match state {
                FileState::Next(_) => "Don't analyse next",
                FileState::Done | FileState::Failed(_) => "Analyse again",
                _ => "Analyse next",
            };
            PopupMenuItem::new(format!("{text}{many}"))
                .icon(if later { IconName::X } else { IconName::ListStart })
                .on_click(move |_, _, cx| {
                    data.update(cx, |d, cx| match later {
                        true => d.analyse_later(&ids, cx),
                        false => d.analyse_next(&ids, cx),
                    });
                })
        });
        let lists = {
            let data = self.data.clone();
            PopupMenu::build(window, cx, move |menu, _, cx| add_menu(menu, &data, ids, |_| {}, cx))
        };
        let lists = PopupMenuItem::submenu(format!("Add to playlist{many}"), lists).icon(IconName::ListPlus);
        menu.when_some(play, |m, item| m.item(item))
            .item(
                PopupMenuItem::new("Open")
                    .icon(IconName::ExternalLink)
                    .on_click(move |_, _, cx| {
                        if let Some(view) = table.upgrade() {
                            view.update(cx, |_, cx| cx.emit(OpenTrack(id)));
                        }
                    }),
            )
            .item(lists)
            .when_some(analyse, |m, item| m.item(item))
            .when(again, |m| {
                m.item(
                    PopupMenuItem::new("Search again")
                        .icon(IconName::RefreshCw)
                        .on_click(move |_, _, cx| {
                            data.update(cx, |d, cx| {
                                d.change(cx, move |c| unz_core::actions::search_again(c, id, None))
                            });
                        }),
                )
            })
            .when(ignore, |m| {
                m.item(
                    PopupMenuItem::new("Ignore")
                        .icon(IconName::Ban)
                        .on_click(move |_, _, cx| {
                            data2.update(cx, |d, cx| d.change(cx, move |c| unz_core::actions::ignore(c, id)));
                        }),
                )
            })
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _: &App) -> Option<SharedString> {
        let row = self.rows.get(*self.visible.get(row_ix)?)?;
        let t = &row.track;
        Some(
            match self.columns.get(col_ix)?.key.as_ref() {
                "artist" => t.artist.clone(),
                "title" => t.full_title(),
                "status" => t.status.label().to_string(),
                "bpm" => row.file.bpm.map(|b| format!("{b:.1}")).unwrap_or_default(),
                "key" => row.file.key.clone().unwrap_or_default(),
                "energy" => row.file.energy.map(|e| e.to_string()).unwrap_or_default(),
                "quality" => t.quality(),
                "sources" => row.sources.join(", "),
                "added" => t.created_at.format("%Y-%m-%d").to_string(),
                _ => return None,
            }
            .into(),
        )
    }
}
