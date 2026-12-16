//! "What's new": the changelog in a dialog. It opens by itself the first time
//! a new version starts (see `check`), and from Settings at any time.

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::text::TextView;
use gpui_kit::*;
use unz_core::changelog;
use unz_core::update::VERSION;

use crate::data::AppData;

/// Shows `markdown` in a dialog.
pub fn open(title: impl Into<SharedString>, markdown: String, window: &mut Window, cx: &mut App) {
    let title = title.into();
    let markdown = SharedString::from(markdown);
    window.open_dialog(cx, move |dialog, _, _| {
        dialog.title(title.clone()).w(px(640.)).child(
            div().h(px(440.)).child(
                TextView::markdown("whats-new", markdown.clone())
                    .selectable(true)
                    .scrollable(true),
            ),
        )
    });
}

/// The whole changelog.
pub fn open_all(window: &mut Window, cx: &mut App) {
    open("What's new in unz-unz", changelog::all(changelog::TEXT), window, cx);
}

/// After an update: what changed since the version that ran last, once. A new
/// user (nothing synced yet) isn't shown the history of a program they just met.
pub fn check(data: &Entity<AppData>, window: &mut Window, cx: &mut App) {
    let d = data.read(cx);
    let seen = d.settings().ui.seen_version.clone();
    if seen == VERSION {
        return;
    }
    let snapshot = d.snapshot();
    let text = if seen.is_empty() {
        // versions before 0.1.2 didn't remember: show this version's part to anyone who used it
        let used = !snapshot.sources.is_empty() || !snapshot.tracks.is_empty();
        used.then(|| changelog::section(changelog::TEXT, VERSION).map(str::to_owned))
            .flatten()
    } else {
        changelog::since(changelog::TEXT, &seen, VERSION)
    };
    data.update(cx, |d, cx| {
        d.change(cx, |c| unz_core::config::save(c, "ui.seen_version", VERSION.into()))
    });
    if let Some(text) = text {
        open(format!("unz-unz is now version {VERSION}"), text, window, cx);
    }
}
