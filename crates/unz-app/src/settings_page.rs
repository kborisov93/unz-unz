//! Settings: the Soulseek account (also the first-run setup), the library,
//! the formats and scores, and Bandcamp. Saved in the database, over `config.toml`.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::{ActiveTheme as _, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use unz_core::actions::{FORMAT_CHOICES, SettingsForm, suggested_library};
use unz_core::config::KeyNotation;
use unz_core::slskd_manager::Status;

use crate::data::{AppData, ago};

pub struct SettingsPage {
    data: Entity<AppData>,
    username: Entity<InputState>,
    password: Entity<InputState>,
    library_dir: Entity<InputState>,
    scan_dirs: Entity<TextareaState>,
    shared_dirs: Entity<TextareaState>,
    auto_threshold: Entity<InputState>,
    review_threshold: Entity<InputState>,
    bandcamp_browser: Entity<InputState>,
    bpm_min: Entity<InputState>,
    bpm_max: Entity<InputState>,
    discogs_token: Entity<InputState>,
    /// The checkboxes, kept here until "Save".
    form: SettingsForm,
    /// The fields hold the saved values (filled once the data has loaded).
    filled: bool,
    _subscriptions: Vec<Subscription>,
}

impl SettingsPage {
    pub fn new(data: Entity<AppData>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = |placeholder: &'static str, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder))
        };
        let username = input("Username", window, cx);
        let password = cx.new(|cx| InputState::new(window, cx).placeholder("Password").masked(true));
        let library_dir = input("Download folder", window, cx);
        let scan_dirs = cx.new(|cx| TextareaState::new(window, cx).rows(4));
        let shared_dirs = cx.new(|cx| TextareaState::new(window, cx).rows(3));
        let auto_threshold = input("85", window, cx);
        let review_threshold = input("60", window, cx);
        let bandcamp_browser = input("firefox", window, cx);
        let bpm_min = input("85", window, cx);
        let bpm_max = input("175", window, cx);
        let discogs_token = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Discogs token (optional)")
                .masked(true)
        });
        let form = SettingsForm::from_settings(data.read(cx).settings());
        let subscriptions = vec![cx.observe(&data, |_, _, cx| cx.notify())];
        SettingsPage {
            data,
            username,
            password,
            library_dir,
            scan_dirs,
            shared_dirs,
            auto_threshold,
            review_threshold,
            bandcamp_browser,
            bpm_min,
            bpm_max,
            discogs_token,
            form,
            filled: false,
            _subscriptions: subscriptions,
        }
    }

    /// Fill the fields with the saved values at the next render.
    pub fn mark_stale(&mut self, cx: &mut Context<Self>) {
        self.filled = false;
        cx.notify();
    }

    /// Puts the saved values in the fields; called when the page opens.
    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let data = self.data.read(cx);
        if !data.loaded() {
            return; // filled on the first render after loading
        }
        let settings = data.settings().clone();
        let form = SettingsForm::from_settings(&settings);
        let password_placeholder = if settings.soulseek.password.is_empty() {
            "Password"
        } else {
            "Password (saved; leave empty to keep)"
        };
        let text = [
            (&self.username, settings.soulseek.username.clone()),
            (&self.password, String::new()),
            (&self.library_dir, suggested_library(&settings)),
            (&self.auto_threshold, format!("{:.0}", form.auto_threshold)),
            (&self.review_threshold, format!("{:.0}", form.review_threshold)),
            (&self.bandcamp_browser, form.bandcamp_browser.clone()),
            (&self.bpm_min, format!("{}", form.bpm_min)),
            (&self.bpm_max, format!("{}", form.bpm_max)),
            (&self.discogs_token, form.discogs_token.clone()),
        ];
        for (input, value) in text {
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
        self.password
            .update(cx, |s, cx| s.set_placeholder(password_placeholder, window, cx));
        let dirs = form.scan_dirs.clone();
        self.scan_dirs.update(cx, |s, cx| s.set_value(dirs, window, cx));
        let dirs = form.shared_dirs.clone();
        self.shared_dirs.update(cx, |s, cx| s.set_value(dirs, window, cx));
        self.form = form;
        self.filled = true;
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let number = |input: &Entity<InputState>, cx: &App| input.read(cx).value().trim().parse::<f64>().ok();
        let mut form = self.form.clone();
        form.library_dir = self.library_dir.read(cx).value().to_string();
        form.scan_dirs = self.scan_dirs.read(cx).value().to_string();
        form.shared_dirs = self.shared_dirs.read(cx).value().to_string();
        form.bandcamp_browser = self.bandcamp_browser.read(cx).value().to_string();
        let (Some(auto), Some(review)) = (number(&self.auto_threshold, cx), number(&self.review_threshold, cx)) else {
            self.data.update(cx, |d, cx| {
                d.run(cx, |_, _| anyhow::bail!("the scores must be numbers"))
            });
            return;
        };
        form.auto_threshold = auto;
        form.review_threshold = review;
        let (Some(lo), Some(hi)) = (number(&self.bpm_min, cx), number(&self.bpm_max, cx)) else {
            self.data.update(cx, |d, cx| {
                d.run(cx, |_, _| anyhow::bail!("the BPM range must be numbers"))
            });
            return;
        };
        form.bpm_min = lo;
        form.bpm_max = hi;
        form.discogs_token = self.discogs_token.read(cx).value().to_string();
        self.data.update(cx, |d, cx| d.save_settings(form, cx));
    }

    fn save_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let username = self.username.read(cx).value().to_string();
        let password = self.password.read(cx).value().to_string();
        let library = self.library_dir.read(cx).value().to_string();
        self.data
            .update(cx, |d, cx| d.save_setup(username, password, library, cx));
        self.password.update(cx, |s, cx| s.set_value("", window, cx));
    }
}

pub fn panel(title: &'static str, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w(px(360.))
        .p_4()
        .gap_3()
        .rounded(cx.theme().radius)
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().secondary)
        .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child(title))
}

pub fn hint(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_sm()
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.filled {
            self.reset(window, cx);
        }
        let snapshot = self.data.read(cx).snapshot().clone();
        let settings = &snapshot.settings;
        let slskd = snapshot.slskd.clone();
        let external = slskd.as_ref().is_some_and(|m| m.status == Status::External);

        // ---- Soulseek account: the first-run setup
        let account = panel("Soulseek account", cx)
            .child(hint(
                "Soulseek is the file-sharing network unz-unz downloads from. No sign-up needed: if you don't \
                 have an account, pick a username nobody uses yet and a new password; the account is created \
                 when unz-unz first logs in. Don't reuse a password from anywhere else.",
                cx,
            ))
            .when(external, |p| {
                p.child(hint(
                    format!(
                        "unz-unz is using an slskd it doesn't run itself ({}, e.g. Docker). The account is set \
                         there (SLSKD_SLSK_USERNAME / SLSKD_SLSK_PASSWORD in .env).",
                        settings.slskd.url
                    ),
                    cx,
                ))
            })
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.username)))
                    .child(div().flex_1().child(Input::new(&self.password)))
                    .child(
                        Button::new("save-account")
                            .icon(IconName::KeyRound)
                            .label("Save and connect")
                            .primary()
                            .on_click(cx.listener(|this, _, window, cx| this.save_account(window, cx))),
                    ),
            )
            .child(hint(
                "The first start downloads the Soulseek client (slskd, about 55 MB) once. If your firewall asks \
                 whether slskd may accept connections, allow it: other people can then download from you, and \
                 more peers can send you files.",
                cx,
            ))
            .when_some(slskd.as_ref().filter(|m| !m.warning.is_empty()), |p, m| {
                p.child(div().text_sm().text_color(cx.theme().yellow).child(m.warning.clone()))
            });

        // ---- the library
        let (files, by_ext) = &snapshot.library;
        let indexed = if by_ext.is_empty() {
            format!("Indexed: {files} audio files.")
        } else {
            let parts: Vec<String> = by_ext.iter().map(|(ext, n)| format!("{n} {ext}")).collect();
            format!("Indexed: {files} audio files ({}).", parts.join(", "))
        };
        let last_scan = snapshot.worker.as_ref().and_then(|w| w.last_scan);
        let form = &self.form;
        let check = |id: &'static str,
                     label: &'static str,
                     checked: bool,
                     set: fn(&mut SettingsForm, bool),
                     cx: &mut Context<Self>| {
            Checkbox::new(id)
                .label(label)
                .checked(checked)
                .on_click(cx.listener(move |this, value: &bool, _, cx| {
                    set(&mut this.form, *value);
                    cx.notify();
                }))
        };
        let library = panel("Library", cx)
            .child(hint(
                "Download folder: finished tracks go here as \"Artist - Title (Mix).ext\", or in a source's own \
                 folder (set on the Sources page).",
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.library_dir)))
                    .child(crate::folder::choose_button(
                        "choose-library",
                        cx,
                        |this: &mut Self, path, window, cx| {
                            this.library_dir
                                .update(cx, |s, cx| s.set_value(crate::folder::text(&path), window, cx));
                        },
                    )),
            )
            .child(hint(
                "Also look for tracks you already have in these folders, one per line (e.g. your Rekordbox \
                 collection, /mnt/c/Users/<you>/Music):",
                cx,
            ))
            .child(Textarea::new(&self.scan_dirs))
            .child(
                h_flex().child(
                    crate::folder::choose_button("add-scan-dir", cx, |this: &mut Self, path, window, cx| {
                        this.scan_dirs.update(cx, |s, cx| {
                            let mut lines = s.value().trim_end().to_string();
                            if !lines.is_empty() {
                                lines.push('\n');
                            }
                            lines.push_str(&crate::folder::text(&path));
                            s.set_value(lines, window, cx);
                        });
                    })
                    .label("Add a folder…"),
                ),
            )
            .child(hint(
                "Shared on Soulseek, one folder per line: others can browse and download from these (read-only), \
                 which the network expects from everyone. At first it's the download folder; add more or change \
                 it, like in the Soulseek app.",
                cx,
            ))
            .child(Textarea::new(&self.shared_dirs))
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        crate::folder::choose_button("add-shared-dir", cx, |this: &mut Self, path, window, cx| {
                            this.shared_dirs.update(cx, |s, cx| {
                                let mut lines = s.value().trim_end().to_string();
                                if !lines.is_empty() {
                                    lines.push('\n');
                                }
                                lines.push_str(&crate::folder::text(&path));
                                s.set_value(lines, window, cx);
                            });
                        })
                        .label("Share a folder…"),
                    )
                    .when_some(snapshot.worker.as_ref().and_then(|w| w.shared), |row, shared| {
                        row.child(hint(
                            format!("Now sharing {} files in {} folders.", shared.files, shared.folders),
                            cx,
                        ))
                    }),
            )
            .child(check(
                "skip-existing",
                "Skip tracks I already have",
                form.skip_existing,
                |f, v| f.skip_existing = v,
                cx,
            ))
            .child(check(
                "write-playlists",
                "Write a playlist per source",
                form.write_playlists,
                |f, v| f.write_playlists = v,
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(hint(
                        format!(
                            "{indexed} Last scan {}; rescanned every {} min.",
                            ago(last_scan),
                            settings.library.rescan_min
                        ),
                        cx,
                    ))
                    .child(
                        Button::new("scan")
                            .label("Rescan now")
                            .small()
                            .on_click(cx.listener(|this, _, _, cx| this.data.update(cx, |d, cx| d.scan_now(cx)))),
                    ),
            );

        // ---- quality
        let formats = h_flex()
            .gap_4()
            .flex_wrap()
            .children(FORMAT_CHOICES.iter().map(|&format| {
                let checked = form.lossless_formats.iter().any(|f| f == format);
                Checkbox::new(SharedString::from(format!("fmt-{format}")))
                    .label(format.to_uppercase())
                    .checked(checked)
                    .on_click(cx.listener(move |this, value: &bool, _, cx| {
                        let formats = &mut this.form.lossless_formats;
                        formats.retain(|f| f != format);
                        if *value {
                            formats.push(format.to_string());
                        }
                        cx.notify();
                    }))
            }));
        let quality = panel("Quality", cx)
            .child(hint(
                "Lossless formats to accept. They all count the same; Rekordbox can't play APE or WavPack.",
                cx,
            ))
            .child(formats)
            .child(hint("When there is no lossless copy:", cx))
            .child(
                h_flex()
                    .gap_4()
                    .child(check(
                        "mp3-320",
                        "MP3 320 kbps",
                        form.accept_mp3_320,
                        |f, v| f.accept_mp3_320 = v,
                        cx,
                    ))
                    .child(check(
                        "mp3-v0",
                        "MP3 V0 (~245-290 kbps VBR)",
                        form.accept_mp3_v0,
                        |f, v| f.accept_mp3_v0 = v,
                        cx,
                    )),
            )
            .child(hint(
                "A file's spectrum shows what it really is: an MP3 encoder cuts the sound at 16-20 kHz. Below \
                 about 19 kHz you can hear it on a big system; such files are marked \"low quality\" and stay \
                 off USB sticks until you accept them.",
                cx,
            ))
            .child(check(
                "check-downloads",
                "Check every download and library file",
                form.check_downloads,
                |f, v| f.check_downloads = v,
                cx,
            ))
            .child(check(
                "look-for-better",
                "When a download sounds worse than it should, keep it and try the other files until a better one comes",
                form.look_for_better,
                |f, v| f.look_for_better = v,
                cx,
            ))
            .child(check(
                "prefer-real-lossless",
                "Also look for real lossless when a FLAC is made from a 320 MP3 (sounds fine, so it isn't flagged)",
                form.prefer_real_lossless,
                |f, v| f.prefer_real_lossless = v,
                cx,
            ))
            .child(hint(
                "Match scores: download automatically from, and ask for review from:",
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(hint("auto", cx))
                    .child(div().w(px(80.)).child(Input::new(&self.auto_threshold)))
                    .child(hint("review", cx))
                    .child(div().w(px(80.)).child(Input::new(&self.review_threshold))),
            );

        // ---- analysis and tags
        let notation = |id: &'static str, label: &'static str, value: KeyNotation, cx: &mut Context<Self>| {
            Checkbox::new(id)
                .label(label)
                .checked(self.form.key_notation == value)
                .on_click(cx.listener(move |this, _: &bool, _, cx| {
                    this.form.key_notation = value;
                    cx.notify();
                }))
        };
        let analysis = panel("Analysis and tags", cx)
            .child(check(
                "analysis",
                "Analyze tracks: BPM, beat grid, key, energy, waveform and cue points",
                form.analysis_enabled,
                |f, v| f.analysis_enabled = v,
                cx,
            ))
            .child(hint(
                "Your BPM range: a tempo outside it is halved or doubled to fit (85-175 suits most dance music; \
                 70-140 for slower music).",
                cx,
            ))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().w(px(80.)).child(Input::new(&self.bpm_min)))
                    .child(hint("to", cx))
                    .child(div().w(px(80.)).child(Input::new(&self.bpm_max))),
            )
            .child(hint("Write keys as:", cx))
            .child(
                h_flex()
                    .gap_4()
                    .child(notation("key-camelot", "Camelot (8A)", KeyNotation::Camelot, cx))
                    .child(notation("key-musical", "Musical (Am)", KeyNotation::Musical, cx))
                    .child(notation("key-open", "Open Key (1m)", KeyNotation::OpenKey, cx)),
            )
            .child(check(
                "write-analysis",
                "Write BPM, key and energy into the files' tags",
                form.write_analysis,
                |f, v| f.write_analysis = v,
                cx,
            ))
            .child(check(
                "online",
                "Look up album, label, year, genre and cover online (MusicBrainz)",
                form.online,
                |f, v| f.online = v,
                cx,
            ))
            .child(check(
                "overwrite",
                "Replace tags that already have a value (off: only fill empty ones)",
                form.overwrite_tags,
                |f, v| f.overwrite_tags = v,
                cx,
            ))
            .child(check(
                "embed-source-art",
                "A file without a cover gets the picture of the video or upload it came from",
                form.embed_source_art,
                |f, v| f.embed_source_art = v,
                cx,
            ))
            .child(hint(
                "A Discogs token adds genres and styles (discogs.com → Settings → Developers → Generate token):",
                cx,
            ))
            .child(Input::new(&self.discogs_token))
            .child(div().h(px(8.)))
            .child(hint(
                "Sound: a model (Discogs-EffNet by the Music Technology Group, Barcelona; about 18 MB, \
                 downloaded once, free for personal use) listens to each track for its style, its energy, \
                 the sounds in it (acid, breaks, vocals, hoover, piano…) and what it sounds like, so your own tags (hypnotic, driving, broken beat…) can be suggested \
                 for tracks that sound alike.",
                cx,
            ))
            .child(check(
                "sound-enabled",
                "Let the model listen to the library",
                form.sound_enabled,
                |f, v| f.sound_enabled = v,
                cx,
            ))
            .child(check(
                "sound-genre",
                "The style it hears replaces the genre in downloaded files (e.g. \"Dub Techno\")",
                form.sound_write_genre,
                |f, v| f.sound_write_genre = v,
                cx,
            ))
            .child(div().h(px(8.)))
            .child(check(
                "check-updates",
                if unz_core::update::self_updating() {
                    "Keep unz-unz up to date (looks on GitHub once a day and installs new versions)"
                } else {
                    "Tell me when there's a new version (looks on GitHub once a day)"
                },
                form.check_updates,
                |f, v| f.check_updates = v,
                cx,
            ))
            .child({
                // for reporting a problem: the log the app keeps (see logging.rs)
                let log = self.data.read(cx).settings().data_dir().join("unz.log");
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(hint(format!("This is unz-unz {}.", unz_core::update::VERSION), cx))
                    .child(
                        Button::new("whats-new")
                            .label("What's new")
                            .small()
                            .ghost()
                            .on_click(|_, window, cx| crate::whats_new::open_all(window, cx)),
                    )
                    .child(
                        Button::new("open-log")
                            .label("Show the log file")
                            .small()
                            .ghost()
                            .on_click(move |_, _, cx| cx.reveal_path(&log)),
                    )
            });

        // ---- Bandcamp
        let bandcamp = panel("Bandcamp", cx)
            .child(hint(
                "Wishlists are public, so this is usually not needed. If a sync fails with Bandcamp's bot \
                 check, open bandcamp.com in a browser and name that browser here: unz-unz then borrows its \
                 bandcamp.com cookies. Firefox works best (Chrome encrypts its cookies).",
                cx,
            ))
            .child(Input::new(&self.bandcamp_browser))
            .child(hint(
                "A browser name (firefox, chrome, edge, safari…), or firefox:/path/to/profile.",
                cx,
            ));

        v_flex()
            .gap_4()
            .pb_6()
            .child(account)
            .child(h_flex().gap_4().items_start().flex_wrap().child(library).child(quality))
            .child(
                h_flex()
                    .gap_4()
                    .items_start()
                    .flex_wrap()
                    .child(analysis)
                    .child(bandcamp),
            )
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Button::new("save-settings")
                            .icon(IconName::Save)
                            .label("Save")
                            .primary()
                            .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                    )
                    .child(
                        Button::new("reset-settings")
                            .label("Undo changes")
                            .ghost()
                            .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
                    ),
            )
            .child(hint(
                "These settings are kept in the database and override config.toml.",
                cx,
            ))
    }
}
