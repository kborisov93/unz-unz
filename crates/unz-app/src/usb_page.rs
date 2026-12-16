//! USB: put the library on a stick for Pioneer players, or write a rekordbox.xml.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use unz_core::config;
use unz_core::rekordbox::{self, usb};

use crate::data::AppData;
use crate::settings_page::{hint, panel};

/// What a running export last said.
#[derive(Default)]
struct Progress {
    fraction: f32,
    text: String,
}

enum Outcome {
    Exported(usb::Report),
    /// The stick has Rekordbox's own library: ask before moving it aside.
    Foreign(String),
    Checked(usb::CheckReport),
    Failed(String),
}

pub struct UsbPage {
    data: Entity<AppData>,
    target: Entity<InputState>,
    drives: Vec<usb::Drive>,
    /// Sources to export; empty = everything downloaded.
    sources: Vec<i64>,
    device_library: bool,
    one_library: bool,
    /// Settings read into the fields once the data has loaded.
    filled: bool,
    running: Option<Arc<Mutex<Progress>>>,
    outcome: Option<Outcome>,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl UsbPage {
    pub fn new(data: Entity<AppData>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let target = cx.new(|cx| InputState::new(window, cx).placeholder("The stick, e.g. /media/you/STICK or E:\\"));
        let subscriptions = vec![cx.observe(&data, |_, _, cx| cx.notify())];
        UsbPage {
            data,
            target,
            drives: usb::drives(),
            sources: Vec::new(),
            device_library: true,
            one_library: true,
            filled: false,
            running: None,
            outcome: None,
            _tasks: Vec::new(),
            _subscriptions: subscriptions,
        }
    }

    fn fill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let data = self.data.read(cx);
        if !data.loaded() {
            return;
        }
        let settings = data.settings().usb.clone();
        self.sources = settings.sources;
        self.device_library = settings.device_library;
        self.one_library = settings.one_library;
        let target = settings.target.map(|t| t.display().to_string()).unwrap_or_default();
        self.target.update(cx, |s, cx| s.set_value(target, window, cx));
        self.filled = true;
    }

    fn target_path(&self, cx: &App) -> Option<PathBuf> {
        let text = self.target.read(cx).value().trim().to_string();
        (!text.is_empty()).then(|| PathBuf::from(text))
    }

    /// Keeps the choices for next time.
    fn remember(&mut self, cx: &mut Context<Self>) {
        let (target, sources) = (self.target_path(cx), self.sources.clone());
        let (old, new) = (self.device_library, self.one_library);
        self.data.update(cx, |d, cx| {
            d.change(cx, move |conn| {
                config::save(conn, "usb.target", serde_json::json!(target))?;
                config::save(conn, "usb.sources", serde_json::json!(sources))?;
                config::save(conn, "usb.device_library", old.into())?;
                config::save(conn, "usb.one_library", new.into())?;
                Ok(())
            })
        });
    }

    /// Runs `job` in the background, redrawing while it reports progress.
    fn start(
        &mut self,
        cx: &mut Context<Self>,
        job: impl FnOnce(&mut dyn FnMut(f32, &str)) -> Outcome + Send + 'static,
    ) {
        let progress = Arc::new(Mutex::new(Progress::default()));
        self.running = Some(progress.clone());
        self.outcome = None;
        let shared = progress.clone();
        let work = cx.background_spawn(async move {
            job(&mut |fraction, text| {
                let mut p = shared.lock().unwrap();
                p.fraction = fraction;
                p.text = text.to_string();
            })
        });
        let finish = cx.spawn(async move |this, cx| {
            let outcome = work.await;
            this.update(cx, |page, cx| {
                page.running = None;
                page.outcome = Some(outcome);
                page.drives = usb::drives(); // free space changed
                cx.notify();
            })
            .ok();
        });
        let redraw = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(200)).await;
                let running = this.update(cx, |page, cx| {
                    cx.notify();
                    page.running.is_some()
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        });
        self._tasks = vec![finish, redraw];
    }

    fn export(&mut self, replace: bool, cx: &mut Context<Self>) {
        let Some(root) = self.target_path(cx) else {
            self.outcome = Some(Outcome::Failed("Choose the stick first.".into()));
            cx.notify();
            return;
        };
        if !self.device_library && !self.one_library {
            self.outcome = Some(Outcome::Failed("Choose at least one library format.".into()));
            cx.notify();
            return;
        }
        self.remember(cx);
        let data = self.data.read(cx);
        let (db, settings) = (data.db().clone(), data.settings().clone());
        let sources = self.sources.clone();
        let options = usb::UsbOptions {
            device_library: self.device_library,
            one_library: self.one_library,
            replace_foreign: replace,
        };
        self.start(cx, move |progress| {
            progress(0.0, "Reading the library");
            let result = db
                .connect()
                .and_then(|conn| rekordbox::collect(&conn, &settings, &sources))
                .and_then(|export| usb::export(&root, &export, &options, progress));
            match result {
                Ok(report) => {
                    log::info!(
                        "USB export to {}: {} tracks, {} copied",
                        root.display(),
                        report.tracks,
                        report.copied
                    );
                    Outcome::Exported(report)
                }
                Err(e) if e.downcast_ref::<usb::ForeignLibrary>().is_some() => Outcome::Foreign(e.to_string()),
                Err(e) => {
                    log::warn!("USB export: {e:#}");
                    Outcome::Failed(format!("{e:#}"))
                }
            }
        });
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.target_path(cx) else {
            return;
        };
        self.start(cx, move |progress| {
            progress(0.5, "Reading the stick");
            match usb::check(&root) {
                Ok(report) => Outcome::Checked(report),
                Err(e) => Outcome::Failed(format!("{e:#}")),
            }
        });
    }

    fn write_xml(&mut self, cx: &mut Context<Self>) {
        let sources = self.sources.clone();
        self.data.update(cx, |d, cx| {
            d.run(cx, move |db, settings| {
                let export = rekordbox::collect(&db.connect()?, settings, &sources)?;
                // not in the library folder: that one is shared on Soulseek
                let path = settings.data_dir().join("rekordbox.xml");
                rekordbox::xml::write(&export, &path)?;
                Ok(Some(format!(
                    "Wrote {} ({} tracks, {} playlists).",
                    path.display(),
                    export.tracks.len(),
                    export.playlists.len()
                )))
            })
        });
    }

    fn outcome_view(&self, cx: &mut Context<Self>) -> Option<Div> {
        let theme = cx.theme().clone();
        let line = |text: String| div().text_sm().child(text);
        let view = match self.outcome.as_ref()? {
            Outcome::Exported(r) => {
                let mut col = v_flex().gap_1().child(line(format!(
                    "Done: {} tracks in {} playlists. {} copied ({:.0} MB), {} already there, {} removed.",
                    r.tracks,
                    r.playlists,
                    r.copied,
                    r.bytes_copied as f64 / 1e6,
                    r.kept,
                    r.removed
                )));
                if let Some(backup) = &r.backup {
                    col = col.child(line(format!(
                        "The stick's Rekordbox library was moved to {}.",
                        backup.display()
                    )));
                }
                for w in &r.warnings {
                    col = col.child(div().text_sm().text_color(theme.yellow).child(w.clone()));
                }
                col.child(hint("Eject the stick safely before pulling it out.", cx))
            }
            Outcome::Foreign(text) => v_flex()
                .gap_2()
                .child(div().text_sm().text_color(theme.yellow).child(text.clone()))
                .child(
                    h_flex().child(
                        Button::new("usb-replace")
                            .label("Move it aside and export")
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| this.export(true, cx))),
                    ),
                ),
            Outcome::Checked(r) => {
                let mut col = v_flex().gap_1();
                if let Some((tracks, playlists)) = r.device_library {
                    col = col.child(line(format!(
                        "Device Library (export.pdb): {tracks} tracks, {playlists} playlists"
                    )));
                }
                if let Some((tracks, playlists, cues)) = r.one_library {
                    col = col.child(line(format!(
                        "OneLibrary (exportLibrary.db): {tracks} tracks, {playlists} playlists, {cues} cues"
                    )));
                }
                col = col.child(hint(
                    if r.ours {
                        "Written by unz-unz."
                    } else {
                        "Written by Rekordbox (or another program)."
                    },
                    cx,
                ));
                if r.problems.is_empty() {
                    col.child(
                        div()
                            .text_sm()
                            .text_color(theme.green)
                            .child("Every track's files are there."),
                    )
                } else {
                    for p in r.problems.iter().take(20) {
                        col = col.child(div().text_sm().text_color(theme.red).child(p.clone()));
                    }
                    col
                }
            }
            Outcome::Failed(text) => div().text_sm().text_color(theme.red).child(text.clone()),
        };
        Some(view)
    }
}

impl Render for UsbPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.filled {
            self.fill(window, cx);
        }
        let theme = cx.theme().clone();
        let snapshot = self.data.read(cx).snapshot().clone();
        let busy = self.running.is_some();

        // ---- where
        let drive_buttons = self.drives.iter().enumerate().map(|(i, d)| {
            let path = d.path.display().to_string();
            let label = format!(
                "{}  ·  {:.1} GB free{}",
                path,
                d.free as f64 / 1e9,
                if d.has_library { "  ·  has a library" } else { "" }
            );
            Button::new(SharedString::from(format!("drive-{i}")))
                .icon(IconName::Usb)
                .label(label)
                .small()
                .on_click(cx.listener(move |this, _, window, cx| {
                    let path = path.clone();
                    this.target.update(cx, |s, cx| s.set_value(path, window, cx));
                }))
        });
        let stick = panel("Stick", cx)
            .child(hint(
                "The USB stick or SD card to write to (its top folder). FAT32 or exFAT, as the players need.",
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.target)))
                    .child(crate::folder::choose_button(
                        "choose-stick",
                        cx,
                        |this: &mut Self, path, window, cx| {
                            this.target
                                .update(cx, |s, cx| s.set_value(crate::folder::text(&path), window, cx));
                            cx.notify();
                        },
                    ))
                    .child(
                        Button::new("drives-refresh")
                            .icon(IconName::RefreshCw)
                            .tooltip("Look for drives again")
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drives = usb::drives();
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .children(drive_buttons)
                    .when(self.drives.is_empty(), |row| {
                        row.child(hint("No USB drives found.", cx))
                    }),
            );

        // ---- what
        let everything = self.sources.is_empty();
        let mut what = panel("What goes on it", cx)
            .child(hint(
                "Each source becomes a playlist on the stick. Tracks you already had (not downloaded) go too \
                 when you choose everything.",
                cx,
            ))
            .child(
                Checkbox::new("usb-everything")
                    .label("Everything in the library")
                    .checked(everything)
                    .on_click(cx.listener(|this, value: &bool, _, cx| {
                        if *value {
                            this.sources.clear();
                        } else {
                            let first = this.data.read(cx).snapshot().sources.first().map(|s| s.source.id);
                            this.sources = first.into_iter().collect();
                        }
                        cx.notify();
                    })),
            );
        for row in &snapshot.sources {
            let id = row.source.id;
            let name = row.source.name.clone().unwrap_or_else(|| row.source.url.clone());
            what = what.child(
                Checkbox::new(SharedString::from(format!("usb-source-{id}")))
                    .label(format!("{name} ({} tracks)", row.have))
                    .checked(everything || self.sources.contains(&id))
                    .on_click(cx.listener(move |this, value: &bool, _, cx| {
                        if this.sources.is_empty() {
                            // from "everything" to "everything but this one"
                            this.sources = this
                                .data
                                .read(cx)
                                .snapshot()
                                .sources
                                .iter()
                                .map(|s| s.source.id)
                                .collect();
                        }
                        if *value {
                            this.sources.push(id);
                        } else {
                            this.sources.retain(|s| *s != id);
                        }
                        cx.notify();
                    })),
            );
        }

        // ---- formats
        let formats = panel("Library formats", cx)
            .child(
                Checkbox::new("usb-old")
                    .label("Device Library (export.pdb): every CDJ and XDJ, e.g. CDJ-2000NXS2, CDJ-3000, XDJ-RX3")
                    .checked(self.device_library)
                    .on_click(cx.listener(|this, value: &bool, _, cx| {
                        this.device_library = *value;
                        cx.notify();
                    })),
            )
            .child(
                Checkbox::new("usb-new")
                    .label("OneLibrary (exportLibrary.db): CDJ-3000X, XDJ-AZ, OPUS-QUAD, OMNIS-DUO")
                    .checked(self.one_library)
                    .on_click(cx.listener(|this, value: &bool, _, cx| {
                        this.one_library = *value;
                        cx.notify();
                    })),
            )
            .child(hint(
                "Both is safest: players read the one they know. Beat grids, cue points, loops, key and \
                 waveforms come from unz-unz's own analysis.",
                cx,
            ));

        // ---- go
        let progress = self.running.as_ref().map(|p| {
            let p = p.lock().unwrap();
            (p.fraction, p.text.clone())
        });
        let actions = panel("Export", cx)
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("usb-export")
                            .icon(IconName::Usb)
                            .label("Export to the stick")
                            .primary()
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.export(false, cx))),
                    )
                    .child(
                        Button::new("usb-check")
                            .label("Check the stick")
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.check(cx))),
                    ),
            )
            .child(hint(
                "Only new or changed music is copied; the libraries are rewritten each time. A library that \
                 Rekordbox made is never overwritten without asking.",
                cx,
            ))
            .when_some(progress, |col, (fraction, text)| {
                col.child(
                    v_flex()
                        .gap_1()
                        .child(
                            div().w_full().h(px(6.)).rounded_full().bg(theme.muted).child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .bg(theme.blue)
                                    .w(relative(fraction.clamp(0.0, 1.0))),
                            ),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.muted_foreground)
                                .truncate()
                                .child(text),
                        ),
                )
            })
            .when_some(self.outcome_view(cx), |col, view| col.child(view));

        let xml = panel("rekordbox.xml", cx)
            .child(hint(
                "For Rekordbox on this computer: File → Preferences → View → Layout → rekordbox xml, then \
                 point Advanced → Database → rekordbox xml at the file (it's written next to unz-unz's database). \
                 Tracks keep their grid, key and cues.",
                cx,
            ))
            .child(
                h_flex().child(
                    Button::new("usb-xml")
                        .label("Write rekordbox.xml")
                        .small()
                        .on_click(cx.listener(|this, _, _, cx| this.write_xml(cx))),
                ),
            );

        v_flex()
            .gap_4()
            .max_w(px(900.))
            .child(stick)
            .child(h_flex().gap_4().items_start().flex_wrap().child(what).child(formats))
            .child(actions)
            .child(xml)
    }
}
