//! One square picture per track, for the app (the list, the player, the track
//! page): the file's own cover, or else the picture of the video or upload it
//! came from. A file without a cover gets that picture too, so Rekordbox and
//! the players show it.
//!
//! Pictures are kept in `data/cache/art/<track id>.jpg`.

use std::path::{Path, PathBuf};

use anyhow::Result;
use image::{DynamicImage, GenericImageView as _};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::config::Settings;
use crate::db::{format_time, now};
use crate::tagging::{self, Changes, online::Web};

/// Pixels on each side of the cached picture.
const SIZE: u32 = 300;
/// Pixels on each side of a cover written into a file.
const COVER_SIZE: u32 = 600;

/// Where a track's picture is kept (it may not exist yet).
pub fn path(data_dir: &Path, track_id: i64) -> PathBuf {
    data_dir.join("cache").join("art").join(format!("{track_id}.jpg"))
}

/// The track's picture, if there is one.
pub fn existing(data_dir: &Path, track_id: i64) -> Option<PathBuf> {
    Some(path(data_dir, track_id)).filter(|p| p.is_file())
}

/// Rows at the top and bottom that are (nearly) black: the bars YouTube puts
/// around a wide picture in its 4:3 thumbnails.
fn without_bars(image: DynamicImage) -> DynamicImage {
    let (w, h) = image.dimensions();
    let gray = image.to_luma8();
    let dark = |y: u32| (0..w).step_by(4).all(|x| gray.get_pixel(x, y)[0] < 20);
    let top = (0..h / 3).take_while(|&y| dark(y)).count() as u32;
    let bottom = (0..h / 3).take_while(|&y| dark(h - 1 - y)).count() as u32;
    if top + bottom == 0 || top + bottom >= h / 2 {
        return image;
    }
    image.crop_imm(0, top, w, h - top - bottom)
}

/// The middle square of a picture, `size` pixels wide, as JPEG.
pub fn square(bytes: &[u8], size: u32) -> Result<Vec<u8>> {
    let image = without_bars(image::load_from_memory(bytes)?);
    let (w, h) = image.dimensions();
    let side = w.min(h);
    let cropped = image.crop_imm((w - side) / 2, (h - side) / 2, side, side);
    let resized = cropped
        .resize_exact(size, size, image::imageops::FilterType::Lanczos3)
        .to_rgb8();
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88).encode_image(&resized)?;
    Ok(out)
}

/// The largest picture a site offers: YouTube's full-size one before the small
/// default (which not every video has).
fn urls(url: &str) -> Vec<String> {
    if let Some(rest) = url.split("i.ytimg.com/vi/").nth(1)
        && let Some(id) = rest.split('/').next()
    {
        return vec![
            format!("https://i.ytimg.com/vi/{id}/maxresdefault.jpg"),
            format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg"),
        ];
    }
    vec![url.to_string()]
}

/// When a site couldn't be reached, how long until its picture is asked for again.
const RETRY_AFTER_H: i64 = 6;

/// The next track that has a file or a picture link but hasn't been looked at, or
/// whose site couldn't be reached some hours ago.
pub fn next_without_art(conn: &Connection) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT id FROM tracks WHERE (art_at IS NULL OR art_retry_at <= ?1)
               AND (local_path IS NOT NULL OR coalesce(artwork_url, '') != '')
             ORDER BY (art_at IS NOT NULL), (local_path IS NULL), id DESC LIMIT 1",
            [format_time(now())],
            |r| r.get(0),
        )
        .optional()?)
}

/// Makes a track's picture: the file's cover first, else the source's picture
/// (which is also written into a file that has no cover, when allowed).
/// Remembers that it looked, so a track without any picture isn't asked again
/// until its file changes; when the site couldn't be reached, that's an error, and
/// it's asked again some hours later.
pub fn fill(conn: &Connection, settings: &Settings, web: &dyn Web, track_id: i64) -> Result<Option<PathBuf>> {
    let (local, url, retry): (Option<String>, Option<String>, bool) = conn.query_row(
        "SELECT local_path, artwork_url, art_at IS NOT NULL AND art_retry_at IS NOT NULL FROM tracks WHERE id = ?1",
        [track_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    conn.execute(
        "UPDATE tracks SET art_at = ?1, art_retry_at = NULL WHERE id = ?2",
        params![format_time(now()), track_id],
    )?;
    if retry && let Some(have) = existing(&settings.data_dir(), track_id) {
        return Ok(Some(have));
    }
    let file = local.map(PathBuf::from).filter(|p| p.is_file());
    let cover = file.as_deref().and_then(tagging::read_cover);
    let (picture, from_site) = match cover {
        Some(bytes) => (Some(bytes), false),
        None => {
            let mut got = None;
            let mut unreachable = None;
            for u in url.iter().filter(|u| !u.is_empty()).flat_map(|u| urls(u)) {
                match web.get(&u) {
                    Ok(Some(bytes)) => {
                        got = Some(bytes);
                        break;
                    }
                    Ok(None) => {}
                    Err(e) => unreachable = Some(e),
                }
            }
            if got.is_none()
                && let Some(e) = unreachable
            {
                conn.execute(
                    "UPDATE tracks SET art_retry_at = ?1 WHERE id = ?2",
                    params![format_time(now() + chrono::TimeDelta::hours(RETRY_AFTER_H)), track_id],
                )?;
                return Err(e);
            }
            (got, true)
        }
    };
    let Some(picture) = picture else { return Ok(None) };
    let out = path(&settings.data_dir(), track_id);
    std::fs::create_dir_all(out.parent().unwrap_or(Path::new(".")))?;
    std::fs::write(&out, square(&picture, SIZE)?)?;

    if from_site
        && settings.tagging.embed_source_art
        && let Some(file) = &file
        && tagging::writable(settings, file)
    {
        let changes = Changes {
            fields: Vec::new(),
            cover: Some(square(&picture, COVER_SIZE)?),
        };
        match tagging::write(file, &changes, false) {
            Ok(w) if w.cover => {
                tagging::refresh(conn, file)?;
                log::info!("cover from the source written into {}", file.display());
            }
            Ok(_) => {}
            Err(e) => log::warn!("could not write the cover into {}: {e:#}", file.display()),
        }
    }
    Ok(Some(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::testutil::rows;

    /// A wide picture inside black bars, like a YouTube thumbnail.
    fn letterboxed() -> Vec<u8> {
        let mut img = image::RgbImage::new(480, 360);
        for (_, y, p) in img.enumerate_pixels_mut() {
            *p = if (45..315).contains(&y) {
                image::Rgb([200, 40, 40])
            } else {
                image::Rgb([0, 0, 0])
            };
        }
        let mut out = Vec::new();
        DynamicImage::ImageRgb8(img)
            .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
            .unwrap();
        out
    }

    struct OnePicture(Vec<u8>);

    impl Web for OnePicture {
        fn get(&self, url: &str) -> Result<Option<Vec<u8>>> {
            // only the small YouTube picture exists, as for many videos
            Ok(url.contains("hqdefault").then(|| self.0.clone()))
        }
    }

    #[test]
    fn the_source_picture_is_squared_without_its_bars() -> Result<()> {
        let square = image::load_from_memory(&square(&letterboxed(), 100)?)?;
        assert_eq!(square.dimensions(), (100, 100));
        let corner = square.to_rgb8().get_pixel(2, 2).0;
        assert!(corner[0] > 150 && corner[1] < 90, "no black bar left: {corner:?}");
        Ok(())
    }

    #[test]
    fn a_track_gets_its_picture_once() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let conn = Database::memory()?;
        let id = rows::track(&conn, "Kesta", "Lowfield", None, None);
        conn.execute(
            "UPDATE tracks SET artwork_url = 'https://i.ytimg.com/vi/FAKE001/hqdefault.jpg' WHERE id = ?1",
            [id],
        )?;
        let settings = Settings {
            db_path: dir.path().join("unz.db"),
            ..Default::default()
        };
        assert_eq!(next_without_art(&conn)?, Some(id));
        let made = fill(&conn, &settings, &OnePicture(letterboxed()), id)?.expect("a picture");
        assert_eq!(made, path(dir.path(), id));
        assert_eq!(existing(dir.path(), id), Some(made));
        assert_eq!(next_without_art(&conn)?, None);
        Ok(())
    }

    #[test]
    fn a_site_that_cannot_be_reached_is_asked_again_later() -> Result<()> {
        struct Offline;
        impl Web for Offline {
            fn get(&self, _: &str) -> Result<Option<Vec<u8>>> {
                anyhow::bail!("no internet")
            }
        }
        let dir = tempfile::tempdir()?;
        let conn = Database::memory()?;
        let id = rows::track(&conn, "Kesta", "Lowfield", None, None);
        conn.execute(
            "UPDATE tracks SET artwork_url = 'https://example.com/hqdefault.jpg'",
            [],
        )?;
        let settings = Settings {
            db_path: dir.path().join("unz.db"),
            ..Default::default()
        };
        assert!(fill(&conn, &settings, &Offline, id).is_err());
        assert_eq!(next_without_art(&conn)?, None, "not again at once");
        conn.execute("UPDATE tracks SET art_retry_at = '2026-01-01 00:00:00.000000'", [])?; // hours later
        assert_eq!(next_without_art(&conn)?, Some(id));
        assert!(fill(&conn, &settings, &OnePicture(letterboxed()), id)?.is_some());
        assert_eq!(next_without_art(&conn)?, None);
        Ok(())
    }
}
