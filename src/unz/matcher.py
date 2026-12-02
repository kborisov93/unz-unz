"""Build Soulseek queries for a track and score the files that come back.

Scores run 0-100. A file is rejected outright (score 0, with a reason) when:
- its format is below the quality floor (FLAC/lossless, else MP3 >= 320 kbps);
- its title does not match;
- the mix differs (we want "X (Y Remix)", not the original or another remix);
- its length is far from the source's.
Otherwise the score blends title, artist, length, format and peer quality.
"""

from __future__ import annotations

import re
from dataclasses import dataclass, field

from rapidfuzz import fuzz

from unz.normalize import FEAT_RE, MIX_RE, fold
from unz.slskd import SearchFile, SearchResponse

LOSSLESS = {"flac": 1.0, "aiff": 0.95, "aif": 0.95, "wav": 0.9, "alac": 0.9}
AUDIO = {*LOSSLESS, "mp3", "m4a", "aac", "ogg", "opus", "wma", "ape", "wv"}
MP3_MIN_KBPS = 315  # 320 CBR, allowing for slightly-off reporting
NEUTRAL_MIX = re.compile(r"\b(?:original|extended|club|main|album|full\s*length)\s*(?:mix|version|edit)?\b", re.I)
SOFT_MIX = re.compile(r"\b(?:radio\s+edit|short\s+edit|clean)\b", re.I)
UNKNOWN_ARTISTS = {"unknown artist", "unknown", "va", "various artists", "various", "untitled"}
LEADING_NUM = re.compile(r"^(?:[a-d]?\d{1,4}|cd\d+)[\s._-]+", re.I)
DURATION_REJECT_S = 20
BRACKETS_RE = re.compile(r"\s*[\(\[][^)\]]*[\)\]]")


@dataclass
class Want:
    artist: str
    title: str
    mix: str | None = None
    duration_s: float | None = None


@dataclass
class Scored:
    response: SearchResponse
    file: SearchFile
    ext: str
    score: float
    reject: str | None = None
    detail: dict[str, float | str] = field(default_factory=dict)

    @property
    def ok(self) -> bool:
        return self.reject is None


def file_ext(f: SearchFile) -> str:
    ext = (f.extension or "").lower().lstrip(".")
    if not ext and "." in f.filename:
        ext = f.filename.rsplit(".", 1)[-1].lower()
    return ext


def _tokens(text: str) -> list[str]:
    return fold(text).split()


def build_queries(want: Want, override: str | None = None) -> list[str]:
    """Most to least specific. Soulseek matches files containing all words."""
    if override:
        return [override]
    artist = "" if fold(want.artist) in UNKNOWN_ARTISTS else FEAT_RE.sub("", want.artist)
    title = FEAT_RE.sub("", want.title)
    mix_words = [t for t in _tokens(want.mix or "") if not MIX_RE.fullmatch(t)]  # "Kesta Edit" -> "kesta"

    def q(*parts: str) -> str:
        seen: list[str] = []
        for p in parts:
            for t in _tokens(p):
                if t not in seen:
                    seen.append(t)
        return " ".join(seen)

    queries = []
    if want.mix:
        queries.append(q(artist, title, " ".join(mix_words)))
    queries.append(q(artist, title))
    bare = BRACKETS_RE.sub("", title).strip()  # "Lowlight (Frostline)" -> "Lowlight"
    if artist and bare and bare != title:
        queries.append(q(artist, bare))
    if artist and len(fold(title)) >= 6:
        queries.append(q(title, " ".join(mix_words)) if want.mix else q(title))
    out: list[str] = []
    for x in queries:
        if x and x not in out:
            out.append(x)
    return out


def _format_score(f: SearchFile, ext: str, allow_v0: bool = False) -> tuple[float, str | None]:
    if ext in LOSSLESS:
        return LOSSLESS[ext], None
    if ext == "mp3":
        if (f.bit_rate or 0) >= MP3_MIN_KBPS and not f.is_variable_bit_rate:
            return 0.8, None
        if allow_v0 and (f.bit_rate or 0) >= 240 and f.is_variable_bit_rate:  # V0
            return 0.7, None
        return 0.0, f"mp3 {f.bit_rate or '?'} kbps is below 320"
    return 0.0, f"{ext or 'unknown'} format not accepted"


def _peer_score(r: SearchResponse) -> float:
    slot = 0.5 if r.has_free_upload_slot else 0.0
    queue = 0.3 / (1 + r.queue_length / 5)
    speed = 0.2 * min(r.upload_speed / 1_000_000, 1.0)
    return slot + queue + speed


def _mix_check(want: Want, name: str) -> tuple[float, str | None]:
    """name is the folded file name (no folder)."""
    if want.mix:
        mix_words = [t for t in _tokens(want.mix) if not MIX_RE.fullmatch(t)]
        if not mix_words:  # e.g. mix == "Remix" -> just require some mix word
            return (1.0, None) if MIX_RE.search(name) else (0.0, "not the wanted mix")
        hit = fuzz.token_set_ratio(" ".join(mix_words), name)
        return (hit / 100, None) if hit >= 80 else (0.0, f"mix '{want.mix}' not in file name")
    stripped = NEUTRAL_MIX.sub(" ", name)
    if MIX_RE.search(stripped):
        return 0.0, "file is a remix/edit, the original was wanted"
    if SOFT_MIX.search(name):
        return 0.6, None
    return 1.0, None


def score_file(want: Want, r: SearchResponse, f: SearchFile, allow_v0: bool = False) -> Scored:
    ext = file_ext(f)
    path = f.filename.replace("\\", "/")
    parts = path.split("/")
    base = parts[-1].rsplit(".", 1)[0] if "." in parts[-1] else parts[-1]
    folder = parts[-2] if len(parts) > 1 else ""
    name = fold(LEADING_NUM.sub("", base.replace("_", " ")))
    folder_f = fold(folder.replace("_", " "))
    detail: dict[str, float | str] = {}

    def reject(reason: str) -> Scored:
        return Scored(r, f, ext, 0.0, reason, detail)

    fmt, why = _format_score(f, ext, allow_v0)
    detail["format"] = round(fmt, 2)
    if why:
        return reject(why)

    title_f = fold(FEAT_RE.sub("", want.title))
    title = fuzz.token_set_ratio(title_f, name) / 100
    bare = fold(BRACKETS_RE.sub("", FEAT_RE.sub("", want.title)))
    if bare and bare != title_f:  # "Lowlight (Frostline)": the parenthesis is often a label, not the title
        title = max(title, 0.95 * fuzz.token_set_ratio(bare, name) / 100)
    detail["title"] = round(title, 2)
    if title < 0.8:
        return reject("title does not match")

    if fold(want.artist) in UNKNOWN_ARTISTS:
        artist = 0.5
    else:
        artist_f = fold(FEAT_RE.sub("", want.artist))
        artist = max(fuzz.token_set_ratio(artist_f, name), fuzz.token_set_ratio(artist_f, f"{folder_f} {name}") * 0.9)
        artist = artist / 100
    detail["artist"] = round(artist, 2)
    if artist < 0.6:
        return reject("artist does not match")

    mix, why = _mix_check(want, name)
    detail["mix"] = round(mix, 2)
    if why:
        return reject(why)

    if want.duration_s and f.length:
        diff = abs(f.length - want.duration_s)
        detail["length_diff_s"] = round(diff, 1)
        if diff > DURATION_REJECT_S:
            return reject(f"length differs by {int(diff)}s")
        length = 1.0 if diff <= 3 else max(0.0, 1 - (diff - 3) / (DURATION_REJECT_S - 3))
    else:
        length = 0.5
    detail["length"] = round(length, 2)

    peer = _peer_score(r)
    detail["peer"] = round(peer, 2)
    score = 100 * (0.30 * title + 0.20 * artist + 0.10 * mix + 0.15 * length + 0.15 * fmt + 0.10 * peer)
    return Scored(r, f, ext, round(score, 1), None, detail)


def rank(want: Want, responses: list[SearchResponse], allow_v0: bool = False) -> list[Scored]:
    """All audio files, best first; rejected ones at the end with their reason."""
    out = [score_file(want, r, f, allow_v0) for r in responses for f in r.files if file_ext(f) in AUDIO]
    out.sort(key=lambda s: (s.ok, s.score), reverse=True)
    return out
