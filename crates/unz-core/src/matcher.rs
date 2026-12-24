//! Build Soulseek queries for a track and score the files that come back.
//!
//! Scores run 0-100. A file is rejected outright (score 0, with a reason) when:
//! - its format is below the quality floor (an accepted lossless format, else MP3 >= 320 kbps);
//! - its title does not match;
//! - the mix differs (we want "X (Y Remix)", not the original or another remix);
//! - its length is far from the source's.
//!
//! Otherwise the score blends title, artist, length, format and peer quality.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::config::MatchSettings;
use crate::fuzz::token_set_ratio;
use crate::normalize::{FEAT_RE, MIX_RE, MIX_WORDS, fold};
use crate::slskd::{SearchFile, SearchResponse};

const LOSSLESS_EXTS: &[&str] = &["flac", "aiff", "aif", "wav", "alac", "ape", "wv"];
pub const AUDIO_EXTS: &[&str] = &[
    "flac", "aiff", "aif", "wav", "alac", "ape", "wv", "mp3", "m4a", "aac", "ogg", "opus", "wma",
];
/// .m4a holds either AAC (up to ~320 kbps) or ALAC (lossless, usually 700+).
const ALAC_MIN_KBPS: i64 = 500;
/// 320 CBR, allowing for slightly-off reporting.
const MP3_MIN_KBPS: i64 = 315;
const DURATION_REJECT_S: f64 = 20.0;
const UNKNOWN_ARTISTS: &[&str] = &[
    "unknown artist",
    "unknown",
    "va",
    "various artists",
    "various",
    "untitled",
];

macro_rules! re {
    ($vis:vis $name:ident, $pattern:expr) => {
        $vis static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new(&$pattern).unwrap());
    };
}
// "Original Mix", "Extended Version", ... say nothing about which mix it is
re!(
    pub(crate) NEUTRAL_MIX,
    r"(?i)\b(?:original|extended|club|main|album|full\s*length)\s*(?:mix|version|edit)?\b"
);
re!(SOFT_MIX, r"(?i)\b(?:radio\s+edit|short\s+edit|clean)\b");
// track numbers at the start of a file name: "02 - ", "A1_", "cd2 "
re!(LEADING_NUM, r"(?i)^(?:[a-d]?\d{1,4}|cd\d+)[\s._-]+");
re!(BRACKETS, r"\s*[\(\[][^)\]]*[\)\]]");
// a whole word that is only a mix word: "edit", "remix"
re!(MIX_WORD_ONLY, format!(r"(?i)^(?:{MIX_WORDS})$"));

/// Which files are good enough. All accepted lossless formats score the same.
#[derive(Debug, Clone, PartialEq)]
pub struct Formats {
    pub lossless: BTreeSet<String>,
    pub mp3_320: bool,
    pub mp3_v0: bool,
}

impl Default for Formats {
    fn default() -> Self {
        Formats {
            lossless: ["flac", "aiff", "wav", "alac"].map(String::from).into(),
            mp3_320: true,
            mp3_v0: false,
        }
    }
}

impl Formats {
    pub fn from_settings(m: &MatchSettings) -> Formats {
        Formats {
            lossless: m
                .lossless_formats
                .iter()
                .map(|x| x.to_lowercase().trim_start_matches('.').to_string())
                .collect(),
            mp3_320: m.accept_mp3_320,
            mp3_v0: m.accept_mp3_v0,
        }
    }
}

/// The track we are looking for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Want {
    pub artist: String,
    pub title: String,
    pub mix: Option<String>,
    pub duration_s: Option<f64>,
}

/// One file with its score, or the reason it was rejected.
#[derive(Debug, Clone)]
pub struct Scored<'a> {
    pub response: &'a SearchResponse,
    pub file: &'a SearchFile,
    pub ext: String,
    pub score: f64,
    pub reject: Option<String>,
    /// The parts of the score, in the order they were checked. Stored as JSON.
    pub detail: Map<String, Value>,
}

impl Scored<'_> {
    pub fn ok(&self) -> bool {
        self.reject.is_none()
    }
}

/// The file's extension, lowercase and without the dot; from the name if slskd sent none.
pub fn file_ext(f: &SearchFile) -> String {
    let ext = f.extension.as_deref().unwrap_or("").to_lowercase();
    let ext = ext.trim_start_matches('.');
    if ext.is_empty()
        && let Some((_, after)) = f.filename.rsplit_once('.')
    {
        return after.to_lowercase();
    }
    ext.to_string()
}

/// The codec: the extension, except .m4a (AAC or ALAC) and .aif (= aiff).
pub fn format_name(f: &SearchFile, ext: &str) -> String {
    match ext {
        "aif" => "aiff".into(),
        "m4a" if f.bit_depth.unwrap_or(0) != 0 || f.bit_rate.unwrap_or(0) >= ALAC_MIN_KBPS => "alac".into(),
        "m4a" => "aac".into(),
        _ => ext.into(),
    }
}

fn tokens(text: &str) -> Vec<String> {
    fold(text).split_whitespace().map(String::from).collect()
}

/// The words of a mix that name it: "Kesta Edit" -> ["kesta"].
fn mix_name_words(mix: &str) -> Vec<String> {
    tokens(mix).into_iter().filter(|t| !MIX_WORD_ONLY.is_match(t)).collect()
}

/// Search texts, most to least specific. Soulseek finds files containing all the words.
pub fn build_queries(want: &Want, search_override: Option<&str>) -> Vec<String> {
    if let Some(text) = search_override.filter(|t| !t.is_empty()) {
        return vec![text.to_string()];
    }
    let artist = if UNKNOWN_ARTISTS.contains(&fold(&want.artist).as_str()) {
        String::new()
    } else {
        FEAT_RE.replace_all(&want.artist, "").into_owned()
    };
    let title = FEAT_RE.replace_all(&want.title, "").into_owned();
    let mix_words = mix_name_words(want.mix.as_deref().unwrap_or("")).join(" ");

    // the words of all parts, each once, in order
    let q = |parts: &[&str]| {
        let mut seen: Vec<String> = Vec::new();
        for part in parts {
            for t in tokens(part) {
                if !seen.contains(&t) {
                    seen.push(t);
                }
            }
        }
        seen.join(" ")
    };

    let mut queries = Vec::new();
    if want.mix.is_some() {
        queries.push(q(&[&artist, &title, &mix_words]));
    }
    queries.push(q(&[&artist, &title]));
    let bare = BRACKETS.replace_all(&title, "").trim().to_string(); // "Lowlight (Frostline)" -> "Lowlight"
    if !artist.is_empty() && !bare.is_empty() && bare != title {
        queries.push(q(&[&artist, &bare]));
    }
    if !artist.is_empty() && fold(&title).chars().count() >= 6 {
        queries.push(if want.mix.is_some() {
            q(&[&title, &mix_words])
        } else {
            q(&[&title])
        });
    }
    let mut out: Vec<String> = Vec::new();
    for x in queries {
        if !x.is_empty() && !out.contains(&x) {
            out.push(x);
        }
    }
    out
}

/// 0-1 for the file's format, or why it isn't acceptable.
fn format_score(f: &SearchFile, ext: &str, formats: &Formats) -> Result<f64, String> {
    let codec = format_name(f, ext);
    let bit_rate = f.bit_rate.unwrap_or(0);
    let vbr = f.is_variable_bit_rate.unwrap_or(false);
    if formats.lossless.contains(&codec) {
        return Ok(1.0);
    }
    if LOSSLESS_EXTS.contains(&codec.as_str()) {
        return Err(format!("{codec} is not in the accepted lossless formats"));
    }
    if codec == "mp3" {
        if formats.mp3_320 && bit_rate >= MP3_MIN_KBPS && !vbr {
            return Ok(0.8);
        }
        if formats.mp3_v0 && bit_rate >= 240 && vbr {
            return Ok(0.7);
        }
        if !formats.mp3_320 && !formats.mp3_v0 {
            return Err("mp3 not accepted (lossless only)".into());
        }
        let shown = f
            .bit_rate
            .filter(|&b| b != 0)
            .map_or("?".to_string(), |b| b.to_string());
        return Err(format!("mp3 {shown} kbps is below 320"));
    }
    let shown = if codec.is_empty() { "unknown" } else { &codec };
    Err(format!("{shown} format not accepted"))
}

/// 0-1: a free upload slot, a short queue and a fast connection.
fn peer_score(r: &SearchResponse) -> f64 {
    let slot = if r.has_free_upload_slot { 0.5 } else { 0.0 };
    let queue = 0.3 / (1.0 + r.queue_length as f64 / 5.0);
    let speed = 0.2 * (r.upload_speed as f64 / 1_000_000.0).min(1.0);
    slot + queue + speed
}

// between the artists of one track: "Dub Pistols & Kesta", "Edit Select x Tomo"
re!(
    ARTIST_SEPARATOR,
    r"(?i)\s*(?:[,;&+/]|\b(?:and|vs|x|feat|ft|featuring|with)\b)\.?\s*"
);

/// The file name without the wanted title and artist, where those contain a mix
/// word themselves: "Quadrant Dub" and "Edit Select" are names, not mixes. Each
/// is taken out once and only as a whole, so "Quadrant Dub (Dub Mix)" still
/// shows its mix.
fn without_own_mix_words(want: &Want, name: &str) -> String {
    let title = FEAT_RE.replace_all(&want.title, "").into_owned();
    let titles = vec![fold(&title), fold(&BRACKETS.replace_all(&title, ""))];
    let mut artists = vec![fold(&want.artist), fold(&FEAT_RE.replace_all(&want.artist, ""))];
    artists.extend(ARTIST_SEPARATOR.split(&want.artist).map(fold));

    let mut left = format!(" {name} ");
    for spellings in [titles, artists] {
        // the first spelling that's there; the full one comes first
        let found = spellings
            .iter()
            .filter(|s| MIX_RE.is_match(s) || SOFT_MIX.is_match(s))
            .find_map(|s| Some((left.find(&format!(" {s} "))?, s.len())));
        if let Some((at, len)) = found {
            left.replace_range(at + 1..at + 1 + len, "-");
        }
    }
    left.trim().to_string()
}

/// 0-1 for the mix, or why it's the wrong one. `name` is the folded file name.
fn mix_check(want: &Want, name: &str) -> Result<f64, String> {
    if let Some(mix) = &want.mix {
        let words = mix_name_words(mix);
        if words.is_empty() {
            // the mix is just "Remix": any mix word will do
            return if MIX_RE.is_match(name) {
                Ok(1.0)
            } else {
                Err("not the wanted mix".into())
            };
        }
        let hit = token_set_ratio(&words.join(" "), name);
        return if hit >= 80.0 {
            Ok(hit / 100.0)
        } else {
            Err(format!("mix '{mix}' not in file name"))
        };
    }
    let name = &without_own_mix_words(want, name);
    let stripped = NEUTRAL_MIX.replace_all(name, " ");
    if MIX_RE.is_match(&stripped) {
        return Err("file is a remix/edit, the original was wanted".into());
    }
    Ok(if SOFT_MIX.is_match(name) { 0.6 } else { 1.0 })
}

/// Rounds like Python's `round(x, digits)`: to the nearest, ties to even, judged on
/// the exact binary value. Rust's `{:.N}` formatting does exactly that.
fn round(x: f64, digits: usize) -> f64 {
    format!("{x:.digits$}").parse().unwrap()
}

pub fn score_file<'a>(want: &Want, r: &'a SearchResponse, f: &'a SearchFile, formats: &Formats) -> Scored<'a> {
    let ext = file_ext(f);
    let path = f.filename.replace('\\', "/");
    let parts: Vec<&str> = path.split('/').collect();
    let last = parts[parts.len() - 1];
    let base = last.rsplit_once('.').map_or(last, |(stem, _)| stem);
    let folder = if parts.len() > 1 { parts[parts.len() - 2] } else { "" };
    let name = fold(&LEADING_NUM.replace(&base.replace('_', " "), ""));
    let folder = fold(&folder.replace('_', " "));

    let mut detail = Map::new();
    let mut put = |key: &str, value: f64| {
        detail.insert(key.into(), Value::from(value));
    };
    // Every check below either records its part of the score or rejects the file.
    let result = (|| -> Result<f64, String> {
        let fmt = format_score(f, &ext, formats);
        put("format", round(*fmt.as_ref().unwrap_or(&0.0), 2));
        let fmt = fmt?;

        let title_f = fold(&FEAT_RE.replace_all(&want.title, ""));
        let mut title = token_set_ratio(&title_f, &name) / 100.0;
        let bare = fold(&BRACKETS.replace_all(&FEAT_RE.replace_all(&want.title, ""), ""));
        if !bare.is_empty() && bare != title_f {
            // "Lowlight (Frostline)": the bracket is often a label, not part of the title
            title = title.max(0.95 * token_set_ratio(&bare, &name) / 100.0);
        }
        put("title", round(title, 2));
        if title < 0.8 {
            return Err("title does not match".into());
        }

        let artist = if UNKNOWN_ARTISTS.contains(&fold(&want.artist).as_str()) {
            0.5
        } else {
            let artist_f = fold(&FEAT_RE.replace_all(&want.artist, ""));
            // the artist may be only in the folder name: "Kesta - Lowfield EP/02 Lowfield.flac"
            let in_name = token_set_ratio(&artist_f, &name);
            let in_folder = token_set_ratio(&artist_f, &format!("{folder} {name}")) * 0.9;
            in_name.max(in_folder) / 100.0
        };
        put("artist", round(artist, 2));
        if artist < 0.6 {
            return Err("artist does not match".into());
        }

        let mix = mix_check(want, &name);
        put("mix", round(*mix.as_ref().unwrap_or(&0.0), 2));
        let mix = mix?;

        let length = match (want.duration_s.filter(|&d| d != 0.0), f.length.filter(|&l| l != 0)) {
            (Some(wanted), Some(actual)) => {
                let diff = (actual as f64 - wanted).abs();
                put("length_diff_s", round(diff, 1));
                if diff > DURATION_REJECT_S {
                    return Err(format!("length differs by {}s", diff as i64));
                }
                if diff <= 3.0 {
                    1.0
                } else {
                    (1.0 - (diff - 3.0) / (DURATION_REJECT_S - 3.0)).max(0.0)
                }
            }
            _ => 0.5,
        };
        put("length", round(length, 2));

        let peer = peer_score(r);
        put("peer", round(peer, 2));
        Ok(100.0 * (0.30 * title + 0.20 * artist + 0.10 * mix + 0.15 * length + 0.15 * fmt + 0.10 * peer))
    })();

    let (score, reject) = match result {
        Ok(score) => (round(score, 1), None),
        Err(why) => (0.0, Some(why)),
    };
    Scored {
        response: r,
        file: f,
        ext,
        score,
        reject,
        detail,
    }
}

/// All audio files, best first; rejected ones at the end with their reason.
pub fn rank<'a>(want: &Want, responses: &'a [SearchResponse], formats: &Formats) -> Vec<Scored<'a>> {
    let mut out: Vec<Scored> = responses
        .iter()
        .flat_map(|r| r.files.iter().map(move |f| (r, f)))
        .filter(|(_, f)| AUDIO_EXTS.contains(&file_ext(f).as_str()))
        .map(|(r, f)| score_file(want, r, f, formats))
        .collect();
    // accepted before rejected, then by score; a stable sort keeps ties in search order
    out.sort_by(|a, b| (b.ok(), b.score).partial_cmp(&(a.ok(), a.score)).unwrap());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Why `file` is rejected for this track; `None` if it's accepted.
    fn reject(artist: &str, title: &str, file: &str) -> Option<String> {
        let want = Want {
            artist: artist.into(),
            title: title.into(),
            mix: None,
            duration_s: Some(300.0),
        };
        let response = SearchResponse {
            files: vec![SearchFile {
                filename: format!("@@x\\Music\\{file}.flac"),
                length: Some(300),
                ..Default::default()
            }],
            ..Default::default()
        };
        score_file(&want, &response, &response.files[0], &Formats::default()).reject
    }

    #[test]
    fn mix_words_in_the_wanted_names_are_no_mix() {
        for (artist, title, file) in [
            ("Basic Channel", "Quadrant Dub", "Basic Channel - Quadrant Dub"),
            ("Basic Channel", "Quadrant Dub", "02 - Quadrant Dub (Original Mix)"),
            ("Edit Select", "Asperity", "Edit Select - Asperity"),
            ("Dub Pistols & Kesta", "Mucky Weekend", "Dub Pistols - Mucky Weekend"),
            ("Artist", "The Flip", "Artist - The Flip"),
            (
                "Lindqvist",
                "Slowburn (Radio Edit)",
                "Mara Lindqvist - Slowburn (Radio Edit)",
            ),
        ] {
            let folder = format!("{artist}\\{file}"); // the artist may be only in the folder
            assert_eq!(reject(artist, title, &folder), None, "{artist} - {title}: {file}");
        }
    }

    #[test]
    fn other_mixes_of_such_tracks_are_still_rejected() {
        for (artist, title, file) in [
            (
                "Basic Channel",
                "Quadrant Dub",
                "Basic Channel - Quadrant Dub (Kesta Remix)",
            ),
            (
                "Basic Channel",
                "Quadrant Dub",
                "Basic Channel - Quadrant Dub (Dub Mix)",
            ),
            ("Edit Select", "Asperity", "Edit Select - Asperity (Edit Select Remix)"),
            ("Edit Select", "Asperity", "Edit Select\\Asperity (Edit)"),
            ("Kesta", "Lowfield", "Kesta - Lowfield (Dub)"),
        ] {
            let why = reject(artist, title, file).unwrap_or_default();
            assert!(why.contains("remix/edit"), "{artist} - {title}: {file}: {why:?}");
        }
    }
}
