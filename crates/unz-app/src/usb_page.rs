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
    /// Everything downloaded and every playlist; else only those ticked.
    everything: bool,
    sources: Vec<i64>,
    playlists: Vec<i64>,
    /// Tick only this playlist, once the settings are read (see `only`).
    wanted: Option<i64>,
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
            everything: true,
            sources: Vec::new(),
            playlists: Vec::new(),
            wanted: None,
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
        self.everything = settings.sources.is_empty() && settings.playlists.is_empty();
        self.sources = settings.sources;
        self.playlists = settings.playlists;
        self.device_library = settings.device_library;
        self.one_library = settings.one_library;
        let target = settings.target.map(|t| t.display().to_string()).unwrap_or_default();
        self.target.update(cx, |s, cx| s.set_value(target, window, cx));
        self.filled = true;
    }

    /// Ticks this playlist and nothing else.
    pub fn only(&mut self, playlist: i64, cx: &mut Context<Self>) {
        self.wanted = Some(playlist);
        self.outcome = None;
        cx.notify();
    }

    /// What is ticked, without lists deleted since; `None`: nothing.
    fn selection(&self, cx: &App) -> Option<rekordbox::Selection> {
        if self.everything {
            return Some(rekordbox::Selection::default());
        }
        let snapshot = self.data.read(cx).snapshot();
        let mut what = rekordbox::Selection {
            sources: self.sources.clone(),
            playlists: self.playlists.clone(),
        };
        what.sources
            .retain(|id| snapshot.sources.iter().any(|s| s.source.id == *id));
        what.playlists
            .retain(|id| snapshot.playlists.iter().any(|p| p.id == *id));
        (!what.is_everything()).then_some(what)
    }

    /// From "everything" to "everything but": each list ticked by itself.
    fn tick_each(&mut self, cx: &App) {
        if self.everything {
            let snapshot = self.data.read(cx).snapshot();
            self.sources = snapshot.sources.iter().map(|s| s.source.id).collect();
            self.playlists = snapshot.playlists.iter().map(|p| p.id).collect();
            self.everything = false;
        }
    }

    fn target_path(&self, cx: &App) -> Option<PathBuf> {
        let text = self.target.read(cx).value().trim().to_string();
        (!text.is_empty()).then(|| PathBuf::from(text))
    }

    /// Keeps the choices for next time.
    fn remember(&mut self, cx: &mut Context<Self>) {
        let target = self.target_path(cx);
        let what = self.selection(cx).unwrap_or_default();
        let (old, new) = (self.device_library, self.one_library);
        self.data.update(cx, |d, cx| {
            d.change(cx, move |conn| {
                config::save(conn, "usb.target", serde_json::json!(target))?;
                config::save(conn, "usb.sources", serde_json::json!(what.sources))?;
                config::save(conn, "usb.playlists", serde_json::json!(what.playlists))?;
                config::save(conn, "usb.device_library", old.into())?;
                config::save(conn, "usb.one_library", new.into())?;
                Ok(())
            })
        });
    }

    fn stick_busy(&self, busy: bool, cx: &mut Context<Self>) {
        self.data.update(cx, |d, cx| {
            d.stick_busy = busy;
            cx.notify();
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
        self.stick_busy(true, cx);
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
                page.stick_busy(false, cx);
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
        let Some(what) = self.selection(cx) else {
            self.outcome = Some(Outcome::Failed("Tick at least one playlist, or everything.".into()));
            cx.notify();
            return;
        };
        self.remember(cx);
        let data = self.data.read(cx);
        let (db, settings) = (data.db().clone(), data.settings().clone());
        let options = usb::UsbOptions {
            device_library: self.device_library,
            one_library: self.one_library,
            replace_foreign: replace,
        };
        self.start(cx, move |progress| {
            progress(0.0, "Reading the library");
            let result = db
                .connect()
                .and_then(|conn| rekordbox::collect(&conn, &settings, &what))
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
        let Some(what) = self.selection(cx) else {
            self.outcome = Some(Outcome::Failed("Tick at least one playlist, or everything.".into()));
            cx.notify();
            return;
        };
        self.data.update(cx, |d, cx| {
            d.run(cx, move |db, settings| {
                let export = rekordbox::collect(&db.connect()?, settings, &what)?;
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
        if self.filled
            && let Some(id) = self.wanted.take()
        {
            (self.everything, self.sources, self.playlists) = (false, Vec::new(), vec![id]);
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
        let everything = self.everything;
        let heading = |text: &'static str| div().pt_1().text_sm().text_color(theme.muted_foreground).child(text);
        let mut what = panel("What goes on it", cx)
            .child(hint(
                "Each list becomes a playlist on the stick. \"Everything\" is every downloaded track and every \
                 list. Music that isn't ticked any more is removed from the stick.",
                cx,
            ))
            .child(
                Checkbox::new("usb-everything")
                    .label("Everything")
                    .checked(everything)
                    .on_click(cx.listener(|this, value: &bool, _, cx| {
                        this.everything = *value;
                        if !*value {
                            // now tick what you want
                            this.sources.clear();
                            this.playlists.clear();
                        }
                        cx.notify();
                    })),
            );
        if !snapshot.playlists.is_empty() {
            what = what.child(heading("Your playlists"));
        }
        for p in snapshot.playlists.iter() {
            let id = p.id;
            let with_file = p
                .tracks
                .iter()
                .filter(|t| snapshot.row(**t).is_some_and(|r| r.track.local_path.is_some()))
                .count();
            what = what.child(
                Checkbox::new(SharedString::from(format!("usb-playlist-{id}")))
                    .label(format!("{} ({with_file} tracks)", p.name))
                    .checked(everything || self.playlists.contains(&id))
                    .on_click(cx.listener(move |this, value: &bool, _, cx| {
                        this.tick_each(cx);
                        this.playlists.retain(|p| *p != id);
                        if *value {
                            this.playlists.push(id);
                        }
                        cx.notify();
                    })),
            );
        }
        if !snapshot.sources.is_empty() {
            what = what.child(heading("Lists you follow"));
        }
        for row in &snapshot.sources {
            let id = row.source.id;
            let name = row.source.name.clone().unwrap_or_else(|| row.source.url.clone());
            what = what.child(
                Checkbox::new(SharedString::from(format!("usb-source-{id}")))
                    .label(format!("{name} ({} tracks)", row.have))
                    .checked(everything || self.sources.contains(&id))
                    .on_click(cx.listener(move |this, value: &bool, _, cx| {
                        this.tick_each(cx);
                        this.sources.retain(|s| *s != id);
                        if *value {
                            this.sources.push(id);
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
