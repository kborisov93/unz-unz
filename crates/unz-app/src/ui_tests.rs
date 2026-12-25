//! The real window with its pages, drawn without showing it, and clicked through.
//! No worker runs in tests, so nothing is downloaded or analysed.

use std::path::Path;

use gpui_kit::test::{ClickOptions, TestEventExt as _, TestQueryExt as _, TestWindowExt as _};
// not all of it: GPUI has a `test` of its own
use gpui_kit::{
    AnyWindowHandle, AppContext as _, ElementId, Entity, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PlatformInput, SharedString, TestAppContext, Window, px, size,
};
use rusqlite::Connection;
use unz_core::config::Settings;
use unz_core::db::Database;
use unz_core::rekordbox::usb;
use unz_core::{analysis, library_index, own_playlists, store};

use crate::updater::Updater;
use crate::workspace::Workspace;

/// A second of silence.
fn wav(path: &Path) {
    let data = vec![0u8; 88_200];
    let mut out = b"RIFF".to_vec();
    out.extend((36 + data.len() as u32).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(44_100u32.to_le_bytes());
    out.extend(88_200u32.to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, out).unwrap();
}

struct App<'a> {
    window: AnyWindowHandle,
    cx: &'a mut TestAppContext,
    conn: Connection,
    dir: tempfile::TempDir,
    updater: Entity<Updater>,
}

/// The app with a library of three files that aren't in any list.
fn app(cx: &mut TestAppContext) -> App<'_> {
    app_of_size(cx, 1600.0, 1000.0)
}

fn app_of_size(cx: &mut TestAppContext, width: f32, height: f32) -> App<'_> {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("unz.db");
    let db = Database::open(&db_path).unwrap();
    let conn = db.connect().unwrap();
    for name in [
        "Kesta - Lowfield",
        "Nova Drift - Glass Harbour",
        "Orrin Vale - Tidewater",
    ] {
        let path = dir.path().join("lib").join(format!("{name}.wav"));
        wav(&path);
        library_index::add_file(&conn, &path).unwrap();
    }
    // the "what's new" dialog would lie over everything
    unz_core::config::save(&conn, "ui.seen_version", unz_core::update::VERSION.into()).unwrap();
    let stick = dir.path().join("stick");
    std::fs::create_dir_all(&stick).unwrap();
    unz_core::config::save(&conn, "usb.target", stick.to_str().unwrap().into()).unwrap();
    let settings = Settings {
        library_dir: dir.path().join("lib"),
        db_path,
        ..Default::default()
    };
    cx.executor().allow_parking();
    cx.update(gpui_kit::init);
    let mut updater = None;
    let window = cx.open_window(size(px(width), px(height)), |window, cx| {
        let workspace = cx.new(|cx| Workspace::new(settings, db, window, cx));
        updater = Some(workspace.read(cx).updater.clone());
        gpui_kit::base::Root::new(workspace, window, cx)
    });
    let mut app = App {
        window: window.into(),
        cx,
        conn,
        dir,
        updater: updater.unwrap(),
    };
    app.settle();
    app
}

impl App<'_> {
    /// Lets the work in the background finish and draws the window again.
    fn settle(&mut self) {
        for _ in 0..3 {
            self.cx.run_until_parked();
            self.with(|window, cx| window.render_frame(cx));
        }
    }

    fn with<R>(&mut self, f: impl FnOnce(&mut Window, &mut gpui_kit::App) -> R) -> R {
        self.cx
            .update_window(self.window, |_, window, cx| f(window, cx))
            .unwrap()
    }

    fn click(&mut self, id: impl Into<ElementId>) {
        let id = id.into();
        self.with(|window, cx| window.click(id, cx));
        self.settle();
    }

    /// Clicks what a screen reader would call `label`: menu entries, sidebar items.
    fn click_label(&mut self, label: &str) {
        let at = self.with(|window, _| window.find_by_label(label).bounds().center());
        let events = [
            PlatformInput::MouseMove(MouseMoveEvent {
                position: at,
                ..Default::default()
            }),
            PlatformInput::MouseDown(MouseDownEvent {
                position: at,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
            PlatformInput::MouseUp(MouseUpEvent {
                position: at,
                button: MouseButton::Left,
                click_count: 1,
                ..Default::default()
            }),
        ];
        self.with(|window, cx| {
            for event in events {
                window.dispatch_event(event, cx);
            }
        });
        self.settle();
    }

    fn there(&mut self, id: impl Into<ElementId>) -> bool {
        let id = id.into();
        self.with(|window, _| window.try_find(id).is_some())
    }

    fn titles(&self, playlist: i64) -> Vec<String> {
        own_playlists::tracks(&self.conn, playlist)
            .unwrap()
            .into_iter()
            .map(|id| store::track(&self.conn, id).unwrap().unwrap().title)
            .collect()
    }
}

#[gpui_kit::test]
fn a_playlist_from_the_library_to_the_stick(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let files = store::other_files(&app.conn, &[]).unwrap();
    let id = |title: &str| files.iter().find(|r| r.track.title == title).unwrap().track.id;
    let (lowfield, tidewater) = (id("Lowfield"), id("Tidewater"));

    app.click_label("Tracks");
    app.click("filter-Whole library");
    // ticking two doesn't open them
    app.click(SharedString::from(format!("pick-{tidewater}")));
    app.click(SharedString::from(format!("pick-{lowfield}")));
    assert!(!app.there("close"), "a track page opened");
    app.click("picked-add");
    app.click_label("New playlist");
    let lists = own_playlists::all(&app.conn).unwrap();
    assert_eq!(lists.len(), 1);
    let list = lists[0].id;
    assert_eq!(app.titles(list), ["Tidewater", "Lowfield"]); // in the order they were ticked
    assert!(!app.there("picked-add"), "still ticked");

    // a third one straight from the row's menu, then the order on the Playlists page
    let harbour = id("Glass Harbour");
    app.click(SharedString::from(format!("pick-{harbour}")));
    app.click("picked-add");
    app.click_label("Playlist 1");
    assert_eq!(app.titles(list), ["Tidewater", "Lowfield", "Glass Harbour"]);
    app.click_label("Playlists");
    let tracks = own_playlists::tracks(&app.conn, list).unwrap();
    app.click(("row-up", tracks[2] as u64));
    assert_eq!(app.titles(list), ["Tidewater", "Glass Harbour", "Lowfield"]);
    // drag the first one onto the last: it goes before that
    let row = |id: i64| ElementId::from(("playlist-row", id as u64));
    let (from, to) = (row(tracks[0]), row(tracks[1]));
    app.with(|window, cx| window.drag_to(from, to, cx));
    app.settle();
    assert_eq!(app.titles(list), ["Glass Harbour", "Tidewater", "Lowfield"]);
    app.click(("row-out", tracks[0] as u64));
    assert_eq!(app.titles(list), ["Glass Harbour", "Lowfield"]);
    assert!(!app.there("back"), "a track page opened");

    // onto a stick (a folder): only this playlist
    app.click("playlist-usb");
    let everything = app.with(|window, _| window.find("usb-everything").checked());
    assert_ne!(everything, Some(true));
    app.click("usb-export");
    let stick = usb::check(&app.dir.path().join("stick")).unwrap();
    assert_eq!(stick.device_library, Some((2, 1)));
    assert_eq!(
        stick.one_library.map(|(tracks, lists, _)| (tracks, lists)),
        Some((2, 1))
    );
    assert!(stick.problems.is_empty(), "{:?}", stick.problems);

    // deleting asks first
    app.click_label("Playlists");
    app.click("playlist-delete");
    assert_eq!(own_playlists::all(&app.conn).unwrap().len(), 1);
    app.click("playlist-delete");
    assert!(own_playlists::all(&app.conn).unwrap().is_empty());
}

#[gpui_kit::test]
fn a_track_can_be_analysed_next(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let files = store::other_files(&app.conn, &[]).unwrap();
    app.click_label("Tracks");
    app.click("filter-Whole library");
    app.click("pick-all");
    app.click(SharedString::from(format!("pick-{}", files[1].track.id))); // not this one
    app.click("picked-analyse");
    let asked: Vec<String> = analysis::asked(&app.conn)
        .unwrap()
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();
    let path = |i: usize| files[i].track.local_path.clone().unwrap();
    assert_eq!(asked, [path(0), path(2)]);
    app.click_label("Overview");
    app.click("pause-analysis");
    let settings = Settings::default().with_overrides(&app.conn).unwrap();
    assert!(settings.worker.analysis_paused);
    app.click("forget-asked");
    assert!(analysis::asked(&app.conn).unwrap().is_empty());
}

#[gpui_kit::test]
fn a_file_of_the_library_is_opened_and_played(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let files = store::other_files(&app.conn, &[]).unwrap();
    let id = files[0].track.id;
    app.click_label("Tracks");
    app.click("filter-Whole library");
    // the row's own menu
    app.with(|window, cx| window.right_click(("row", 0usize), cx));
    app.settle();
    app.click_label("Analyse next");
    assert_eq!(analysis::asked(&app.conn).unwrap().len(), 1);
    app.click(SharedString::from(format!("play-{id}")));
    assert!(app.there("player-pause"));
    app.click("player-mute");
    app.click(("row", 0usize));
    assert!(app.there("to-playlist") && app.there("analyse"), "its page is open");
    // it's a track now, but not one of the wanted ones
    let tracks = store::tracks(&app.conn).unwrap();
    assert_eq!((tracks.len(), tracks[0].track.kind.as_str()), (1, store::FILE_KIND));
    assert_eq!(app.with(|w, _| w.find_all("pick-all").len()), 1);
}

/// Nothing sticks out of the window or lies over its neighbour, in the smallest
/// window too.
#[gpui_kit::test]
fn the_controls_have_room(cx: &mut TestAppContext) {
    for (width, height) in [(760.0, 480.0), (1280.0, 800.0)] {
        let mut app = app_of_size(cx, width, height);
        let id = store::other_files(&app.conn, &[]).unwrap()[0].track.id;
        app.click_label("Tracks");
        app.click("filter-Whole library");
        app.click(SharedString::from(format!("play-{id}")));
        let rows: [&[&'static str]; 2] = [
            &["analysis-toggle", "work-toggle"],
            &["player-pause", "player-mute", "player-view", "player-stop"],
        ];
        for row in rows {
            let places: Vec<_> = app.with(|w, _| row.iter().map(|id| (*id, w.find(*id).bounds())).collect());
            for (id, at) in &places {
                assert!(
                    at.right() <= px(width) && at.left() >= px(0.0),
                    "{id} at {at:?} of {width}"
                );
                assert!(at.size.width > px(10.0), "{id} is squeezed: {at:?}");
            }
            for pair in places.windows(2) {
                assert!(pair[0].1.right() <= pair[1].1.left(), "{width}: {pair:?}");
            }
        }
    }
}

#[gpui_kit::test]
fn shift_ticks_everything_in_between(cx: &mut TestAppContext) {
    let mut app = app(cx);
    let files = store::other_files(&app.conn, &[]).unwrap();
    app.click_label("Tracks");
    app.click("filter-Whole library");
    app.click(SharedString::from(format!("pick-{}", files[0].track.id)));
    app.with(|window, cx| window.change_modifiers(Modifiers::shift(), cx));
    let last = SharedString::from(format!("pick-{}", files[2].track.id));
    app.with(|window, cx| window.click_with_options(last, ClickOptions::new().with_modifiers(Modifiers::shift()), cx));
    app.with(|window, cx| window.change_modifiers(Modifiers::default(), cx));
    app.settle();
    app.click("picked-analyse");
    assert_eq!(analysis::asked(&app.conn).unwrap().len(), 3);
}

#[gpui_kit::test]
fn a_new_version_is_offered_not_forced(cx: &mut TestAppContext) {
    let mut app = app_of_size(cx, 760.0, 480.0);
    let updater = app.updater.clone();
    let release = unz_core::update::Release {
        version: "99.0.0".into(),
        page: String::new(),
        notes: "### New\n- A thing".into(),
        // nobody listens there: getting it fails
        zip: Some("http://127.0.0.1:1/unz.zip".into()),
        sha256: Some("http://127.0.0.1:1/unz.zip.sha256".into()),
    };
    // a build from source can't replace itself: no question, only the link
    let found = |app: &mut App, ask: bool| {
        let (updater, release) = (updater.clone(), release.clone());
        app.with(|window, cx| updater.update(cx, |u, cx| u.found(release, ask, window, cx)));
        app.settle();
    };
    found(&mut app, true);
    assert!(app.there("update") && !app.there("update-now"));

    // while the app is in use, only the button
    app.with(|_, cx| updater.update(cx, |u, _| u.can_install = true));
    found(&mut app, false);
    assert!(!app.there("update-now"));

    // at the start, the question; "Later" leaves the button, which asks again
    found(&mut app, true);
    assert!(app.there("update-now"));
    app.click("update-later");
    assert!(!app.there("update-now"));
    app.click("update");
    assert!(app.there("update-now"));

    // closed with the keyboard, the button still asks again
    app.with(|window, cx| window.press("escape", cx));
    app.settle();
    assert!(!app.there("update-now"));
    app.click("update");
    let at = app.with(|window, _| window.find("update-now").bounds());
    assert!(at.bottom() <= px(480.0) && at.right() <= px(760.0), "{at:?}");

    // a download that fails says so, and can be tried again
    app.click("update-now");
    for _ in 0..100 {
        if app.there("update-now") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
        app.settle();
    }
    app.click_label("Try again");
}
