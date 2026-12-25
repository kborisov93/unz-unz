//! Looks for a new version when the app starts, and once a day while it's open
//! (see `unz_core::update`). At the start it asks in a dialog: "Update now" installs
//! the new version and restarts, "Later" leaves a button in the header. One found
//! while the app is in use only shows the button. Builds from source can't
//! replace themselves: their button links to the release.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogId;
use gpui_kit::component::spinner::Spinner;
use gpui_kit::component::text::TextView;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use unz_core::update::{self, Release, VERSION};

use crate::data::AppData;

/// The first look waits until the window is there; later ones find a version
/// that comes out while the app stays open.
const FIRST_LOOK: Duration = Duration::from_secs(1);
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// After a look that failed, e.g. without internet.
const AGAIN: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, PartialEq)]
enum State {
    Nothing,
    /// A newer version, and why getting it failed, if it did.
    Out(Release, Option<String>),
    Installing(String),
    /// Installed; it runs from the next start.
    Ready(String),
}

pub struct Updater {
    data: Entity<AppData>,
    state: State,
    /// This program, as it was started (an update renames it aside).
    exe: Option<PathBuf>,
    /// This is a download that can replace itself, not a build from source.
    pub(crate) can_install: bool,
    /// The question, while it's open.
    dialog: Option<DialogId>,
    _task: Task<()>,
    _data: Subscription,
}

impl Updater {
    pub fn new(data: Entity<AppData>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let exe = std::env::current_exe().ok();
        if update::self_updating()
            && let Some(exe) = &exe
        {
            update::tidy(exe); // what the last update moved aside
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(FIRST_LOOK).await;
            let mut starting = true;
            loop {
                let Ok(wanted) = this.update(cx, |u, cx| {
                    u.data.read(cx).settings().updates.check && matches!(u.state, State::Nothing | State::Out(..))
                }) else {
                    break;
                };
                let mut wait = EVERY;
                if wanted {
                    match cx.background_spawn(async { update::check() }).await {
                        Ok(Some(release)) => {
                            this.update_in(cx, |u, window, cx| u.found(release, starting, window, cx))
                                .ok();
                        }
                        Ok(None) => {}
                        Err(e) => {
                            log::info!("update check: {e:#}");
                            wait = AGAIN;
                        }
                    }
                }
                starting = false;
                cx.background_executor().timer(wait).await;
            }
        });
        Updater {
            _data: cx.observe(&data, |_, _, cx| cx.notify()), // a stick may be done
            data,
            state: State::Nothing,
            exe,
            can_install: update::self_updating(),
            dialog: None,
            _task: task,
        }
    }

    /// There's a new version. `ask` opens the question right away.
    pub(crate) fn found(&mut self, release: Release, ask: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.state, State::Nothing | State::Out(..)) {
            return; // the user was faster than the check
        }
        let ask = ask && self.installs(&release);
        self.set(State::Out(release, None), cx);
        if ask {
            self.ask(window, cx);
        }
    }

    fn installs(&self, release: &Release) -> bool {
        self.can_install && release.zip.is_some() && release.sha256.is_some()
    }

    fn ask(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dialog.is_some() {
            return;
        }
        let updater = cx.entity();
        let question = cx.new(|cx| Question {
            _updater: cx.observe(&updater, |_, _, cx| cx.notify()),
            updater: updater.clone(),
        });
        // after this: a dialog can't be opened while the header is being changed
        cx.defer_in(window, move |this, window, cx| {
            this.dialog = Some(window.open_dialog(cx, move |dialog, _, _| {
                let updater = updater.clone();
                dialog
                    .title("A new version of unz-unz")
                    .w(px(560.))
                    .overlay_closable(false)
                    .on_close(move |_, _, cx| updater.update(cx, |u, _| u.dialog = None))
                    .child(question.clone())
            }));
        });
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(dialog) = self.dialog.take() {
            window.defer(cx, move |window, cx| window.close_dialog_by_id(dialog, cx));
        }
    }

    fn install(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let State::Out(release, _) = self.state.clone() else {
            return;
        };
        let Some(exe) = self.exe.clone() else { return };
        self.set(State::Installing(release.version.clone()), cx);
        cx.spawn_in(window, async move |this, cx| {
            let wanted = release.clone();
            let result = cx.background_spawn(async move { update::install(&wanted, &exe) }).await;
            this.update(cx, |u, cx| match result {
                Ok(()) => {
                    u.set(State::Ready(release.version), cx);
                    // whoever closed the question went on with something else
                    if u.dialog.is_some() && !u.data.read(cx).stick_busy {
                        u.restart(cx);
                    }
                }
                Err(e) => {
                    log::warn!("update to {}: {e:#}", release.version);
                    u.set(State::Out(release, Some(format!("{e:#}"))), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn set(&mut self, state: State, cx: &mut Context<Self>) {
        self.state = state;
        cx.notify();
    }

    /// Starts the new version and closes this one. The new one waits a few
    /// seconds, so this one can stop Soulseek and the worker first.
    fn restart(&self, cx: &mut App) {
        let Some(exe) = self.exe.clone() else { return };
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let started = std::process::Command::new("cmd.exe")
                .args(["/C", "ping -n 5 127.0.0.1 >nul & start \"\""])
                .arg(&exe)
                .creation_flags(CREATE_NO_WINDOW)
                .spawn();
            if let Err(e) = started {
                log::warn!("restarting: {e}");
                return;
            }
        }
        // a Mac app is started with `open`, after a moment for the same reason
        #[cfg(target_os = "macos")]
        if let Some(app) = update::app_bundle(&exe)
            && let Err(e) = std::process::Command::new("sh")
                .args(["-c", "sleep 4; open \"$0\""])
                .arg(&app)
                .spawn()
        {
            log::warn!("restarting: {e}");
            return;
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        if let Err(e) = std::process::Command::new(&exe).spawn() {
            log::warn!("restarting: {e}");
            return;
        }
        cx.quit();
    }
}

impl Render for Updater {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let button = match &self.state {
            State::Nothing => return div().into_any_element(),
            State::Out(release, _) if self.installs(release) => Button::new("update")
                .label(format!("Update to {}", release.version))
                .small()
                .primary()
                .on_click(cx.listener(|this, _, window, cx| this.ask(window, cx))),
            State::Out(release, _) => {
                let page = release.page.clone();
                Button::new("update")
                    .label(format!("Version {} is out", release.version))
                    .small()
                    .ghost()
                    .tooltip("Open the release on GitHub")
                    .on_click(move |_, _, cx| cx.open_url(&page))
            }
            State::Installing(version) => Button::new("update")
                .label(format!("Getting version {version}…"))
                .small()
                .ghost()
                .disabled(true),
            State::Ready(version) => Button::new("update")
                .label(format!("Restart for version {version}"))
                .small()
                .primary()
                .disabled(self.data.read(cx).stick_busy)
                .tooltip("Installed; it also starts next time by itself")
                .on_click(cx.listener(|this, _, _, cx| this.restart(cx))),
        };
        button.into_any_element()
    }
}

/// What the dialog shows: the question, then how it goes.
struct Question {
    updater: Entity<Updater>,
    _updater: Subscription,
}

impl Render for Question {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let updater = self.updater.read(cx);
        let stick_busy = updater.data.read(cx).stick_busy;
        let state = updater.state.clone();
        let updater = self.updater.clone();
        let close = |label: &'static str| {
            let updater = updater.clone();
            Button::new("update-later")
                .label(label)
                .on_click(move |_, window, cx| updater.update(cx, |u, cx| u.close(window, cx)))
        };
        let buttons = h_flex().gap_2().justify_end();
        let column = v_flex().gap_3().text_sm();
        match state {
            State::Nothing => column,
            State::Out(release, problem) => {
                let install = updater.clone();
                column
                    .child(format!(
                        "Version {} is out; you have {VERSION}. Do you want to update now? \
                         unz-unz restarts when it's done.",
                        release.version
                    ))
                    .when(!release.notes.is_empty(), |c| {
                        c.child(
                            div().h(px(240.)).child(
                                TextView::markdown("update-notes", release.notes.clone())
                                    .selectable(true)
                                    .scrollable(true),
                            ),
                        )
                    })
                    .when_some(problem.clone(), |c, problem| {
                        c.child(
                            div()
                                .text_color(cx.theme().yellow)
                                .child(format!("That didn't work: {problem}")),
                        )
                    })
                    .child(
                        buttons.child(close("Later")).child(
                            Button::new("update-now")
                                .label(if problem.is_some() { "Try again" } else { "Update now" })
                                .primary()
                                .on_click(move |_, window, cx| install.update(cx, |u, cx| u.install(window, cx))),
                        ),
                    )
            }
            State::Installing(version) => column
                .child(
                    h_flex()
                        .gap_2()
                        .child(Spinner::new().small())
                        .child(format!("Getting version {version}. unz-unz restarts when it's done.")),
                )
                .child("Close this to go on working: then you choose when to restart.")
                .child(buttons.child(close("Close"))),
            State::Ready(version) => column
                .child(if stick_busy {
                    format!("Version {version} is installed. Restart when the USB page is done with your stick.")
                } else {
                    format!("Version {version} is installed.")
                })
                .child(
                    buttons.child(close("Later")).child(
                        Button::new("update-restart")
                            .label("Restart now")
                            .primary()
                            .disabled(stick_busy)
                            .on_click(move |_, _, cx| updater.update(cx, |u, cx| u.restart(cx))),
                    ),
                ),
        }
    }
}
