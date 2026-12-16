//! Looks for a new version in the background (see `unz_core::update`) and shows
//! it in the header: the Windows download installs it and offers a restart;
//! builds from source link to the release.

use std::path::PathBuf;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{Disableable as _, Sizable as _};
use gpui_kit::*;
use unz_core::update::{self, Release};

use crate::data::AppData;

/// How long after starting the first look happens, and how often after that.
const FIRST_LOOK: Duration = Duration::from_secs(30);
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, PartialEq)]
enum State {
    Nothing,
    /// A newer version, for a build that can't replace itself.
    Out(Release),
    Installing(String),
    /// Installed; it runs from the next start.
    Ready(String),
}

pub struct Updater {
    state: State,
    /// This program, as it was started (an update renames it aside).
    exe: Option<PathBuf>,
    _task: Task<()>,
}

impl Updater {
    pub fn new(data: Entity<AppData>, cx: &mut Context<Self>) -> Self {
        let exe = std::env::current_exe().ok();
        if update::self_updating()
            && let Some(exe) = &exe
        {
            update::tidy(exe); // what the last update moved aside
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FIRST_LOOK).await;
            loop {
                let wanted = this
                    .update(cx, |u, cx| {
                        data.read(cx).settings().updates.check && !matches!(u.state, State::Ready(_))
                    })
                    .unwrap_or(false);
                if wanted {
                    let found = cx.background_spawn(async { update::check() }).await;
                    match found {
                        Ok(Some(release)) => Self::found(&this, release, cx).await,
                        Ok(None) => {}
                        Err(e) => log::info!("update check: {e:#}"),
                    }
                }
                cx.background_executor().timer(EVERY).await;
                if this.upgrade().is_none() {
                    break;
                }
            }
        });
        Updater {
            state: State::Nothing,
            exe,
            _task: task,
        }
    }

    async fn found(this: &WeakEntity<Self>, release: Release, cx: &mut AsyncApp) {
        let exe = this.update(cx, |u, _| u.exe.clone()).ok().flatten();
        let Some(exe) = exe.filter(|_| update::self_updating() && release.zip.is_some()) else {
            this.update(cx, |u, cx| u.set(State::Out(release), cx)).ok();
            return;
        };
        let version = release.version.clone();
        this.update(cx, |u, cx| u.set(State::Installing(version.clone()), cx))
            .ok();
        let result = cx
            .background_spawn(async move { update::install(&release, &exe) })
            .await;
        let state = match result {
            Ok(()) => State::Ready(version),
            Err(e) => {
                log::warn!("update to {version}: {e:#}");
                State::Nothing // tried again tomorrow
            }
        };
        this.update(cx, |u, cx| u.set(state, cx)).ok();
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
            State::Out(release) => {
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
                .tooltip("Installed; it also starts next time by itself")
                .on_click(cx.listener(|this, _, _, cx| this.restart(cx))),
        };
        button.into_any_element()
    }
}
