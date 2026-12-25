//! The unz-unz desktop app: one window with a sidebar, the big pause/resume
//! button, and the pages. All data comes from `unz-core`.

// On Windows, a release build is a window app: no console window opens beside it.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod assets;
mod audio;
mod cover;
mod data;
mod desktop;
mod folder;
mod http;
mod logging;
mod overview;
mod player;
mod playlists_page;
mod settings_page;
mod sources;
mod text;
mod track_page;
mod tracks;
#[cfg(test)]
mod ui_tests;
mod updater;
mod usb_page;
mod waveform_view;
mod whats_new;
mod workspace;

use anyhow::Result;
use gpui_kit::component::{Theme, ThemeMode, TitleBar};
use gpui_kit::*;
use unz_core::config::Settings;
use unz_core::db::Database;

fn main() -> Result<()> {
    logging::init();

    // the same for the system's OpenGL library, which prints to the terminal itself
    if std::env::var_os("EGL_LOG_LEVEL").is_none() {
        // SAFETY: nothing else runs yet (no other threads read the environment)
        unsafe { std::env::set_var("EGL_LOG_LEVEL", "fatal") };
    }
    desktop::install();

    // read settings and open the database before any window exists, so a
    // broken config.toml is reported in the terminal instead of a blank window
    let settings = Settings::load()?;
    let db = Database::open(&settings.db_path)?;
    logging::to_file(&settings.data_dir().join("unz.log"));
    log::info!(
        "unz-unz {} started; database: {}",
        env!("CARGO_PKG_VERSION"),
        db.path().display()
    );

    gpui_kit::application().with_assets(assets::AppAssets).run(move |cx| {
        gpui_kit::init(cx);
        cx.set_http_client(std::sync::Arc::new(http::UreqClient::new())); // for cover art
        Theme::change(ThemeMode::Dark, None, cx);

        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(800.)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("unz-unz".into()),
                ..TitleBar::title_bar_options()
            }),
            window_min_size: Some(size(px(760.), px(480.))),
            // We draw the title bar ourselves (see workspace.rs). Some Linux desktops,
            // WSL's included, don't draw one for Wayland apps, which left the window
            // with no close/minimize buttons and nothing to drag it by.
            window_decorations: Some(WindowDecorations::Client),
            // the taskbar icon: Wayland finds it through the app id, X11 takes the picture
            app_id: Some(desktop::APP_ID.into()),
            icon: desktop::icon(),
            ..TitleBar::window_options()
        };
        // closing the window quits the app (not a given on Linux), which also stops
        // the worker and the slskd we started (see data.rs)
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        gpui_kit::open_window(options, cx, move |window, cx| {
            cx.new(|cx| workspace::Workspace::new(settings, db, window, cx))
        })
        .detach_and_log_err(cx);
    });
    Ok(())
}
