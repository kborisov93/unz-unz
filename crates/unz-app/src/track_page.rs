//! One track: where it came from, the files found on Soulseek with their scores,
//! what was downloaded, and what you can do about it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;
use unz_core::actions::{self, CandidateRow, TrackDetail};
use unz_core::analysis::{self, cues::Cue, key::Key, waveform::Waveform};
use unz_core::models::TrackStatus;
use unz_core::quality;

use crate::data::{AppData, ago, duration, local_time, size, status_chip};
use crate::player::PlayerBar;
use crate::waveform_view::waveform;

/// Asks the workspace to go back to the page you came from.
pub struct GoBack;

pub struct TrackPage {
    data: Entity<AppData>,
    player: Entity<PlayerBar>,
    track_id: Option<i64>,
    detail: Option<Arc<TrackDetail>>,
    artist: Entity<InputState>,
    title: Entity<InputState>,
    mix: Entity<InputState>,
    query: Entity<InputState>,
    /// The track the edit fields were filled for (so a refresh doesn't undo your typing).
    filled_for: Option<i64>,
    show_misses: bool,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<GoBack> for TrackPage {}

impl TrackPage {
    pub fn new(data: Entity<AppData>, player: Entity<PlayerBar>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let artist = input("Artist", window, cx);
        let title = input("Title", window, cx);
        let mix = input("Mix (optional)", window, cx);
        let query = input("e.g. artist title remixer", window, cx);
        // the database changed (a download moved on...): read this track again
        let subscriptions = vec![cx.observe(&data, |this, _, cx| this.reload(cx))];
        TrackPage {
            data,
            player,
            track_id: None,
            detail: None,
            artist,
            title,
            mix,
            query,
            filled_for: None,
            show_misses: false,
            _subscriptions: subscriptions,
        }
    }

    pub fn open(&mut self, track_id: i64, cx: &mut Context<Self>) {
        if self.track_id != Some(track_id) {
            self.detail = None;
            self.show_misses = false;
        }
        self.track_id = Some(track_id);
        self.reload(cx);
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let Some(track_id) = self.track_id else { return };
        let db = self.data.read(cx).db().clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { actions::track_detail(&db.connect()?, track_id) })
                .await;
            this.update(cx, |page, cx| {
                if page.track_id == Some(track_id) {
                    match result {
                        Ok(detail) => page.detail = detail.map(Arc::new),
                        Err(e) => log::warn!("reading track {track_id}: {e:#}"),
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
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
fn panel(cx: &App) -> Div {
    v_flex()
        .p_4()
        .gap_2()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
}

/// A section title.
fn heading(text: impl Into<SharedString>) -> Div {
    div()
        .mt_4()
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .child(text.into())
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
        let header = h_flex()
            .px_3()
            .py_2()
            .gap_3()
            .text_xs()
            .text_color(theme.muted_foreground)
            .child(div().w(px(44.)).child("Score"))
            .child(div().flex_1().child("File"))
            .child(div().w(px(130.)).child("Format"))
            .child(div().w(px(70.)).child("Length"))
            .child(div().w(px(140.)).child("Peer"))
            .child(div().w(px(190.)).child("Why"))
            .child(div().w(px(96.)));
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
            let candidate_id = c.id;
            let button = Button::new(SharedString::from(format!("pick-{candidate_id}")))
                .label("Download")
                .small()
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
                .border_t_1()
                .border_color(theme.border)
                .child(
                    div()
                        .w(px(44.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(score_color)
                        .child(format!("{:.0}", c.score)),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(c.file_name().to_string()))
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .child(c.folder().to_string()),
                        ),
                )
                .child(
                    div()
                        .w(px(130.))
                        .text_sm()
                        .child(format!("{} · {}", c.quality(), size(Some(c.size)))),
                )
                .child(div().w(px(70.)).text_sm().child(match length_diff {
                    Some(d) => format!("{} ±{d:.0}s", duration(c.length_s)),
                    None => duration(c.length_s),
                }))
                .child(
                    v_flex()
                        .w(px(140.))
                        .child(div().text_sm().truncate().child(c.username.clone()))
                        .child(div().text_xs().text_color(theme.muted_foreground).child(format!(
                            "{} · {} KB/s",
                            if c.peer_free_slot {
                                "free slot".to_string()
                            } else {
                                format!("queue {}", c.peer_queue)
                            },
                            c.peer_speed / 1024
                        ))),
                )
                .child(
                    div()
                        .w(px(190.))
                        .text_xs()
                        .text_color(if kind == Kind::Failed {
                            theme.danger
                        } else {
                            theme.muted_foreground
                        })
                        .child(why),
                )
                .child(div().w(px(96.)).flex().justify_end().child(button))
        });
        v_flex()
            .rounded(theme.radius)
            .border_1()
            .border_color(theme.border)
            .bg(theme.secondary)
            .child(header)
            .children(lines)
    }
}

impl Render for TrackPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.fill_inputs(window, cx);
        let theme = cx.theme().clone();
        let back = Button::new("back")
            .icon(IconName::ArrowLeft)
            .label("Back")
            .ghost()
            .small()
            .on_click(cx.listener(|_, _, _, cx| cx.emit(GoBack)));
        let Some(detail) = self.detail.clone() else {
            return v_flex()
                .gap_4()
                .child(h_flex().child(back))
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
        if t.kind != "track" {
            facts.push(t.kind.clone());
        }
        if let Some(e) = &t.error {
            facts.push(e.clone());
        }
        if t.next_attempt_at.is_some() && matches!(t.status, TrackStatus::NotFound | TrackStatus::Failed) {
            facts.push(format!("next search {}", ago(t.next_attempt_at)));
        }
        let actions_row = h_flex()
            .gap_2()
            .flex_wrap()
            .when(t.local_path.is_some(), |row| {
                row.child(
                    Button::new("play")
                        .icon(IconName::Play)
                        .label(if playing { "Play again" } else { "Play" })
                        .primary()
                        .on_click(cx.listener(|this, _, window, cx| this.play(window, cx))),
                )
                .child(
                    Button::new("reveal")
                        .icon(IconName::FolderOpen)
                        .label("Show in folder")
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(path) = this.detail.as_ref().and_then(|d| d.track.local_path.clone()) {
                                cx.reveal_path(std::path::Path::new(&path));
                            }
                        })),
                )
            })
            .when(t.status == TrackStatus::InLibrary, |row| {
                row.child(
                    Button::new("anyway")
                        .icon(IconName::Download)
                        .label("Download anyway")
                        .tooltip("Search and download it even though you have a copy")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.data
                                .update(cx, |d, cx| d.change(cx, move |c| actions::download_anyway(c, id)));
                        })),
                )
            })
            .child(
                Button::new("again")
                    .icon(IconName::RefreshCw)
                    .label("Search again")
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.data
                            .update(cx, |d, cx| d.change(cx, move |c| actions::search_again(c, id, None)));
                    })),
            )
            .when(t.status != TrackStatus::Ignored, |row| {
                row.child(
                    Button::new("ignore")
                        .icon(IconName::Ban)
                        .label("Ignore")
                        .ghost()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.data
                                .update(cx, |d, cx| d.change(cx, move |c| actions::ignore(c, id)));
                        })),
                )
            });

        let sources = detail.items.iter().enumerate().map(|(i, item)| {
            let url = item.url.clone();
            h_flex()
                .gap_2()
                .text_sm()
                .child(div().text_color(theme.muted_foreground).child(format!(
                    "from {}{}:",
                    item.source_name,
                    item.position.map(|p| format!(" #{}", p + 1)).unwrap_or_default()
                )))
                .child(div().truncate().child(item.raw_title.clone()))
                .when(item.removed, |row| {
                    row.child(
                        div()
                            .text_xs()
                            .text_color(theme.yellow)
                            .child("(removed from the list)"),
                    )
                })
                .when_some(url, |row, url| {
                    row.child(
                        Button::new(SharedString::from(format!("site-{i}")))
                            .icon(IconName::ExternalLink)
                            .label(format!("Open on {}", site_name(item.source_kind)))
                            .ghost()
                            .xsmall()
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                    )
                })
        });

        let top = v_flex().gap_2().child(h_flex().child(back)).child(
            h_flex()
                .gap_4()
                .items_start()
                .when_some(t.artwork_url.clone(), |row, url| {
                    row.child(img(url).size(px(96.)).rounded(theme.radius).flex_none())
                })
                .child(
                    v_flex()
                        .gap_2()
                        .flex_1()
                        .min_w_0()
                        .child(div().text_2xl().font_weight(FontWeight::SEMIBOLD).child(format!(
                            "{} – {}",
                            t.artist,
                            t.full_title()
                        )))
                        .child(
                            h_flex().gap_2().child(status_chip(t.status, cx)).child(
                                div()
                                    .text_sm()
                                    .text_color(theme.muted_foreground)
                                    .child(facts.join(" · ")),
                            ),
                        )
                        .when_some(t.local_path.clone(), |col, path| {
                            col.child(div().text_sm().text_color(theme.green).child(path))
                        })
                        .children(sources)
                        .child(actions_row),
                ),
        );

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
            let picture = picture.exists().then_some(picture);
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
                            .child(div().flex_1().child(Input::new(&self.artist)))
                            .child(div().flex_1().child(Input::new(&self.title)))
                            .child(div().w(px(160.)).child(Input::new(&self.mix)))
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
            panel(cx).children(detail.downloads.iter().map(|d| {
                h_flex()
                    .gap_3()
                    .text_sm()
                    .child(
                        div()
                            .w(px(80.))
                            .text_color(theme.muted_foreground)
                            .child(ago(d.started_at)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(format!("{}  ({})", d.file_name, d.username)),
                    )
                    .child(div().w(px(180.)).child(format!(
                        "{}{}",
                        d.state,
                        d.slskd_state.as_ref().map(|s| format!(" · {s}")).unwrap_or_default()
                    )))
                    .child(div().w(px(50.)).child(format!("{:.0}%", d.progress)))
                    .child(
                        div()
                            .w(px(260.))
                            .text_xs()
                            .text_color(theme.danger)
                            .child(d.error.clone().unwrap_or_default()),
                    )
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
                                .text_sm()
                                .text_color(theme.muted_foreground)
                                .child("Not analyzed yet. The worker analyzes library files in the background."),
                        )
                        .child(analyze),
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
            let cues: Vec<Cue> = a
                .cues
                .as_deref()
                .and_then(|c| serde_json::from_str(c).ok())
                .unwrap_or_default();
            let wave = a.waveform.as_deref().and_then(Waveform::from_bytes).unwrap_or_default();
            let duration = a.duration_s.unwrap_or_default();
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
                        .child(div().flex_1().text_sm().child(facts.join(" · ")))
                        .child(analyze),
                )
                .child(waveform(&wave, &cues, duration, 90.0, cx))
                .children(cue_rows)
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.muted_foreground)
                        .child("Cue points are placed automatically at phrase changes; check them by ear."),
                )
        });

        v_flex()
            .gap_3()
            .pb_6()
            .child(top)
            .when_some(analysis, |col, a| col.child(heading("Analysis")).child(a))
            .when_some(file, |col, file| col.child(heading("File")).child(file))
            .children(site_info)
            .child(edit)
            .child(heading(format!("Candidates ({})", detail.good.len())))
            .child(good)
            .when(!detail.failed.is_empty(), |col| {
                col.child(heading(format!("Failed ({})", detail.failed.len())))
                    .child(self.candidate_table(&detail.failed, Kind::Failed, cx))
            })
            .children(misses)
            .when_some(downloads, |col, downloads| {
                col.child(heading("Downloads")).child(downloads)
            })
            .into_any_element()
    }
}

fn site_name(kind: unz_core::models::SourceKind) -> &'static str {
    match kind {
        unz_core::models::SourceKind::Youtube => "YouTube",
        unz_core::models::SourceKind::Soundcloud => "SoundCloud",
        unz_core::models::SourceKind::BandcampWishlist => "Bandcamp",
    }
}

/// "3:07" from seconds.
fn duration_text(secs: f64) -> String {
    format!("{}:{:02}", (secs / 60.0) as u64, secs as u64 % 60)
}
