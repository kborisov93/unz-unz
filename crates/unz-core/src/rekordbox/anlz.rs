//! The analysis files a Pioneer player reads beside each track:
//! `PIONEER/USBANLZ/Pxxx/xxxxxxxx/ANLZ0000.{DAT,EXT,2EX}`.
//!
//! - `.DAT` (every player): the path, beat grid, hot and memory cues, the
//!   blue waveform preview and its tiny version;
//! - `.EXT` (NXS2 and later): cues with names, the detailed blue waveform,
//!   and the color (RGB) waveforms;
//! - `.2EX` (CDJ-3000): the 3-band waveforms.
//!
//! The directory comes from a hash of the track's path on the stick (rbox's
//! `anlz_dir_usb`, the same scheme Rekordbox uses).

use std::path::Path;

use anyhow::{Context as _, Result};
use rbox::anlz::{
    Anlz, AnlzString, AnlzTag, Beat, BeatGrid, ColorIndex, Cue, CueList, CueListType, CueStatus, CueType, ExtendedCue,
    ExtendedCueList, Header, TinyWaveformColumn, TinyWaveformPreview, Waveform3BandColumn, Waveform3BandDetail,
    Waveform3BandPreview, WaveformColorDetail, WaveformColorDetailColumn, WaveformColorPreview,
    WaveformColorPreviewColumn, WaveformColumn, WaveformDetail, WaveformPreview,
};

use super::ExportTrack;
use crate::analysis::waveform::Slice;

/// The analysis directory for a track on the stick, e.g.
/// `/PIONEER/USBANLZ/P016/0000875E` (from `/Contents/A/B/x.flac`).
pub fn usb_dir(usb_audio_path: &str) -> String {
    rbox::core::share::anlz_dir_usb(usb_audio_path)
}

fn ms(seconds: f64) -> u32 {
    (seconds.max(0.0) * 1000.0).round() as u32
}

fn scale(value: u8, max: u8) -> u8 {
    ((value as u32 * max as u32 + 127) / 255) as u8
}

fn beat_grid(t: &ExportTrack) -> Option<BeatGrid> {
    let bpm = t.bpm?;
    let tempo = (bpm * 100.0).round() as u16;
    let beats: Vec<Beat> = t
        .beats()
        .into_iter()
        .map(|(time, n)| Beat {
            beat_number: n as u16,
            tempo,
            time: ms(time),
        })
        .collect();
    (!beats.is_empty()).then(|| BeatGrid::new(beats))
}

/// (hot cue number 1-8 or 0, time, loop end) for the hot or memory cues, by time.
fn cue_points(t: &ExportTrack, hot: bool) -> Vec<(u32, u32, Option<u32>, String)> {
    let mut cues: Vec<_> = t
        .cues
        .iter()
        .filter(|c| c.hot.is_some() == hot)
        .map(|c| {
            (
                c.hot.map_or(0, |h| h as u32 + 1),
                ms(c.time_s),
                c.loop_s.map(|len| ms(c.time_s + len)),
                c.label.clone(),
            )
        })
        .collect();
    cues.sort_by_key(|c| (c.1, c.0));
    cues
}

fn cue_list(t: &ExportTrack, hot: bool) -> CueList {
    let points = cue_points(t, hot);
    let n = points.len();
    let cues = points
        .into_iter()
        .enumerate()
        .map(|(i, (hot_cue, time, end, _))| Cue {
            header: Header {
                tag: AnlzTag::Cue,
                size: 28,
                total_size: 56,
            },
            hot_cue,
            status: CueStatus::Disabled,
            // a linked list by position: 0xffff marks the ends
            order_first: if i == 0 { 0xffff } else { (i - 1) as u16 },
            order_last: if i + 1 == n { 0xffff } else { (i + 1) as u16 },
            cue_type: if end.is_some() { CueType::Loop } else { CueType::Point },
            time,
            loop_time: end.unwrap_or(0xffff_ffff),
            u4: 0,
            u5: 0,
            u6: 0,
            u7: 0,
        })
        .collect();
    CueList::new(
        if hot {
            CueListType::HotCues
        } else {
            CueListType::MemoryCues
        },
        cues,
    )
}

fn extended_cue_list(t: &ExportTrack, hot: bool) -> ExtendedCueList {
    let beat_ms = t.bpm.map(|b| 60_000.0 / b);
    let cues = cue_points(t, hot)
        .into_iter()
        .map(|(hot_cue, time, end, label)| {
            // a loop's length in beats, when it is a whole number of them
            let beats = match (end, beat_ms) {
                (Some(end), Some(beat)) => ((end - time) as f64 / beat).round() as u16,
                _ => 0,
            };
            ExtendedCue {
                header: Header {
                    tag: AnlzTag::ExtendedCue,
                    size: 16,
                    total_size: 0, // filled in when written
                },
                hot_cue,
                cue_type: if end.is_some() { CueType::Loop } else { CueType::Point },
                time,
                loop_time: end.unwrap_or(0xffff_ffff),
                color: ColorIndex::None,
                u3: 0,
                u4: 0,
                u5: 0,
                loop_numerator: beats,
                loop_denominator: if beats > 0 { 1 } else { 0 },
                comment: AnlzString::from(label),
                hot_cue_color_index: 0,
                hot_cue_color_rgb: (0, 0, 0),
                trailing_data: Vec::new(),
            }
        })
        .collect();
    ExtendedCueList::new(
        if hot {
            CueListType::HotCues
        } else {
            CueListType::MemoryCues
        },
        cues,
    )
}

fn blue_column(s: &Slice) -> WaveformColumn {
    // height 0-31; "whiteness" 0-7 shows how much treble there is
    WaveformColumn::new()
        .with_height(scale(s.peak, 31))
        .with_whiteness(scale(s.high, 7))
}

/// Writes the three analysis files for a track. `root` is the stick,
/// `usb_audio_path` the track's path on it. Returns the `.DAT` path as the
/// databases store it.
pub fn write(root: &Path, usb_audio_path: &str, t: &ExportTrack) -> Result<String> {
    let dir = usb_dir(usb_audio_path);
    let local_dir = root.join(dir.trim_start_matches('/'));
    std::fs::create_dir_all(&local_dir).with_context(|| format!("creating {}", local_dir.display()))?;
    let base = local_dir.join("ANLZ0000");
    let wave = t.waveform.as_ref().filter(|w| !w.slices.is_empty());

    // .DAT
    let mut dat = Anlz::new_dat(&base)?;
    dat.set_path(usb_audio_path)?;
    if let Some(grid) = beat_grid(t) {
        dat.set_beat_grid(grid)?;
    }
    dat.set_hot_cues(cue_list(t, true))?;
    dat.set_memory_cues(cue_list(t, false))?;
    if let Some(w) = wave {
        dat.set_waveform_preview(WaveformPreview::new(w.overview(400).iter().map(blue_column).collect()))?;
        dat.set_tiny_waveform_preview(TinyWaveformPreview::new(
            w.overview(100)
                .iter()
                .map(|s| TinyWaveformColumn::new().with_height(scale(s.peak, 15)))
                .collect(),
        ))?;
    }
    dat.dump()?;

    // .EXT
    let mut ext = Anlz::new_ext(&base)?;
    ext.set_path(usb_audio_path)?;
    ext.set_hot_cues(cue_list(t, true))?;
    ext.set_memory_cues(cue_list(t, false))?;
    ext.set_extended_hot_cues(extended_cue_list(t, true))?;
    ext.set_extended_memory_cues(extended_cue_list(t, false))?;
    if let Some(w) = wave {
        ext.set_waveform_detail(WaveformDetail::new(w.slices.iter().map(blue_column).collect()))?;
        ext.set_waveform_color_preview(WaveformColorPreview::new(
            w.overview(1200)
                .iter()
                .map(|s| {
                    let extent = scale(s.peak, 127) as i8;
                    WaveformColorPreviewColumn {
                        mono_max: extent,
                        mono_min: -extent,
                        energy_low_wide: s.low,
                        energy_low: s.low,
                        energy_mid: s.mid,
                        energy_high: s.high,
                    }
                })
                .collect(),
        ))?;
        // the RGB waveform: bass red, mids green, treble blue
        let mut detail = WaveformColorDetail::new(
            w.slices
                .iter()
                .map(|s| {
                    WaveformColorDetailColumn::new()
                        .with_height(scale(s.peak, 31))
                        .with_red(scale(s.low, 7))
                        .with_green(scale(s.mid, 7))
                        .with_blue(scale(s.high, 7))
                })
                .collect(),
        );
        detail.unknown = 0x0096_0305;
        ext.set_waveform_color_detail(detail)?;
    }
    ext.dump()?;

    // .2EX
    let mut ex2 = Anlz::new_2ex(&base)?;
    ex2.set_path(usb_audio_path)?;
    if let Some(w) = wave {
        let band = |s: &Slice| {
            Waveform3BandColumn::new()
                .with_low(s.low)
                .with_mid(s.mid)
                .with_high(s.high)
        };
        ex2.set_waveform_3band_preview(Waveform3BandPreview::new(w.overview(1200).iter().map(band).collect()))?;
        let mut detail = Waveform3BandDetail::new(w.slices.iter().map(band).collect());
        detail.unknown = 0x0096_0000;
        ex2.set_waveform_3band_detail(detail)?;
    }
    ex2.dump()?;

    Ok(format!("{dir}/ANLZ0000.DAT"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::waveform::Waveform;
    use crate::rekordbox::tests::track;

    #[test]
    fn writes_files_that_read_back() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let mut t = track(Path::new("x.flac"), "Lowfield");
        t.waveform = Some(Waveform {
            slices: (0..4500)
                .map(|i| Slice {
                    peak: (i % 256) as u8,
                    low: 200,
                    mid: 100,
                    high: 50,
                })
                .collect(),
        });
        let usb_path = "/Contents/Kesta/Lowfield EP/Kesta - Lowfield.flac";
        let dat_path = write(dir.path(), usb_path, &t)?;
        assert!(dat_path.starts_with("/PIONEER/USBANLZ/P") && dat_path.ends_with("/ANLZ0000.DAT"));
        let local = dir.path().join(dat_path.trim_start_matches('/'));

        let mut dat = Anlz::load(&local)?;
        assert_eq!(dat.get_path()?.as_deref(), Some(usb_path));
        let grid = dat.get_beat_grid()?.unwrap();
        assert_eq!(grid.beats[2].time, 1000);
        assert_eq!(grid.beats[2].beat_number, 1);
        assert_eq!(grid.beats[0].tempo, 12800);
        let hot = dat.get_hot_cues()?.unwrap();
        assert_eq!(
            hot.cues.iter().map(|c| (c.hot_cue, c.time)).collect::<Vec<_>>(),
            vec![(1, 1000), (2, 16000)]
        );
        let memory = dat.get_memory_cues()?.unwrap();
        assert_eq!(memory.cues.len(), 2);
        assert_eq!(memory.cues[0].loop_time, 16000);
        assert_eq!(dat.get_waveform_preview()?.unwrap().data.len(), 400);

        let mut ext = Anlz::load(local.with_extension("EXT"))?;
        let names: Vec<String> = ext
            .get_extended_hot_cues()?
            .unwrap()
            .cues
            .iter()
            .map(|c| c.comment.as_str().to_string())
            .collect();
        assert_eq!(names, vec!["Start", "Drop"]);
        let loops = ext.get_extended_memory_cues()?.unwrap();
        assert_eq!(loops.cues[0].loop_numerator, 32); // 15 s at 128 BPM
        assert_eq!(ext.get_waveform_color_detail()?.unwrap().data.len(), 4500);

        let mut ex2 = Anlz::load(local.with_extension("2EX"))?;
        assert_eq!(ex2.get_waveform_3band_preview()?.unwrap().data.len(), 1200);
        Ok(())
    }
}
