//! The window's root view: sidebar, header with the big button, and the page.

use gpui_kit::assets::IconName; // the full Lucide catalogue; component::IconName has only the built-in ones
use gpui_kit::component::button::{Button, ButtonRounded, ButtonVariants as _};
use gpui_kit::component::resizable::{h_resizable, resizable_panel};
use gpui_kit::component::sidebar::{Sidebar, SidebarFooter, SidebarGroup, SidebarHeader, SidebarMenu, SidebarMenuItem};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, TitleBar, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _; // .when(..) and .when_some(..)
use gpui_kit::*;
use unz_core::config::Settings;
use unz_core::db::Database;
use unz_core::models::TrackStatus;
use unz_core::slskd_manager::Status as SlskdStatus;

use crate::data::{AppData, Pause, WorkState};
use crate::overview::{OpenSettings, OverviewPage, grouped};
use crate::player::{OpenTrack, PlayerBar};
use crate::playlists_page::{PickTracks, PlaylistsPage, PutOnUsb};
use crate::settings_page::SettingsPage;
use crate::sources::SourcesPage;
use crate::track_page::{Expand, GoBack, TrackPage};
use crate::tracks::{Filter, TracksView};
use crate::updater::Updater;
use crate::usb_page::UsbPage;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Overview,
    Tracks,
    Review,
    Playlists,
    Sources,
    Usb,
    Settings,
    Track,
}

impl Page {
    fn title(self) -> &'static str {
        match self {
            Page::Overview => "Overview",
            Page::Tracks => "Tracks",
            Page::Review => "Review",
            Page::Playlists => "Playlists",
            Page::Sources => "Sources",
            Page::Usb => "USB",
            Page::Settings => "Settings",
            Page::Track => "Track",
        }
    }
}

pub struct Workspace {
    data: Entity<AppData>,
    scrollers: Scrollers,
    settings: Entity<SettingsPage>,
    tracks: Entity<TracksView>,
    playlists: Entity<PlaylistsPage>,
    usb: Entity<UsbPage>,
    track: Entity<TrackPage>,
    player: Entity<PlayerBar>,
    pub(crate) updater: Entity<Updater>,
    page: Page,
    /// Where "Back" on a track's page goes.
    previous: Page,
    /// The track page sits beside the track list instead of replacing it.
    docked: bool,
    /// "What's new" was looked at (once the data has loaded).
    whats_new_checked: bool,
    _subscriptions: Vec<Subscription>,
}

/// A page that scrolls as a whole. It's a view of its own so that it can be kept
/// (`cached`) while something else in the window changes: the player's waveform is
/// drawn for every frame of the screen, and the page behind it needn't be.
struct Scroller {
    page: AnyView,
    /// Beside the track list: closer to the edges, with a line between.
    docked: bool,
}

impl Render for Scroller {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("scroller")
            .size_full()
            .overflow_y_scroll()
            .map(|el| match self.docked {
                true => el.p_4().border_l_1().border_color(cx.theme().border),
                false => el.p_6(),
            })
            .child(self.page.clone())
    }
}

/// The pages that scroll as a whole.
struct Scrollers {
    overview: Entity<Scroller>,
    sources: Entity<Scroller>,
    usb: Entity<Scroller>,
    settings: Entity<Scroller>,
    track: Entity<Scroller>,
    docked_track: Entity<Scroller>,
}

impl Workspace {
    pub fn new(settings: Settings, db: Database, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let data = cx.new(|cx| AppData::new(settings, db, cx));
        let overview = cx.new(|cx| OverviewPage::new(data.clone(), cx));
        let player = cx.new(|cx| PlayerBar::new(data.clone(), window, cx));
        let tracks = cx.new(|cx| TracksView::new(data.clone(), player.clone(), window, cx));
        let playlists = cx.new(|cx| PlaylistsPage::new(data.clone(), player.clone(), window, cx));
        let sources = cx.new(|cx| SourcesPage::new(data.clone(), window, cx));
        let usb = cx.new(|cx| UsbPage::new(data.clone(), window, cx));
        let settings = cx.new(|cx| SettingsPage::new(data.clone(), window, cx));
        let track = cx.new(|cx| TrackPage::new(data.clone(), player.clone(), window, cx));
        let updater = cx.new(|cx| Updater::new(data.clone(), window, cx));
        let subscriptions = vec![
            // redraw the header when new data arrives
            cx.observe(&data, |_, _, cx| cx.notify()),
            cx.observe(&player, |_, _, cx| cx.notify()),
            cx.observe(&data.read(cx).activity(), |_, _, cx| cx.notify()),
            cx.subscribe(&playlists, |this, _, e: &OpenTrack, cx| this.open_track(e.0, cx)),
            cx.subscribe(&playlists, |this, _, e: &PutOnUsb, cx| {
                this.usb.update(cx, |usb, cx| usb.only(e.0, cx));
                this.open(Page::Usb, cx);
            }),
            cx.subscribe(&playlists, |this, _, _: &PickTracks, cx| {
                this.open(Page::Tracks, cx);
                this.tracks.update(cx, |t, cx| t.set_filter(Filter::Library, cx));
            }),
            cx.subscribe(&overview, |this, _, e: &OpenTrack, cx| this.open_track(e.0, cx)),
            cx.subscribe(&tracks, |this, _, e: &OpenTrack, cx| this.open_track(e.0, cx)),
            cx.subscribe(&player, |this, _, e: &OpenTrack, cx| this.open_track(e.0, cx)),
            cx.subscribe(&track, |this, _, e: &OpenTrack, cx| this.open_track(e.0, cx)),
            cx.subscribe(&overview, |this, _, _: &OpenSettings, cx| this.open(Page::Settings, cx)),
            cx.subscribe(&track, |this, _, _: &GoBack, cx| {
                if this.docked && matches!(this.page, Page::Tracks | Page::Review) {
                    this.docked = false;
                    cx.notify();
                } else {
                    let back = this.previous;
                    this.open(back, cx);
                }
            }),
            cx.subscribe(&track, |this, _, _: &Expand, cx| {
                this.docked = false;
                this.previous = this.page;
                this.page = Page::Track;
                this.track.update(cx, |t, cx| t.set_docked(false, cx));
                cx.notify();
            }),
        ];
        let mut scroller = |page: AnyView, docked: bool| cx.new(|_| Scroller { page, docked });
        let scrollers = Scrollers {
            overview: scroller(overview.into(), false),
            sources: scroller(sources.into(), false),
            usb: scroller(usb.clone().into(), false),
            settings: scroller(settings.clone().into(), false),
            track: scroller(track.clone().into(), false),
            docked_track: scroller(track.clone().into(), true),
        };
        Workspace {
            data,
            scrollers,
            settings,
            tracks,
            playlists,
            usb,
            track,
            player,
            updater,
            page: Page::Overview,
            previous: Page::Overview,
            docked: false,
            whats_new_checked: false,
            _subscriptions: subscriptions,
        }
    }

    /// Beside the list on the track pages (the list stays as it is), else a page of its own.
    fn open_track(&mut self, id: i64, cx: &mut Context<Self>) {
        if id < 0 {
            // a file of the library: it becomes a track, then has a page
            let db = self.data.read(cx).db().clone();
            cx.spawn(async move |this, cx| {
                let made = cx
                    .background_spawn(async move { unz_core::store::as_tracks(&db.connect()?, &[id]) })
                    .await;
                this.update(cx, |this, cx| match made {
                    Ok(ids) => {
                        if let Some(&id) = ids.first() {
                            this.data.update(cx, |d, cx| d.reload(cx));
                            this.open_track(id, cx);
                        }
                    }
                    Err(e) => log::warn!("opening a file of the library: {e:#}"),
                })
                .ok();
            })
            .detach();
            return;
        }
        self.track.update(cx, |t, cx| t.open(id, cx));
        let docked = matches!(self.page, Page::Tracks | Page::Review);
        self.track.update(cx, |t, cx| t.set_docked(docked, cx));
        if docked {
            self.docked = true;
        } else {
            if self.page != Page::Track {
                self.previous = self.page;
            }
            self.page = Page::Track;
        }
        cx.notify();
    }

    fn open(&mut self, page: Page, cx: &mut Context<Self>) {
        // "Review" is the track list filtered to the tracks waiting for a pick
        match page {
            Page::Review => self
                .tracks
                .update(cx, |t, cx| t.set_filter(Filter::Status(TrackStatus::NeedsReview), cx)),
            Page::Tracks if self.page == Page::Review => self.tracks.update(cx, |t, cx| t.set_filter(Filter::All, cx)),
            _ => {}
        }
        if page == Page::Settings && self.page != Page::Settings {
            // show the saved values, not what was typed and left last time
            self.settings.update(cx, |s, cx| s.mark_stale(cx));
        }
        self.page = page;
        self.tracks
            .update(cx, |t, cx| t.set_shown(matches!(page, Page::Tracks | Page::Review), cx));
        cx.notify();
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Copy the two numbers out: `snapshot` borrows `cx` for reading, and the
        // menu items below need `cx` for writing (cx.listener), which can't overlap.
        let snapshot = self.data.read(cx).snapshot();
        let (review, total) = (snapshot.count(TrackStatus::NeedsReview), snapshot.wanted().count());
        let item = |page: Page, icon: IconName, cx: &mut Context<Self>| {
            SidebarMenuItem::new(page.title())
                .icon(icon)
                .active(self.page == page)
                .on_click(cx.listener(move |this, _, _, cx| this.open(page, cx)))
        };
        let menu = SidebarMenu::new()
            .child(item(Page::Overview, IconName::LayoutDashboard, cx))
            .child(item(Page::Tracks, IconName::ListMusic, cx))
            .child(item(Page::Review, IconName::Inbox, cx).suffix(move |_, _| {
                // the number of tracks waiting, like an unread count
                div().text_xs().when(review > 0, |d| d.child(review.to_string()))
            }))
            .child(item(Page::Playlists, IconName::Disc3, cx))
            .child(item(Page::Sources, IconName::Rss, cx))
            .child(item(Page::Usb, IconName::Usb, cx))
            .child(item(Page::Settings, IconName::Settings, cx));
        Sidebar::new("sidebar")
            .collapsible(false)
            .header(
                SidebarHeader::new().child(
                    h_flex()
                        .gap_3()
                        .child(img(crate::assets::LOGO).size(px(40.)).flex_none())
                        .child(
                            div()
                                .font_weight(FontWeight::BOLD)
                                .text_color(cx.theme().primary)
                                .child("unz-unz"),
                        ),
                ),
            )
            .child(SidebarGroup::new("Library").child(menu))
            .footer(
                SidebarFooter::new().child(
                    div()
                        .text_xs()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("{total} tracks")),
                ),
            )
    }

    /// One line about the worker and slskd, when this app runs them; `true` = a problem.
    fn engine_status(&self, cx: &App) -> Option<(String, bool)> {
        let snapshot = self.data.read(cx).snapshot();
        let (worker, slskd) = (snapshot.worker.as_ref()?, snapshot.slskd.as_ref()?);
        if let Some(error) = worker.problems() {
            return Some((error, true));
        }
        if !slskd.warning.is_empty() {
            return Some((slskd.warning.clone(), true));
        }
        if !slskd.ready() {
            let progress = if slskd.progress > 0.0 && slskd.progress < 1.0 {
                format!(" {:.0}%", slskd.progress * 100.0)
            } else {
                String::new()
            };
            let failed = slskd.status == SlskdStatus::Error;
            return Some((format!("Soulseek: {}{progress}", slskd.message), failed));
        }
        let last = unz_core::activity::recent(1).into_iter().next().map(|e| e.message);
        Some((last.unwrap_or_else(|| "Soulseek connected".into()), false))
    }

    /// Whether files are being analysed and how far it is; a click pauses or starts it.
    fn analysis_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let data = self.data.read(cx);
        let a = data.activity().read(cx);
        if !data.runs_worker() || !a.automatic || a.progress.files == 0 {
            return None;
        }
        let far = format!("{} of {}", grouped(a.done()), grouped(a.progress.files));
        let done = a.progress.waiting == 0;
        let (label, tip) = if a.paused {
            (
                "Analysis paused".to_string(),
                format!("{far} files analysed. Click to go on."),
            )
        } else if done {
            (
                "All analysed".to_string(),
                "Click to pause: new files wait then.".to_string(),
            )
        } else {
            (
                format!("Analysing {far}"),
                "BPM, beat grid, key, energy and sounds of your files. Click to pause.".to_string(),
            )
        };
        let button = Button::new("analysis-toggle")
            .icon(if a.paused {
                IconName::CirclePause
            } else {
                IconName::AudioWaveform
            })
            .label(label)
            .rounded(ButtonRounded::Size(px(16.)))
            .tooltip(tip)
            .on_click(
                cx.listener(|this, _, _, cx| this.data.update(cx, |data, cx| data.toggle_pause(Pause::Analysis, cx))),
            );
        Some(match (a.paused, done) {
            (true, _) => button.outline(),
            (_, true) => button.ghost(),
            _ => button.info(),
        })
    }

    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.data.read(cx).snapshot().work_state();
        let (label, tip) = match state {
            WorkState::Running => ("Sync on", "Following your lists and downloading. Click to pause both."),
            WorkState::Paused => ("Sync off", "Paused: nothing is synced or downloaded. Click to start."),
            WorkState::PartlyPaused => (
                "Sync partly on",
                "Syncing or downloading is paused (Settings). Click to start both.",
            ),
        };
        let toggle = Button::new("work-toggle")
            .icon(if state == WorkState::Paused {
                IconName::CirclePause
            } else {
                IconName::RefreshCw
            })
            .label(label)
            .rounded(ButtonRounded::Size(px(16.)))
            .tooltip(tip)
            .on_click(cx.listener(|this, _, _, cx| this.data.update(cx, |data, cx| data.toggle_work(cx))));
        let toggle = match state {
            WorkState::Running => toggle.success(),
            WorkState::PartlyPaused => toggle.warning(),
            WorkState::Paused => toggle.outline(),
        };
        h_flex()
            .h(px(64.))
            .px_6()
            .gap_4()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(
                div()
                    .text_xl()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.page.title()),
            )
            .child(div().flex_1())
            .when_some(self.engine_status(cx), |row, (text, problem)| {
                let color = if problem {
                    cx.theme().yellow
                } else {
                    cx.theme().muted_foreground
                };
                row.child(div().max_w(px(420.)).truncate().text_xs().text_color(color).child(text))
            })
            .child(self.updater.clone())
            .children(self.analysis_button(cx))
            .child(toggle)
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.whats_new_checked && self.data.read(cx).loaded() {
            self.whats_new_checked = true;
            let data = self.data.clone();
            // after this frame: a dialog can't be opened while the window is being drawn
            cx.defer_in(window, move |_, window, cx| crate::whats_new::check(&data, window, cx));
        }
        let data = self.data.read(cx);
        let error = data.error().cloned();
        let notice = data.notice().cloned();
        // Each is drawn again only when it changes itself, not on every frame of the
        // player's waveform.
        let full = || StyleRefinement::default().size_full();
        let scrolling = |page: &Entity<Scroller>| page.clone().cached(full()).into_any_element();
        let track_list = matches!(self.page, Page::Tracks | Page::Review);
        let page: AnyElement = if !data.loaded() {
            div()
                .p_6()
                .text_color(cx.theme().muted_foreground)
                .child("Loading…")
                .into_any_element()
        } else {
            match self.page {
                Page::Overview => scrolling(&self.scrollers.overview),
                Page::Tracks | Page::Review => self.tracks.clone().cached(full()).into_any_element(),
                Page::Playlists => self.playlists.clone().cached(full()).into_any_element(),
                Page::Sources => scrolling(&self.scrollers.sources),
                Page::Usb => scrolling(&self.scrollers.usb),
                Page::Settings => scrolling(&self.scrollers.settings),
                Page::Track => scrolling(&self.scrollers.track),
            }
        };
        let body = div().flex_1().min_h_0();
        let body = if track_list && self.docked && data.loaded() {
            body.child(
                h_resizable("tracks-split")
                    .child(resizable_panel().child(div().size_full().p_6().pr_3().child(page)))
                    .child(
                        resizable_panel()
                            .size(px(560.))
                            .size_range(px(400.)..px(1100.))
                            .child(scrolling(&self.scrollers.docked_track)),
                    ),
            )
        } else if (track_list || self.page == Page::Playlists) && data.loaded() {
            body.p_6().child(page) // these scroll by themselves
        } else {
            body.child(page)
        };

        // the title bar (drag to move, double-click to maximize, window buttons), then the app
        let title_bar = TitleBar::new(); // the name is already at the top of the sidebar
        let main = h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .child(self.render_sidebar(cx))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(self.render_header(cx))
                    .when_some(error, |this, error| {
                        this.child(
                            h_flex()
                                .px_6()
                                .py_2()
                                .gap_3()
                                .bg(cx.theme().danger.opacity(0.15))
                                .text_color(cx.theme().danger)
                                .child(div().flex_1().child(crate::text::selectable("app-error", &error)))
                                .child(
                                    Button::new("dismiss-error")
                                        .icon(IconName::X)
                                        .ghost()
                                        .xsmall()
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.data.update(cx, |d, cx| d.dismiss_error(cx))
                                        })),
                                ),
                        )
                    })
                    .when_some(notice, |this, notice| {
                        this.child(
                            div()
                                .px_6()
                                .py_2()
                                .bg(cx.theme().green.opacity(0.12))
                                .text_color(cx.theme().green)
                                .child(notice),
                        )
                    })
                    .child(body)
                    .child(self.player.clone()),
            );
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .child(title_bar)
            .child(main)
    }
}
