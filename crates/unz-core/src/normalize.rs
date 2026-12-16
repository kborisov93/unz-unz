//! Turns messy upload titles into (artist, title, mix).
//!
//! Built against real SoundCloud/YouTube titles such as
//!   "Premiere: A1 - Mira Kaan & Tomo Rell - Undertow [FRST007]"
//!   "[FREE DOWNLOAD] Velka Orbit - Glass Hours (HALVARD EDIT)"
//!   "DSKA003 | Dusk Arcade 'Signal' EP [Vinyl / Digital]"
//! Uploads that are clearly DJ sets/mixes or whole releases are flagged via
//! `kind`, so the pipeline does not search Soulseek for them as single tracks.
//!
//! A line-by-line port of the Python `normalize.py`; `tests/normalize_golden.rs`
//! checks that both give identical results on a corpus of 70 titles.

use std::sync::LazyLock;

use regex::{Captures, Regex};
use unicode_normalization::UnicodeNormalization as _;
use unicode_normalization::char::canonical_combining_class;

/// Long techno tracks run 15+ minutes; sets are far longer.
pub const SET_MIN_DURATION_S: f64 = 20.0 * 60.0;

/// Compiles a regex the first time it is used, then reuses it. `LazyLock` is a
/// thread-safe "initialize once" static, like a function-local `static` in C++.
macro_rules! re {
    ($vis:vis $name:ident, $pattern:expr) => {
        $vis static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new(&$pattern).unwrap());
    };
}

pub(crate) const MIX_WORDS: &str =
    r"(?:re-?mix|rmx|edit|mix|bootleg|re-?work|version|vip|dub|re-?fix|flip|remaster(?:ed)?|re-?edit|rework)";

/// Tags that carry no information about the music itself.
const JUNK: &str = concat!(
    r"free\s*(?:dl|d/l|download)|sc\s*cut|snippet|preview|demo|out\s*now|forthcoming.*|contest\s*winner",
    r"|official(?:\s+music)?(?:\s+(?:video|audio|visuali[sz]er|lyric\s+video))?|lyrics?(?:\s+video)?",
    r"|visuali[sz]er|audio|video|hd|hq|4k|clip|vinyl.*|digital|v\d+|premiere|exclusive",
);

const FEAT: &str = r"\s*[\(\[]?\b(?:feat\.?|ft\.?|featuring)\s+[^\)\]]*[\)\]]?";

re!(pub(crate) MIX_RE, format!(r"(?i)\b{MIX_WORDS}\b"));
re!(ORIGINAL_MIX_RE, r"(?i)^\s*original(?:\s+mix)?\s*$");
re!(JUNK_RE, format!(r"(?i)^\s*(?:{JUNK})\s*$"));
re!(JUNK_WORDS_RE, r"(?i)\bfree\s*(?:dl|d/l|download)\b");
re!(TRAILING_JUNK_RE, r"(?i)[\s\-–—|]*\bfree\s*(?:dl|d/l|download)\s*$");
// "Premiere:", "[PREMIERE]", "Some Blog Exclusive:", "X presents:"
re!(
    PREFIX_RE,
    r"(?i)^\s*(?:[^:]{0,30}?\b)?(?:premiere|exclusive|presents)\s*:\s*"
);
// Catalog numbers: FRST013, DSKA003, LBL1273 (strict); Label.300, Label32_1 (loose)
re!(CATALOG_STRICT_RE, r"^[A-Z]{2,}\d{2,}$");
re!(CATALOG_LOOSE_RE, r"^[A-Za-z]+[._-]?\d{2,}(?:[._-]\d+)?$");
// Vinyl side positions and track numbers: "A1", "B2.", "#02"
re!(POSITION_RE, r"^(?:[A-Da-d][1-9]|#?\d{1,2})\.?$");
re!(POSITION_PREFIX_RE, r"^(?:[A-Da-d][1-9]|#\d{1,2})\.\s+");
// " - ", " -- " (some channels write the dash twice), en and em dashes, " // ", " | "
re!(SEPARATOR_RE, r"\s+(?:-{1,3}|[–—])\s+|\s*//\s*|\s+\|\s+|\s+[–—]|[–—]\s+");
re!(
    QUOTED_TITLE_RE,
    r#"(?i)^(?P<artist>[^'‘’"“”]+?)\s+['‘"“](?P<title>[^'‘’"“”]+)['’"”]\s*(?P<rest>(?:EP|LP|single|album)?)\s*$"#
);
re!(RELEASE_RE, r"(?i)\b(?:EP|LP|album)\s*$");
re!(
    SET_WORDS_RE,
    concat!(
        r"(?i)\b(?:live\s+(?:at|@|from)|dj\s*set|opening\s+set|closing\s+set|set\s+@|podcast|radio|guest\s+(?:mix|selections)",
        r"|warm-?up\s+mix|mixtape|chart|session|b2b)\b|\s@\s|\bat\s+\S+\s+w/",
    )
);
re!(pub(crate) FEAT_RE, format!("(?i){FEAT}"));
re!(FEAT_FULL_RE, format!("(?i)^(?:{FEAT})$"));
re!(GROUP_RE, r"\(([^()]*)\)|\[([^\[\]]*)\]");
re!(WORD_RE, r"\w");
re!(NON_WORD_RE, r"[^\w]+|_");
re!(SPACES_RE, r"\s+");
re!(SPACE_CLOSE_RE, r"\s+\)");
re!(OPEN_SPACE_RE, r"\(\s+");

/// What kind of upload this is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Track,
    /// A DJ set or mix: not searched for as a single track.
    Set,
    /// A whole EP/LP.
    Release,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Track => "track",
            Kind::Set => "set",
            Kind::Release => "release",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Parsed {
    pub artist: String,
    pub title: String,
    pub mix: Option<String>,
    pub kind: Kind,
    /// Why `kind` is not `Track`.
    pub reason: Option<String>,
}

impl Parsed {
    pub fn key(&self) -> String {
        track_key(&self.artist, &self.title, self.mix.as_deref())
    }
}

/// Lowercase, strip accents, keep letters/digits (any script) separated by single spaces.
pub fn fold(text: &str) -> String {
    let stripped: String = text.nfkd().filter(|c| canonical_combining_class(*c) == 0).collect();
    let lower = stripped.to_lowercase();
    let spaced = NON_WORD_RE.replace_all(&lower, " ");
    SPACES_RE.replace_all(&spaced, " ").trim().to_string()
}

/// The key that identifies a track across sources: folded `artist|title|mix`,
/// without "feat." parts.
pub fn track_key(artist: &str, title: &str, mix: Option<&str>) -> String {
    [artist, title, mix.unwrap_or("")]
        .map(|part| fold(&FEAT_RE.replace_all(part, "")))
        .join("|")
}

fn clean(text: &str) -> String {
    let text: String = text.nfkc().collect();
    let text = SPACES_RE.replace_all(&text, " ");
    let text = SPACE_CLOSE_RE.replace_all(text.trim(), ")");
    OPEN_SPACE_RE.replace_all(&text, "(").into_owned()
}

/// "N O C T U  R N E" -> "NOCTURNE".
fn unspace(text: String) -> String {
    let tokens: Vec<&str> = text.split_whitespace().collect();
    if tokens.len() >= 4 && tokens.iter().all(|t| t.chars().count() == 1) {
        tokens.concat()
    } else {
        text
    }
}

fn is_mix(text: &str) -> bool {
    MIX_RE.is_match(text) && !ORIGINAL_MIX_RE.is_match(text)
}

/// Removes bracket/paren groups; returns (text, mix). Keeps parens that look
/// like part of the title, e.g. "Silence (Get Out Of Here)".
fn strip_groups(text: &str) -> (String, Option<String>) {
    let mut mix = None;
    let mut text = text.to_string();
    loop {
        // The closure borrows `mix` mutably while replace_all runs; that's
        // allowed because nothing else touches `mix` until it returns.
        let next = GROUP_RE
            .replace_all(&text, |m: &Captures| {
                let bracket = m.get(2).is_some();
                let inner = clean(m.get(1).or(m.get(2)).map_or("", |g| g.as_str()));
                if ORIGINAL_MIX_RE.is_match(&inner) {
                    return " ".to_string();
                }
                if is_mix(&inner) {
                    let inner = clean(&JUNK_WORDS_RE.replace_all(&inner, ""));
                    mix = Some(inner.trim_start_matches(['+', ' ']).trim().to_string());
                    return " ".to_string();
                }
                if bracket {
                    return " ".to_string(); // [..] is almost always a label, catalog number or tag
                }
                if inner.is_empty()
                    || JUNK_RE.is_match(&inner)
                    || CATALOG_LOOSE_RE.is_match(&inner)
                    || FEAT_FULL_RE.is_match(&format!("({inner})"))
                {
                    return " ".to_string();
                }
                m[0].to_string()
            })
            .into_owned();
        if next == text {
            break;
        }
        text = next;
    }
    // an unclosed "(" at the end: "Title (Some Alias aka ..."
    if text.matches('(').count() > text.matches(')').count()
        && let Some(at) = text.rfind('(')
    {
        text.truncate(at);
    }
    (clean(&text), mix)
}

fn segments(text: &str, uploader: &str) -> Vec<String> {
    let mut segs: Vec<String> = SEPARATOR_RE
        .split(text)
        .map(|s| clean(&POSITION_PREFIX_RE.replace(s, "")))
        .filter(|s| !s.is_empty() && WORD_RE.is_match(s) && !POSITION_RE.is_match(s))
        .filter(|s| !CATALOG_STRICT_RE.is_match(s))
        .collect();
    if segs.len() >= 3 {
        segs.retain(|s| !CATALOG_LOOSE_RE.is_match(s));
    }
    if segs.len() >= 3 && !uploader.is_empty() {
        let up = fold(uploader);
        let without: Vec<String> = segs.iter().filter(|s| fold(s) != up).cloned().collect();
        if !without.is_empty() {
            segs = without;
        }
    }
    segs
}

/// Tidies a title tag: drops junk ("[FREE DL]", "(Official Video)", "Premiere:"),
/// catalog numbers and "(Original Mix)", and returns the remix/edit part
/// separately, from "(X Remix)" or "Title - X Remix". Featured artists are
/// dropped too: take them out first with `FEAT_RE` if you want to keep them.
pub fn tidy_title(title: &str) -> (String, Option<String>) {
    let text = PREFIX_RE.replace(&clean(title), "").into_owned();
    let (stripped, mut mix) = strip_groups(&text);
    let text = PREFIX_RE.replace(&stripped, "").into_owned();
    let text = clean(&TRAILING_JUNK_RE.replace(&text, ""));
    let mut text = POSITION_PREFIX_RE.replace(&text, "").into_owned();
    if let Some((head, tail)) = text.rsplit_once(" - ").map(|(h, t)| (h.to_string(), clean(t))) {
        if ORIGINAL_MIX_RE.is_match(&tail) {
            text = head;
        } else if mix.is_none() && is_mix(&tail) {
            mix = Some(tail);
            text = head;
        }
    }
    let text = unspace(clean(&text));
    (non_empty(text).unwrap_or_else(|| clean(title)), mix)
}

/// Returns `Some(text)` unless the text is empty: Python's `x or None`.
fn non_empty(text: String) -> Option<String> {
    if text.is_empty() { None } else { Some(text) }
}

/// Splits an upload title into artist, title and mix.
///
/// `uploader` is the channel/account name, `artist_hint` an artist the source
/// itself named (Bandcamp, YouTube Music), `duration_s` the length if known.
pub fn parse(raw_title: &str, uploader: Option<&str>, artist_hint: Option<&str>, duration_s: Option<f64>) -> Parsed {
    let uploader = clean(uploader.unwrap_or(""));
    let mut artist_hint = artist_hint.unwrap_or("").to_string();
    if artist_hint.is_empty() {
        // YouTube Music's auto-generated channels are "Artist - Topic" and the title is just the track
        if let Some(name) = uploader.strip_suffix(" - Topic") {
            artist_hint = name.to_string();
        }
    }
    let artist_hint = non_empty(clean(&artist_hint).replace('，', ","));

    let mut text = clean(raw_title);
    text = PREFIX_RE.replace(&text, "").into_owned();
    let (stripped, mix) = strip_groups(&text);
    text = PREFIX_RE.replace(&stripped, "").into_owned(); // "[PREMIERE] X" may expose "PREMIERE: x"
    text = clean(&TRAILING_JUNK_RE.replace(&text, ""));
    text = POSITION_PREFIX_RE.replace(&text, "").into_owned();

    let segs = segments(&text, &uploader);
    let mut artist: Option<String> = None;
    let mut title: String;
    let mut rest = String::new();
    if segs.len() >= 2 {
        artist = Some(segs[0].clone());
        title = segs[1..].join(" - ");
    } else {
        title = segs.into_iter().next().unwrap_or(text);
        if let Some(q) = QUOTED_TITLE_RE.captures(&title) {
            artist = Some(q["artist"].to_string());
            rest = q["rest"].to_string();
            title = q["title"].to_string();
        } else if title.matches('_').count() == 1 {
            let (a, t) = title.split_once('_').unwrap();
            artist = Some(a.trim().to_string());
            title = t.trim().to_string();
        }
    }
    let artist = artist
        .and_then(non_empty)
        .or(artist_hint)
        .or_else(|| non_empty(uploader.clone()))
        .unwrap_or_else(|| "Unknown Artist".to_string());

    let title = title.trim_matches([' ', '\'', '‘', '’', '"', '“', '”']);
    let title = unspace(clean(&title.replace('_', " ")));
    let artist = unspace(clean(&artist.replace('_', " ")));

    let duration = duration_s.filter(|d| *d != 0.0); // 0 means "unknown", as in Python
    let (kind, reason) = match duration {
        Some(d) if d >= SET_MIN_DURATION_S => (
            Kind::Set,
            Some(format!(
                "{} min long — probably a mix or set",
                (d / 60.0).floor() as i64
            )),
        ),
        None if SET_WORDS_RE.is_match(raw_title) => (Kind::Set, Some("title looks like a mix or set".into())),
        _ if !rest.is_empty() || RELEASE_RE.is_match(&title) => (
            Kind::Release,
            Some("looks like a whole release (EP/LP), not a single track".into()),
        ),
        _ => (Kind::Track, None),
    };

    Parsed {
        artist: non_empty(artist).unwrap_or_else(|| "Unknown Artist".into()),
        title: non_empty(title).unwrap_or_else(|| clean(raw_title)),
        mix,
        kind,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// (raw, uploader, hint, artist, title, mix): the cases from the Python tests.
    /// Invented artists and titles that mimic real-world upload naming.
    /// raw title, uploader, artist hint, then the expected artist, title, mix
    type Case = (
        &'static str,
        &'static str,
        Option<&'static str>,
        &'static str,
        &'static str,
        Option<&'static str>,
    );

    const CASES: &[Case] = &[
        // a double dash between artist and title: the channel isn't the artist
        (
            "Tomo Rell -- Coldwater Call",
            "acid uploads",
            None,
            "Tomo Rell",
            "Coldwater Call",
            None,
        ),
        (
            "Fen Moss & Orrin Vale -- The Lowfield (Kesta Remix)",
            "acid uploads",
            None,
            "Fen Moss & Orrin Vale",
            "The Lowfield",
            Some("Kesta Remix"),
        ),
        (
            "Premiere: Kesta — Lowfield [FRST013]",
            "Frostline Records",
            Some("Frostline， Kesta "),
            "Kesta",
            "Lowfield",
            None,
        ),
        (
            "Premiere: A1 - Mira Kaan & Tomo Rell - Undertow [FRST007]",
            "drumhaus",
            None,
            "Mira Kaan & Tomo Rell",
            "Undertow",
            None,
        ),
        (
            "[FREE DOWNLOAD] Velka Orbit - Glass Hours (HALVARD EDIT)",
            "HALVARD",
            None,
            "Velka Orbit",
            "Glass Hours",
            Some("HALVARD EDIT"),
        ),
        (
            "Tomo Rell - Coldwater (KESTA Edit) [Free DL]",
            "KESTA",
            None,
            "Tomo Rell",
            "Coldwater",
            Some("KESTA Edit"),
        ),
        (
            "Dusk Arcade - 1996 (Original Mix)[Frostline - FRST001]",
            "Frostline",
            Some("Dusk Arcade"),
            "Dusk Arcade",
            "1996",
            None,
        ),
        (
            "Ilse Varga - Ember - Northdock - NDK1273",
            "Northdock",
            None,
            "Ilse Varga",
            "Ember",
            None,
        ),
        (
            "OP012 // Pell Marrow - Tunneler",
            "Of Courtyards",
            Some("Of Courtyards"),
            "Pell Marrow",
            "Tunneler",
            None,
        ),
        (
            "░ | A1. Sorrel Vane - Something Kind",
            "S P A C E",
            Some("SORREL VANE"),
            "Sorrel Vane",
            "Something Kind",
            None,
        ),
        (
            "Some Blog Exclusive: Wren Avalon - Gatehouse (Ostrava Rave Edit)FREE DL",
            "Some Blog",
            None,
            "Wren Avalon",
            "Gatehouse",
            Some("Ostrava Rave Edit"),
        ),
        (
            "Premiere : Lio Marsh - Universe C (ALTX003)",
            "Deepfield",
            Some("Deepfield"),
            "Lio Marsh",
            "Universe C",
            None,
        ),
        (
            "Rusk Fenner - Frost flow [GRIMOIRE HEAVY EDIT FREE DL]",
            "GRIMOIRE",
            Some("GRIMOIRE"),
            "Rusk Fenner",
            "Frost flow",
            Some("GRIMOIRE HEAVY EDIT"),
        ),
        (
            "Premiere: Nadia Ross ‘Mono’",
            "musicmag",
            Some("Nadia Ross"),
            "Nadia Ross",
            "Mono",
            None,
        ),
        (
            "сутрин/вечер (Fieldwork Remix) [Contest Winner]",
            "Fieldwork",
            Some("Ana Petrova"),
            "Ana Petrova",
            "сутрин/вечер",
            Some("Fieldwork Remix"),
        ),
        (
            "Kai Sato_Moonlit Parade(oren vale Remix)",
            "OREN VALE",
            None,
            "Kai Sato",
            "Moonlit Parade",
            Some("oren vale Remix"),
        ),
        ("N O C T U  R N E (demo)", "ARDEN", None, "ARDEN", "NOCTURNE", None),
        ("Lattice", "Brumal", None, "Brumal", "Lattice", None),
        (
            "Silence ( Get Out Of Here )",
            "Tarn",
            Some("Tarn"),
            "Tarn",
            "Silence (Get Out Of Here)",
            None,
        ),
        (
            "Pulse Tape '98 (Free D/L)",
            "Odo Finch",
            Some("Odo Finch"),
            "Odo Finch",
            "Pulse Tape '98",
            None,
        ),
        // YouTube
        (
            "Cobalt Season",
            "Veil Sato - Topic",
            None,
            "Veil Sato",
            "Cobalt Season",
            None,
        ),
        (
            "Mara Lindqvist - Slowburn (Official Video)",
            "Mara Lindqvist",
            None,
            "Mara Lindqvist",
            "Slowburn",
            None,
        ),
    ];

    #[test]
    fn parses_messy_titles() {
        for &(raw, uploader, hint, artist, title, mix) in CASES {
            let p = parse(raw, Some(uploader), hint, Some(300.0));
            assert_eq!(
                (p.artist.as_str(), p.title.as_str(), p.mix.as_deref(), p.kind),
                (artist, title, mix, Kind::Track),
                "{raw}"
            );
        }
    }

    #[test]
    fn long_uploads_are_sets() {
        let p = parse("Some Short Film", Some("Some Band"), None, Some(1338.0));
        assert_eq!(p.kind, Kind::Set);
        assert!(p.reason.unwrap().contains("22 min"));
    }

    #[test]
    fn set_keywords_used_only_without_duration() {
        assert_eq!(
            parse(
                "Rhea opening set @ Kesselhaus 11.05.2019",
                Some("[кессель]"),
                None,
                None
            )
            .kind,
            Kind::Set
        );
        assert_eq!(
            parse("Fantasy Isle 2014 Warmup Mix", Some("Hardkore"), None, None).kind,
            Kind::Set
        );
    }

    #[test]
    fn release_detection() {
        let p = parse(
            "DSKA003 | Dusk Arcade 'Signal' EP [Vinyl / Digital]",
            Some("Dusk Kuts"),
            None,
            Some(400.0),
        );
        assert_eq!(
            (p.artist.as_str(), p.title.as_str(), p.kind),
            ("Dusk Arcade", "Signal", Kind::Release)
        );
    }

    #[test]
    fn key_is_stable_across_spelling() {
        assert_eq!(
            track_key("Rhäa", "Strobe", None),
            track_key("RHAA", "strobe ", Some(""))
        );
        assert_eq!(track_key("A feat. B", "X", None), track_key("A", "X", None));
        assert_eq!(fold("Ничего_Hello—World"), "ничего hello world");
    }
}
