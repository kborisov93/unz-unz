"""An index of the audio files you already have (the library plus extra scan folders).

Used to skip tracks that are already in the collection and to record what an
imported file actually is (codec, bit depth, sample rate, tags).
"""

from __future__ import annotations

import json
import logging
import os
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

import mutagen
from mutagen.id3 import ID3
from rapidfuzz import fuzz, process
from sqlalchemy import delete, func, select
from sqlalchemy.orm import Session

from unz.db import Database
from unz.matcher import NEUTRAL_MIX
from unz.models import LibraryFile, utcnow
from unz.normalize import fold, parse, track_key

log = logging.getLogger(__name__)

AUDIO_SUFFIXES = {".flac", ".aiff", ".aif", ".wav", ".m4a", ".mp3", ".ogg", ".opus", ".wv", ".ape", ".alac"}
ID3_NAMES = {
    "TPE1": "artist", "TIT2": "title", "TALB": "album", "TPE2": "albumartist", "TCON": "genre",
    "TDRC": "date", "TPUB": "organization", "TKEY": "initialkey", "TBPM": "bpm", "TRCK": "tracknumber",
    "TSRC": "isrc", "COMM": "comment",
}
MAX_TAG_LEN = 500


@dataclass
class AudioInfo:
    codec: str
    duration_s: float | None = None
    bitrate: int | None = None  # kbps
    bit_depth: int | None = None
    sample_rate: int | None = None
    size: int = 0
    tags: dict[str, str] = field(default_factory=dict)

    @property
    def artist(self) -> str | None:
        return self.tags.get("artist") or self.tags.get("albumartist")

    @property
    def title(self) -> str | None:
        return self.tags.get("title")


def _tag_text(value: Any) -> str:
    if isinstance(value, list):
        value = "; ".join(str(v) for v in value)
    return str(value)[:MAX_TAG_LEN]


def _read_tags(f: Any) -> dict[str, str]:
    tags = getattr(f, "tags", None)
    if not tags:
        return {}
    out: dict[str, str] = {}
    if isinstance(tags, ID3):  # AIFF/WAV (and MP3 opened without easy=True)
        for frame in tags.values():
            fid = frame.FrameID
            if fid == "TXXX":
                out[frame.desc.lower()] = _tag_text(frame.text)
            elif fid in ID3_NAMES and ID3_NAMES[fid] not in out:
                out[ID3_NAMES[fid]] = _tag_text(getattr(frame, "text", ""))
        return out
    try:
        items = list(tags.items())
    except Exception:  # noqa: BLE001 - odd tag containers
        return {}
    for k, v in items:
        if isinstance(v, (bytes, bytearray)) or k.lower().startswith(("metadata_block_picture", "covr", "apic")):
            continue
        out[str(k).lower()] = _tag_text(v)
    return out


def read_audio(path: Path) -> AudioInfo | None:
    """Codec, technical details and tags of an audio file; None if mutagen can't read it."""
    try:
        f = mutagen.File(path, easy=True)
    except Exception as e:  # noqa: BLE001 - broken files must not stop a scan
        log.debug("unreadable %s: %s", path, e)
        return None
    ext = path.suffix.lower().lstrip(".")
    if f is None:
        return None
    info = f.info
    codec = {"aif": "aiff"}.get(ext, ext)
    if ext == "m4a":
        codec = "alac" if "alac" in str(getattr(info, "codec", "")).lower() else "aac"
    bitrate = getattr(info, "bitrate", None)
    return AudioInfo(
        codec=codec,
        duration_s=round(info.length, 2) if getattr(info, "length", None) else None,
        bitrate=round(bitrate / 1000) if bitrate else None,
        bit_depth=getattr(info, "bits_per_sample", None) or None,
        sample_rate=getattr(info, "sample_rate", None) or None,
        size=path.stat().st_size,
        tags=_read_tags(f),
    )


def key_for(path: Path, info: AudioInfo | None) -> tuple[str, str, str | None, str]:
    """(artist, title, mix, key) from the tags, else from the file name."""
    if info and info.artist and info.title:
        p = parse(f"{info.artist} - {info.title}", uploader=info.artist, artist_hint=info.artist)
    else:
        p = parse(path.stem.replace("_", " "))
    return p.artist, p.title, p.mix, p.key


def _upsert(s: Session, path: Path, st: os.stat_result) -> None:
    info = read_audio(path)
    artist, title, mix, key = key_for(path, info)
    row = s.scalar(select(LibraryFile).where(LibraryFile.path == str(path))) or LibraryFile(path=str(path))
    row.key, row.artist, row.title, row.mix = key, artist, title, mix
    row.ext = info.codec if info else path.suffix.lower().lstrip(".")
    row.duration_s = info.duration_s if info else None
    row.bitrate = info.bitrate if info else None
    row.bit_depth = info.bit_depth if info else None
    row.sample_rate = info.sample_rate if info else None
    row.size, row.mtime = st.st_size, st.st_mtime
    row.tags = json.dumps(info.tags) if info else None
    row.scanned_at = utcnow()
    s.add(row)


def add_file(s: Session, path: Path) -> None:
    """Index one file right away (after an import)."""
    path = path.resolve()
    _upsert(s, path, path.stat())


@dataclass
class ScanResult:
    files: int = 0
    added: int = 0
    updated: int = 0
    removed: int = 0
    missing_dirs: list[str] = field(default_factory=list)


def scan(db: Database, dirs: list[Path], batch: int = 200) -> ScanResult:
    """Walk the folders, (re)reading only new or changed files; forget files that are gone."""
    res = ScanResult()
    with db.session() as s:
        known = {p: (size, mtime) for p, size, mtime in s.execute(select(LibraryFile.path, LibraryFile.size, LibraryFile.mtime))}
    seen: set[str] = set()
    todo: list[tuple[Path, os.stat_result, bool]] = []

    def flush() -> None:
        with db.session() as s:
            for path, st, _ in todo:
                _upsert(s, path, st)
        todo.clear()

    roots: list[Path] = []
    for d in dirs:
        root = Path(d).expanduser().resolve()
        if not root.is_dir():
            res.missing_dirs.append(str(d))
            continue
        if any(root == r or root.is_relative_to(r) for r in roots):
            continue
        roots.append(root)
        for dirpath, dirnames, filenames in os.walk(root):
            dirnames[:] = [n for n in dirnames if not n.startswith(".")]
            for name in filenames:
                path = Path(dirpath) / name
                if path.suffix.lower() not in AUDIO_SUFFIXES:
                    continue
                key = str(path)
                if key in seen:
                    continue
                try:
                    st = path.stat()
                except OSError:
                    continue
                seen.add(key)
                res.files += 1
                prev = known.get(key)
                if prev is not None and prev == (st.st_size, st.st_mtime):
                    continue
                todo.append((path, st, prev is None))
                if prev is None:
                    res.added += 1
                else:
                    res.updated += 1
                if len(todo) >= batch:
                    flush()
    flush()

    gone = [p for p in known if p not in seen]
    if gone and not res.missing_dirs:  # don't forget a whole folder just because a drive is unmounted
        with db.session() as s:
            for i in range(0, len(gone), 500):
                s.execute(delete(LibraryFile).where(LibraryFile.path.in_(gone[i : i + 500])))
        res.removed = len(gone)
    return res


def generation(s: Session) -> tuple[int, Any]:
    """Changes whenever the index changes; lets callers re-check only when needed."""
    return tuple(s.execute(select(func.count(LibraryFile.id), func.max(LibraryFile.scanned_at))).one())


def _mix_norm(mix: str) -> str:
    return fold(NEUTRAL_MIX.sub(" ", mix or ""))


class LibraryMatcher:
    """Finds a library file for a track: same key, or very close title/artist with the same mix and length."""

    def __init__(self, s: Session):
        rows = s.execute(select(LibraryFile.id, LibraryFile.key, LibraryFile.duration_s, LibraryFile.path)).all()
        self.by_key: dict[str, list[tuple[int, float | None, str]]] = {}
        self.rows: list[tuple[int, str, str, str, float | None, str]] = []
        for rid, key, dur, path in rows:
            self.by_key.setdefault(key, []).append((rid, dur, path))
            artist, title, mix = (key.split("|") + ["", "", ""])[:3]
            self.rows.append((rid, artist, title, _mix_norm(mix), dur, path))
        self.titles = [r[2] for r in self.rows]

    def __len__(self) -> int:
        return len(self.rows)

    def find(self, artist: str, title: str, mix: str | None, duration_s: float | None) -> str | None:
        """Path of the library copy, or None."""
        key = track_key(artist, title, mix)
        for _, dur, path in self.by_key.get(key, []):
            if not (dur and duration_s) or abs(dur - duration_s) <= 20:
                return path
        want_artist, want_title, _ = key.split("|")
        want_mix = _mix_norm(mix or "")
        if not want_title:
            return None
        for _, title_score, i in process.extract_iter(want_title, self.titles, scorer=fuzz.ratio, score_cutoff=90):
            _, a, _, m, dur, path = self.rows[i]
            if m != want_mix or fuzz.token_set_ratio(a, want_artist) < 85:
                continue
            if dur and duration_s:
                if abs(dur - duration_s) <= 5:
                    return path
            elif title_score >= 95:
                return path
        return None
