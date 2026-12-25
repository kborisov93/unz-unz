//! The start page: what the worker is doing now, what needs you, what arrived,
//! and how many tracks are where.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use unz_core::models::TrackStatus;
use unz_core::slskd_manager::Status as SlskdStatus;

use crate::data::{AppData, Pause, ago, local_time, status_colors};
use crate::player::OpenTrack;

/// Asks the workspace to show the settings (to set up the Soulseek account).
pub struct OpenSettings;

/// The statuses worth a card, with a short explanation.
const CARDS: &[(TrackStatus, &str)] = &[
    (TrackStatus::Imported, "downloaded and filed"),
    (TrackStatus::InLibrary, "you already had them"),
    (TrackStatus::NeedsReview, "pick a file"),
    (TrackStatus::NotFound, "will search again later"),
    (TrackStatus::Downloading, "in progress"),
    (TrackStatus::Failed, "downloads that failed"),
    (TrackStatus::Ignored, "skipped on purpose"),
];

/// How many lines the short lists show.
const LIST: usize = 8;

pub struct OverviewPage {
    data: Entity<AppData>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<OpenTrack> for OverviewPage {}
impl EventEmitter<OpenSettings> for OverviewPage {}

impl OverviewPage {
    pub fn new(data: Entity<AppData>, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            cx.observe(&data, |_, _, cx| cx.notify()),
            cx.observe(&data.read(cx).activity(), |_, _, cx| cx.notify()),
        ];
        OverviewPage {
            data,
            _subscriptions: subscriptions,
        }
    }
}

fn panel(title: impl Into<SharedString>, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w(px(340.))
        .p_4()
        .gap_2()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .child(div().font_weight(FontWeight::SEMIBOLD).child(title.into()))
}

fn muted(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

impl OverviewPage {
    /// A clickable track title that opens the track.
    fn track_link(&self, key: &str, id: i64, text: String, cx: &mut Context<Self>) -> Stateful<Div> {
        div()
            .id(SharedString::from(format!("{key}-{id}")))
            .flex_1()
            .min_w_0()
            .truncate()
            .text_sm()
            .cursor_pointer()
            .hover(|s| s.underline())
            .child(text)
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenTrack(id))))
    }
}

/// How many of the files asked for are listed by name.
const ASKED: usize = 5;

impl OverviewPage {
    /// What the analysis is doing, how far it is, and what's next.
    fn analysis_panel(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let data = self.data.read(cx);
        let activity = data.activity().read(cx).clone();
        let runs_worker = data.runs_worker();
        // a file's name as the list knows it, else the file's own
        let name = |path: &str| -> (Option<i64>, String) {
            let row = data
                .snapshot()
                .tracks
                .iter()
                .find(|r| r.track.local_path.as_deref() == Some(path));
            match row {
                Some(r) => (
                    Some(r.track.id),
                    format!("{} – {}", r.track.artist, r.track.full_title()),
                ),
                None => {
                    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
                    (None, file.to_string())
                }
            }
        };
        let now: Vec<_> = activity.analysing.iter().map(|p| name(p)).collect();
        let asked: Vec<_> = activity
            .progress
            .asked
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|p| !activity.analysing.contains(p))
            .collect();
        let more = asked.len().saturating_sub(ASKED);
        let asked: Vec<_> = asked.iter().take(ASKED).map(|p| name(p)).collect();
        let (done, files, failed) = (activity.done(), activity.progress.files, activity.progress.failed);
        let share = if files > 0 { done as f32 / files as f32 } else { 0.0 };

        let mut facts = vec![format!("{} of {} files analysed", grouped(done), grouped(files))];
        if failed > 0 {
            facts.push(format!("{} can't be read", grouped(failed)));
        }
        if let Some(m) = activity.minutes_left {
            facts.push(match m {
                0..=90 => format!("about {m} min left"),
                _ => format!("about {} h left", (m + 30) / 60),
            });
        }
        let state = if !runs_worker {
            "The worker is off, so nothing is analysed."
        } else if !activity.automatic {
            "The analysis is off (Settings). Tracks you pick with \"Analyse next\" are still analysed."
        } else if activity.paused && !now.is_empty() {
            "Paused; finishing these."
        } else if activity.paused {
            "Paused. Tracks you pick with \"Analyse next\" are still analysed."
        } else if activity.progress.waiting == 0 {
            "All done. New files are analysed as they arrive."
        } else {
            "Running: the tracks of your lists first, then the rest of your library."
        };
        let line =
            |this: &Self, key: &str, i: usize, (id, text): (Option<i64>, String), cx: &mut Context<Self>| match id {
                Some(id) => this.track_link(&format!("{key}-{i}"), id, text, cx).into_any_element(),
                None => div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(text)
                    .into_any_element(),
            };
        let label =
            |text: &'static str, color: Hsla| div().w(px(90.)).flex_none().text_xs().text_color(color).child(text);
        let now: Vec<_> = now
            .into_iter()
            .enumerate()
            .map(|(i, n)| {
                h_flex()
                    .gap_2()
                    .child(label("analysing", theme.blue))
                    .child(line(self, "analysing", i, n, cx))
            })
            .collect();
        let any_asked = !asked.is_empty();
        let asked: Vec<_> = asked
            .into_iter()
            .enumerate()
            .map(|(i, n)| {
                h_flex()
                    .gap_2()
                    .child(label("next", theme.yellow))
                    .child(line(self, "asked", i, n, cx))
            })
            .collect();
        panel("Analysis", cx)
            .child(muted(state, cx))
            .child(
                div().w_full().h(px(8.)).rounded_full().bg(theme.muted).child(
                    div()
                        .h_full()
                        .rounded_full()
                        .bg(if activity.paused {
                            theme.muted_foreground
                        } else {
                            theme.green
                        })
                        .w(relative(share.clamp(0.0, 1.0))),
                ),
            )
            .child(muted(facts.join(" · "), cx))
            .children(now)
            .children(asked)
            .when(more > 0, |p| p.child(muted(format!("and {more} more asked for"), cx)))
            .child(
                h_flex()
                    .gap_2()
                    .when(activity.automatic, |row| {
                        row.child(
                            Button::new("pause-analysis")
                                .icon(if activity.paused {
                                    IconName::Play
                                } else {
                                    IconName::Pause
                                })
                                .label(if activity.paused {
                                    "Start analysing"
                                } else {
                                    "Pause analysing"
                                })
                                .small()
                                .when(activity.paused, |b| b.primary())
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.data.update(cx, |d, cx| d.toggle_pause(Pause::Analysis, cx))
                                })),
                        )
                    })
                    .when(any_asked, |row| {
                        row.child(
                            Button::new("forget-asked")
                                .label("Clear what's next")
                                .small()
                                .ghost()
                                .tooltip("They wait their turn like the others")
                                .on_click(
                                    cx.listener(|this, _, _, cx| this.data.update(cx, |d, cx| d.forget_asked(cx))),
                                ),
                        )
                    }),
            )
    }
}

/// 3193 -> "3,193".
pub fn grouped(n: i64) -> String {
    let digits = n.abs().to_string();
    let mut out = String::new();
    for (i, d) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(d);
    }
    if n < 0 { format!("-{out}") } else { out }
}

impl Render for OverviewPage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshot = self.data.read(cx).snapshot().clone();
        let runs_worker = self.data.read(cx).runs_worker();
        let theme = cx.theme().clone();
        let total = snapshot.wanted().count();
        let have = snapshot.count(TrackStatus::Imported) + snapshot.count(TrackStatus::InLibrary);

        // ---- slskd needs the account, or has a problem
        let banner = snapshot.slskd.as_ref().and_then(|m| match m.status {
            SlskdStatus::NeedsSetup => Some((
                "Set up your Soulseek account to start downloading.".to_string(),
                theme.primary,
                true,
            )),
            SlskdStatus::Error => Some((format!("Soulseek client: {}", m.message), theme.danger, false)),
            _ if !m.warning.is_empty() => Some((m.warning.clone(), theme.yellow, true)),
            _ => None,
        });
        let banner = banner.map(|(text, color, settings)| {
            h_flex()
                .gap_3()
                .p_3()
                .rounded(theme.radius)
                .bg(color.opacity(0.12))
                .border_1()
                .border_color(color.opacity(0.5))
                .child(div().flex_1().child(text))
                .when(settings, |row| {
                    row.child(
                        Button::new("open-settings")
                            .icon(IconName::Settings)
                            .label("Settings")
                            .small()
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(OpenSettings))),
                    )
                })
        });

        // ---- the worker
        let worker = snapshot.worker.as_ref().map(|w| {
            let slskd = snapshot.slskd.as_ref().map(|m| m.message.clone()).unwrap_or_default();
            let pause_button =
                |id: &'static str, paused: bool, what: &'static str, which: Pause, cx: &mut Context<Self>| {
                    Button::new(id)
                        .label(if paused {
                            format!("Resume {what}")
                        } else {
                            format!("Pause {what}")
                        })
                        .small()
                        .when(paused, |b| b.primary())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.data.update(cx, |d, cx| d.toggle_pause(which, cx))),
                        )
                };
            panel("Worker", cx)
                .child(muted(
                    format!(
                        "Soulseek: {slskd} · last step {} · last sync {} · library scanned {}{} · {} files analysed \
                         at once{}{}",
                        ago(w.last_tick),
                        ago(w.last_sync),
                        ago(w.last_scan),
                        w.library_files.map(|n| format!(" ({n} files)")).unwrap_or_default(),
                        w.analysis_threads,
                        match w.shared {
                            Some(s) if s.files == 0 => " · sharing no files yet".to_owned(),
                            Some(s) => format!(" · sharing {} files", s.files),
                            None => String::new(),
                        },
                        match w.searches_today {
                            Some((n, cap)) if n >= cap => format!(
                                " · {n} searches in the last 24 hours: the daily limit, so searching waits \
                                 (search.daily_cap)"
                            ),
                            Some((n, cap)) => format!(" · {n} of {cap} searches in the last 24 hours"),
                            None => String::new(),
                        }
                    ),
                    cx,
                ))
                .when_some(w.problems(), |p, e| {
                    p.child(
                        div()
                            .text_sm()
                            .text_color(theme.danger)
                            .child(crate::text::selectable("worker-error", &e)),
                    )
                })
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("sync-now")
                                .icon(IconName::RefreshCw)
                                .label("Sync now")
                                .small()
                                .on_click(cx.listener(|this, _, _, cx| this.data.update(cx, |d, cx| d.sync_now(cx)))),
                        )
                        .child(pause_button(
                            "pause-sync",
                            snapshot.sync_paused,
                            "syncing",
                            Pause::Sync,
                            cx,
                        ))
                        .child(pause_button(
                            "pause-downloads",
                            snapshot.downloads_paused,
                            "downloading",
                            Pause::Downloads,
                            cx,
                        )),
                )
        });
        let not_running = (!runs_worker).then(|| {
            panel("Worker", cx).child(muted(
                "The worker is off (UNZ_RUST_WORKER=0): nothing is synced, searched or downloaded.",
                cx,
            ))
        });

        // ---- happening now
        let now = &snapshot.now;
        let searching: Vec<_> = now
            .searching
            .iter()
            .map(|(id, label)| {
                h_flex()
                    .gap_2()
                    .child(div().w(px(90.)).text_xs().text_color(theme.blue).child("searching"))
                    .child(self.track_link("search", *id, label.clone(), cx))
            })
            .collect();
        let downloads: Vec<_> = now
            .downloads
            .iter()
            .map(|d| {
                h_flex()
                    .gap_2()
                    .child(
                        div().w(px(90.)).h(px(6.)).rounded_full().bg(theme.muted).child(
                            div()
                                .h_full()
                                .rounded_full()
                                .bg(theme.blue)
                                .w(relative((d.progress / 100.0) as f32)),
                        ),
                    )
                    .child(self.track_link("dl", d.track_id, d.label.clone(), cx))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                        "{} · {} · {:.0}%{}",
                        d.ext,
                        d.username,
                        d.progress,
                        d.slskd_state.as_ref().map(|s| format!(" · {s}")).unwrap_or_default()
                    )))
            })
            .collect();
        let idle = searching.is_empty() && downloads.is_empty();
        let now_panel = panel("Now", cx)
            .when(idle, |p| p.child(muted("Nothing being searched or downloaded.", cx)))
            .children(searching)
            .children(downloads);

        // ---- activity
        let entries = unz_core::activity::recent(12);
        let activity = panel("Activity", cx)
            .when(entries.is_empty(), |p| {
                p.child(muted("Nothing yet since the app started.", cx))
            })
            .when(!entries.is_empty(), |p| {
                p.child(
                    h_flex().child(
                        Button::new("copy-activity")
                            .icon(IconName::Copy)
                            .label("Copy")
                            .tooltip("Copy the recent activity, to paste into a message")
                            .ghost()
                            .xsmall()
                            .on_click(|_, _, cx| {
                                let text = unz_core::activity::recent(usize::MAX)
                                    .iter()
                                    .rev() // oldest first, as a log reads
                                    .map(|e| format!("{} {}", local_time(Some(e.at), "%Y-%m-%d %H:%M:%S"), e.message))
                                    .collect::<Vec<_>>()
                                    .join("\n");
                                cx.write_to_clipboard(ClipboardItem::new_string(text));
                            }),
                    ),
                )
            })
            .children(entries.into_iter().enumerate().map(|(i, e)| {
                h_flex()
                    .gap_2()
                    .items_start()
                    .text_sm()
                    .child(
                        div()
                            .w(px(64.))
                            .flex_none()
                            .text_color(theme.muted_foreground)
                            .child(local_time(Some(e.at), "%H:%M:%S")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .when(e.problem, |d| d.text_color(theme.danger))
                            .child(crate::text::selectable(("activity", i), &e.message)),
                    )
            }));

        // ---- needs you, and what arrived
        let review: Vec<(i64, String)> = snapshot
            .tracks
            .iter()
            .filter(|r| r.track.status == TrackStatus::NeedsReview)
            .take(LIST)
            .map(|r| (r.track.id, format!("{} – {}", r.track.artist, r.track.full_title())))
            .collect();
        let mut imported: Vec<_> = snapshot
            .tracks
            .iter()
            .filter(|r| r.track.status == TrackStatus::Imported && r.track.imported_at.is_some())
            .collect();
        imported.sort_by_key(|r| std::cmp::Reverse(r.track.imported_at));
        let imported: Vec<(i64, String, String)> = imported
            .into_iter()
            .take(LIST)
            .map(|r| {
                let t = &r.track;
                (t.id, format!("{} – {}", t.artist, t.full_title()), ago(t.imported_at))
            })
            .collect();
        let review_count = snapshot.count(TrackStatus::NeedsReview);
        let review_panel = panel(format!("Needs review ({review_count})"), cx)
            .when(review.is_empty(), |p| p.child(muted("Nothing waiting for you.", cx)))
            .children(
                review
                    .into_iter()
                    .map(|(id, text)| self.track_link("review", id, text, cx)),
            );
        let imported_panel = panel("Recently imported", cx)
            .when(imported.is_empty(), |p| p.child(muted("Nothing yet.", cx)))
            .children(imported.into_iter().map(|(id, text, when)| {
                h_flex()
                    .gap_2()
                    .child(self.track_link("imported", id, text, cx))
                    .child(div().text_xs().text_color(theme.muted_foreground).child(when))
            }));

        // ---- counts
        let cards = CARDS.iter().map(|&(status, hint)| {
            let (_, fg) = status_colors(status, &theme);
            v_flex()
                .w(px(160.))
                .p_3()
                .gap_1()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .child(
                    div()
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(fg)
                        .child(snapshot.count(status).to_string()),
                )
                .child(div().text_sm().child(status.label()))
                .child(div().text_xs().text_color(theme.muted_foreground).child(hint))
        });
        // files whose spectrum gave them away (kept because "Delete fakes" is off, or found in the library)
        let fakes = snapshot
            .wanted()
            .filter(|r| r.file.quality.as_deref() == Some("fake"))
            .count();
        let fake_card = (fakes > 0).then(|| {
            v_flex()
                .w(px(160.))
                .p_3()
                .gap_1()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.secondary)
                .child(
                    div()
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.red)
                        .child(fakes.to_string()),
                )
                .child(div().text_sm().child("Fake files"))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("worse than they claim; see Tracks"),
                )
        });

        let sources = snapshot.sources.iter().map(|s| {
            let share = if s.tracks > 0 {
                s.have as f32 / s.tracks as f32
            } else {
                0.
            };
            h_flex()
                .gap_3()
                .py_1()
                .child(div().w(px(280.)).truncate().child(s.source.display_name().to_string()))
                .child(
                    div()
                        .w(px(240.))
                        .h(px(8.))
                        .rounded_full()
                        .bg(theme.muted)
                        .child(div().h_full().rounded_full().bg(theme.green).w(relative(share))),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .child(format!("{} of {}", s.have, s.tracks)),
                )
        });

        v_flex()
            .gap_4()
            .pb_6()
            .children(banner)
            .child(
                div()
                    .text_lg()
                    .child(format!("{have} of {total} tracks are in your library.")),
            )
            .child(
                h_flex()
                    .gap_4()
                    .items_start()
                    .flex_wrap()
                    .children(worker)
                    .children(not_running)
                    .child(self.analysis_panel(cx))
                    .child(now_panel),
            )
            .child(
                h_flex()
                    .gap_4()
                    .items_start()
                    .flex_wrap()
                    .child(review_panel)
                    .child(imported_panel),
            )
            .child(activity)
            .child(h_flex().gap_3().flex_wrap().children(cards).children(fake_card))
            .child(
                v_flex()
                    .gap_1()
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Sources"))
                    .children(sources),
            )
    }
}
