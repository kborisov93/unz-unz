"""Turn messy upload titles into (artist, title, mix).

Built against real SoundCloud/YouTube titles such as
  "Premiere: A1 - Mira Kaan & Tomo Rell - Undertow [FRST007]"
  "[FREE DOWNLOAD] Velka Orbit - Glass Hours (HALVARD EDIT)"
  "DSKA003 | Dusk Arcade 'Signal' EP [Vinyl / Digital]"
Uploads that are clearly DJ sets/mixes or whole releases are flagged via `kind`
so the pipeline does not search Soulseek for them as single tracks.
"""

from __future__ import annotations

import re
import unicodedata
from dataclasses import dataclass

SET_MIN_DURATION_S = 20 * 60  # long techno tracks run 15+ min; sets are far longer

MIX_WORDS = r"(?:re-?mix|rmx|edit|mix|bootleg|re-?work|version|vip|dub|re-?fix|flip|remaster(?:ed)?|re-?edit|rework)"
MIX_RE = re.compile(rf"\b{MIX_WORDS}\b", re.I)
ORIGINAL_MIX_RE = re.compile(r"^\s*original(?:\s+mix)?\s*$", re.I)

# Tags that carry no information about the music itself.
JUNK = (
    r"free\s*(?:dl|d/l|download)|sc\s*cut|snippet|preview|demo|out\s*now|forthcoming.*|contest\s*winner"
    r"|official(?:\s+music)?(?:\s+(?:video|audio|visuali[sz]er|lyric\s+video))?|lyrics?(?:\s+video)?"
    r"|visuali[sz]er|audio|video|hd|hq|4k|clip|vinyl.*|digital|v\d+|premiere|exclusive"
)
JUNK_RE = re.compile(rf"^\s*(?:{JUNK})\s*$", re.I)
JUNK_WORDS_RE = re.compile(r"\bfree\s*(?:dl|d/l|download)\b", re.I)
TRAILING_JUNK_RE = re.compile(r"[\s\-–—|]*\bfree\s*(?:dl|d/l|download)\s*$", re.I)

# "Premiere:", "[PREMIERE]", "Some Blog Exclusive:", "X presents:"
PREFIX_RE = re.compile(r"^\s*(?:[^:]{0,30}?\b)?(?:premiere|exclusive|presents)\s*:\s*", re.I)

# Catalog numbers: FRST013, DSKA003, LBL1273 (strict); Label.300, Label32_1 (loose)
CATALOG_STRICT_RE = re.compile(r"^[A-Z]{2,}\d{2,}$")
CATALOG_LOOSE_RE = re.compile(r"^[A-Za-z]+[._-]?\d{2,}(?:[._-]\d+)?$")
# Vinyl side positions and track numbers: "A1", "B2.", "#02"
POSITION_RE = re.compile(r"^(?:[A-Da-d][1-9]|#?\d{1,2})\.?$")
POSITION_PREFIX_RE = re.compile(r"^(?:[A-Da-d][1-9]|#\d{1,2})\.\s+")

SEPARATOR_RE = re.compile(r"\s+[-–—]\s+|\s*//\s*|\s+\|\s+|\s+[–—]|[–—]\s+")
QUOTED_TITLE_RE = re.compile(r"^(?P<artist>[^'‘’\"“”]+?)\s+['‘\"“](?P<title>[^'‘’\"“”]+)['’\"”]\s*(?P<rest>(?:EP|LP|single|album)?)\s*$", re.I)
RELEASE_RE = re.compile(r"\b(?:EP|LP|album)\s*$", re.I)
SET_WORDS_RE = re.compile(
    r"\b(?:live\s+(?:at|@|from)|dj\s*set|opening\s+set|closing\s+set|set\s+@|podcast|radio|guest\s+(?:mix|selections)"
    r"|warm-?up\s+mix|mixtape|chart|session|b2b)\b|\s@\s|\bat\s+\S+\s+w/",
    re.I,
)
FEAT_RE = re.compile(r"\s*[\(\[]?\b(?:feat\.?|ft\.?|featuring)\s+[^\)\]]*[\)\]]?", re.I)
GROUP_RE = re.compile(r"\(([^()]*)\)|\[([^\[\]]*)\]")


@dataclass(frozen=True)
class Parsed:
    artist: str
    title: str
    mix: str | None = None
    kind: str = "track"  # track | set | release
    reason: str | None = None  # why kind is not "track"

    @property
    def key(self) -> str:
        return track_key(self.artist, self.title, self.mix)


def fold(text: str) -> str:
    """Lowercase, strip accents, keep letters/digits (any script) separated by single spaces."""
    text = unicodedata.normalize("NFKD", text)
    text = "".join(c for c in text if not unicodedata.combining(c)).lower()
    text = re.sub(r"[^\w]+|_", " ", text)
    return re.sub(r"\s+", " ", text).strip()


def track_key(artist: str, title: str, mix: str | None) -> str:
    return "|".join(fold(FEAT_RE.sub("", x or "")) for x in (artist, title, mix))


def _clean(text: str) -> str:
    text = unicodedata.normalize("NFKC", text)
    text = re.sub(r"\s+", " ", text).strip()
    return re.sub(r"\(\s+", "(", re.sub(r"\s+\)", ")", text))


def _unspace(text: str) -> str:
    """'N O C T U  R N E' -> 'NOCTURNE'."""
    tokens = text.split()
    if len(tokens) >= 4 and all(len(t) == 1 for t in tokens):
        return "".join(tokens)
    return text


def _is_mix(text: str) -> bool:
    return bool(MIX_RE.search(text)) and not ORIGINAL_MIX_RE.match(text)


def _strip_groups(text: str) -> tuple[str, str | None]:
    """Remove bracket/paren groups; return (text, mix). Keeps parens that look like part of the title."""
    mix: str | None = None

    def repl(m: re.Match[str]) -> str:
        nonlocal mix
        paren, bracket = m.group(1), m.group(2)
        inner = _clean(paren if paren is not None else bracket)
        if ORIGINAL_MIX_RE.match(inner):
            return " "
        if _is_mix(inner):
            inner = _clean(JUNK_WORDS_RE.sub("", inner))
            mix = inner.lstrip("+ ").strip()
            return " "
        if bracket is not None:  # [..] is almost always label/catalog/tag
            return " "
        if not inner or JUNK_RE.match(inner) or CATALOG_LOOSE_RE.match(inner) or FEAT_RE.fullmatch(f"({inner})"):
            return " "
        return m.group(0)

    prev = None
    while prev != text:
        prev, text = text, GROUP_RE.sub(repl, text)
    # an unclosed "(" at the end: "Title (Some Alias aka ..."
    if text.count("(") > text.count(")"):
        text = text[: text.rfind("(")]
    return _clean(text), mix


def _segments(text: str, uploader: str | None) -> list[str]:
    segs = [_clean(POSITION_PREFIX_RE.sub("", s)) for s in SEPARATOR_RE.split(text)]
    segs = [s for s in segs if s and re.search(r"\w", s) and not POSITION_RE.match(s)]
    segs = [s for s in segs if not CATALOG_STRICT_RE.match(s)]
    if len(segs) >= 3:
        segs = [s for s in segs if not CATALOG_LOOSE_RE.match(s)]
    if len(segs) >= 3 and uploader:
        up = fold(uploader)
        segs = [s for s in segs if fold(s) != up] or segs
    return segs


def parse(
    raw_title: str,
    *,
    uploader: str | None = None,
    artist_hint: str | None = None,
    duration_s: float | None = None,
) -> Parsed:
    uploader = _clean(uploader or "")
    if uploader.endswith(" - Topic"):  # YouTube Music auto-generated channel: title is just the track
        artist_hint = artist_hint or uploader[: -len(" - Topic")]
    artist_hint = _clean(artist_hint or "").replace("，", ",") or None

    text = _clean(raw_title)
    text = PREFIX_RE.sub("", text)
    text, mix = _strip_groups(text)
    text = PREFIX_RE.sub("", text)  # "[PREMIERE] X" leaves "X" — but "PREMIERE: x" may now be exposed
    text = _clean(TRAILING_JUNK_RE.sub("", text))
    text = POSITION_PREFIX_RE.sub("", text)

    segs = _segments(text, uploader)
    artist: str | None = None
    title: str
    rest = ""
    if len(segs) >= 2:
        artist, title = segs[0], " - ".join(segs[1:])
    else:
        title = segs[0] if segs else text
        q = QUOTED_TITLE_RE.match(title)
        if q:
            artist, title, rest = q.group("artist"), q.group("title"), q.group("rest")
        elif title.count("_") == 1:  # "Artist Name_Track Name"
            artist, title = (p.strip() for p in title.split("_"))
    if not artist:
        artist = artist_hint or uploader or "Unknown Artist"

    title = title.strip(" '‘’\"“”")
    title = _unspace(_clean(title.replace("_", " ")))
    artist = _unspace(_clean(artist.replace("_", " ")))

    kind, reason = "track", None
    if duration_s and duration_s >= SET_MIN_DURATION_S:
        kind, reason = "set", f"{int(duration_s // 60)} min long — probably a mix or set"
    elif not duration_s and SET_WORDS_RE.search(raw_title):
        kind, reason = "set", "title looks like a mix or set"
    elif rest or RELEASE_RE.search(title):
        kind, reason = "release", "looks like a whole release (EP/LP), not a single track"

    return Parsed(artist=artist or "Unknown Artist", title=title or _clean(raw_title), mix=mix, kind=kind, reason=reason)
