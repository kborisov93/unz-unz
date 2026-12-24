//! `rekordbox.xml`: Rekordbox's exchange format.
//!
//! In Rekordbox: Preferences > Advanced > Database > rekordbox xml, choose this
//! file; it then shows as "rekordbox xml" in the tree. Drag its tracks or
//! playlists into your collection: the beat grid (`TEMPO`), key (`Tonality`)
//! and cue points (`POSITION_MARK`) come along.
//!
//! File locations are URLs (`file://localhost/C:/Music/x.flac`). A path under
//! WSL's `/mnt/c/` is written as `C:/`, so Rekordbox on Windows finds it.

use std::io::Write;
use std::path::Path;

use anyhow::Result;
use quick_xml::Writer;
use quick_xml::events::{BytesDecl, BytesEnd, BytesStart, Event};

use super::Export;

/// The audio file as a `file://localhost/` URL.
pub fn location(path: &Path) -> String {
    location_for(path, std::env::var("WSL_DISTRO_NAME").ok().as_deref())
}

/// `wsl`: under WSL, the distribution's name. Rekordbox runs on Windows then, so
/// `/mnt/c/Music` becomes `C:/Music` and other Linux paths go through Windows'
/// share of the distribution, `//wsl.localhost/<name>/home/...`.
fn location_for(path: &Path, wsl: Option<&str>) -> String {
    let full = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let mut text = full.to_string_lossy().replace('\\', "/");
    if let Some(rest) = text.strip_prefix("/mnt/")
        && let Some((drive, tail)) = rest.split_once('/')
        && drive.len() == 1
        && drive.chars().all(|c| c.is_ascii_alphabetic())
    {
        text = format!("{}:/{tail}", drive.to_ascii_uppercase());
    } else if let Some(distro) = wsl
        && text.starts_with('/')
    {
        text = format!("//wsl.localhost/{distro}{text}");
    }
    // a UNC path keeps one of its two slashes: file://localhost//server/share
    let text = if text.starts_with("//") {
        &text[1..]
    } else {
        text.trim_start_matches('/')
    };
    let mut out = String::from("file://localhost/");
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' | b':' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn kind(codec: &str) -> &'static str {
    match codec {
        "mp3" => "MP3 File",
        "flac" => "FLAC File",
        "wav" => "WAV File",
        "aiff" | "aif" => "AIFF File",
        "m4a" | "aac" | "alac" => "M4A File",
        _ => "Audio File",
    }
}

fn element<'a>(name: &'a str, attributes: &[(&str, String)]) -> BytesStart<'a> {
    let mut e = BytesStart::new(name);
    for (k, v) in attributes {
        e.push_attribute((*k, v.as_str()));
    }
    e
}

/// The whole XML document.
pub fn render(export: &Export) -> Result<Vec<u8>> {
    let mut w = Writer::new_with_indent(Vec::new(), b' ', 2);
    w.write_event(Event::Decl(BytesDecl::new("1.0", Some("UTF-8"), None)))?;
    w.write_event(Event::Start(element("DJ_PLAYLISTS", &[("Version", "1.0.0".into())])))?;
    w.write_event(Event::Empty(element(
        "PRODUCT",
        &[
            ("Name", "unz-unz".into()),
            ("Version", env!("CARGO_PKG_VERSION").into()),
            ("Company", String::new()),
        ],
    )))?;
    w.write_event(Event::Start(element(
        "COLLECTION",
        &[("Entries", export.tracks.len().to_string())],
    )))?;
    for (i, t) in export.tracks.iter().enumerate() {
        let opt = |v: &Option<String>| v.clone().unwrap_or_default();
        let comment = super::comment(t);
        let attributes = vec![
            ("TrackID", (i + 1).to_string()),
            ("Name", t.title.clone()),
            ("Artist", t.artist.clone()),
            ("Composer", String::new()),
            ("Album", opt(&t.album)),
            ("Grouping", String::new()),
            ("Genre", opt(&t.genre)),
            ("Kind", kind(&t.codec).into()),
            ("Size", t.size.to_string()),
            ("TotalTime", (t.duration_s.round() as i64).to_string()),
            ("DiscNumber", "0".into()),
            ("TrackNumber", "0".into()),
            ("Year", t.year.map(|y| y.to_string()).unwrap_or_default()),
            (
                "AverageBpm",
                t.bpm.map(|b| format!("{b:.2}")).unwrap_or_else(|| "0.00".into()),
            ),
            ("DateAdded", t.date_added.clone()),
            ("BitRate", t.bitrate.unwrap_or(0).to_string()),
            ("SampleRate", t.sample_rate.unwrap_or(0).to_string()),
            ("Comments", comment),
            ("PlayCount", "0".into()),
            ("Rating", "0".into()),
            ("Location", location(&t.path)),
            ("Remixer", String::new()),
            ("Tonality", t.key.map(|k| k.musical()).unwrap_or_default()),
            ("Label", opt(&t.label)),
            ("Mix", String::new()),
        ];
        w.write_event(Event::Start(element("TRACK", &attributes)))?;
        // one tempo marker for a steady grid, from the first beat on; when it bends,
        // one more for every bar
        let bends = t.grid.as_ref().is_some_and(|g| !g.bends.is_empty());
        let beats = t.beats().into_iter().enumerate();
        for (_, beat) in beats.filter(|(i, b)| *i == 0 || (bends && b.number == 1)) {
            w.write_event(Event::Empty(element(
                "TEMPO",
                &[
                    ("Inizio", format!("{:.3}", beat.time_s)),
                    ("Bpm", format!("{:.2}", beat.bpm)),
                    ("Metro", "4/4".into()),
                    ("Battito", beat.number.to_string()),
                ],
            )))?;
        }
        for c in &t.cues {
            let mut a = vec![
                ("Name", c.label.clone()),
                ("Type", if c.loop_s.is_some() { "4" } else { "0" }.into()),
                ("Start", format!("{:.3}", c.time_s)),
            ];
            if let Some(len) = c.loop_s {
                a.push(("End", format!("{:.3}", c.time_s + len)));
            }
            // hot cues are numbered from 0 (A); memory cues are -1
            a.push(("Num", c.hot.map_or("-1".into(), |h| h.to_string())));
            w.write_event(Event::Empty(element("POSITION_MARK", &a)))?;
        }
        w.write_event(Event::End(BytesEnd::new("TRACK")))?;
    }
    w.write_event(Event::End(BytesEnd::new("COLLECTION")))?;

    w.write_event(Event::Start(element("PLAYLISTS", &[])))?;
    w.write_event(Event::Start(element(
        "NODE",
        &[("Type", "0".into()), ("Name", "ROOT".into()), ("Count", "1".into())],
    )))?;
    w.write_event(Event::Start(element(
        "NODE",
        &[
            ("Type", "0".into()),
            ("Name", "unz-unz".into()),
            ("Count", export.playlists.len().to_string()),
        ],
    )))?;
    for p in &export.playlists {
        w.write_event(Event::Start(element(
            "NODE",
            &[
                ("Name", p.name.clone()),
                ("Type", "1".into()),
                ("KeyType", "0".into()),
                ("Entries", p.tracks.len().to_string()),
            ],
        )))?;
        for i in &p.tracks {
            w.write_event(Event::Empty(element("TRACK", &[("Key", (i + 1).to_string())])))?;
        }
        w.write_event(Event::End(BytesEnd::new("NODE")))?;
    }
    w.write_event(Event::End(BytesEnd::new("NODE")))?;
    w.write_event(Event::End(BytesEnd::new("NODE")))?;
    w.write_event(Event::End(BytesEnd::new("PLAYLISTS")))?;
    w.write_event(Event::End(BytesEnd::new("DJ_PLAYLISTS")))?;
    let mut out = w.into_inner();
    out.write_all(b"\n")?;
    Ok(out)
}

pub fn write(export: &Export, path: &Path) -> Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, render(export)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rekordbox::tests::track;
    use crate::rekordbox::{Export, ExportPlaylist};

    #[test]
    fn locations_are_urls_and_wsl_paths_become_windows_ones() {
        assert_eq!(
            location(Path::new("/mnt/c/Music/Kesta - Lowfield (Fen Moss Remix).flac")),
            "file://localhost/C:/Music/Kesta%20-%20Lowfield%20%28Fen%20Moss%20Remix%29.flac"
        );
        assert_eq!(
            location_for(Path::new("/home/x/Ä.mp3"), None),
            "file://localhost/home/x/%C3%84.mp3"
        );
        assert_eq!(
            location_for(Path::new("/home/x/a b.mp3"), Some("Ubuntu")),
            "file://localhost//wsl.localhost/Ubuntu/home/x/a%20b.mp3"
        );
    }

    #[test]
    fn writes_tracks_grid_cues_and_playlists() -> Result<()> {
        let export = Export {
            tracks: vec![track(Path::new("/music/a.flac"), "Lowfield & <Co>")],
            playlists: vec![ExportPlaylist {
                name: "Warm-up".into(),
                tracks: vec![0],
            }],
            held_back: 0,
        };
        let text = String::from_utf8(render(&export)?)?;
        for want in [
            r#"<DJ_PLAYLISTS Version="1.0.0">"#,
            r#"Name="Lowfield &amp; &lt;Co&gt;""#,
            r#"Tonality="Am""#,
            r#"AverageBpm="128.00""#,
            r#"<TEMPO Inizio="0.062" Bpm="128.00" Metro="4/4" Battito="3"/>"#,
            r#"<POSITION_MARK Name="Start" Type="0" Start="1.000" Num="0"/>"#,
            r#"<POSITION_MARK Name="Intro loop" Type="4" Start="1.000" End="16.000" Num="-1"/>"#,
            r#"<NODE Name="Warm-up" Type="1" KeyType="0" Entries="1">"#,
            r#"<TRACK Key="1"/>"#,
        ] {
            assert!(text.contains(want), "{want} missing in\n{text}");
        }
        Ok(())
    }
}
