"""Move finished downloads into the library and tag them."""

from __future__ import annotations

import logging
import re
import shutil
from pathlib import Path

import mutagen
from mutagen.flac import FLAC
from mutagen.id3 import COMM, ID3, TIT2, TPE1, TXXX, ID3NoHeaderError
from mutagen.mp3 import MP3

log = logging.getLogger(__name__)

UNSAFE = re.compile(r'[<>:"/\\|?*\x00-\x1f]')


def remote_parts(remote_filename: str) -> tuple[str, str]:
    """('parent folder', 'file name') of a Soulseek path like '@@abc\\Music\\Album\\01 x.flac'."""
    parts = remote_filename.replace("\\", "/").split("/")
    return (parts[-2] if len(parts) > 1 else ""), parts[-1]


def find_download(downloads_dir: Path, remote_filename: str, size: int | None = None) -> Path | None:
    """slskd saves to <downloads>/<remote parent folder>/<file name>; fall back to a search by name."""
    parent, name = remote_parts(remote_filename)
    direct = downloads_dir / parent / name
    if direct.is_file():
        return direct
    matches = [p for p in downloads_dir.rglob(name) if p.is_file()]
    if size:
        sized = [p for p in matches if p.stat().st_size == size]
        matches = sized or matches
    return max(matches, key=lambda p: p.stat().st_mtime) if matches else None


def library_name(artist: str, title: str, mix: str | None, ext: str) -> str:
    base = f"{artist} - {title}" + (f" ({mix})" if mix else "")
    base = UNSAFE.sub("-", base)
    base = re.sub(r"\s+", " ", base).strip(" .")[:180]
    return f"{base}.{ext.lower().lstrip('.')}"


def unique_path(path: Path) -> Path:
    if not path.exists():
        return path
    for i in range(2, 1000):
        candidate = path.with_name(f"{path.stem} ({i}){path.suffix}")
        if not candidate.exists():
            return candidate
    raise FileExistsError(path)


def write_tags(path: Path, *, artist: str, title: str, mix: str | None, source_urls: list[str], track_id: int) -> None:
    """Keep the file's own tags; fill in artist/title only when missing; always record where it came from."""
    full_title = f"{title} ({mix})" if mix else title
    source = " ".join(source_urls)
    try:
        if path.suffix.lower() == ".flac":
            f = FLAC(path)
            if not f.get("artist"):
                f["artist"] = artist
            if not f.get("title"):
                f["title"] = full_title
            f["unz_source"] = source
            f["unz_track_id"] = str(track_id)
            if not f.get("comment"):
                f["comment"] = source
            f.save()
        elif path.suffix.lower() == ".mp3":
            try:
                tags = ID3(path)
            except ID3NoHeaderError:
                MP3(path).add_tags()
                tags = ID3(path)
            if not tags.getall("TPE1"):
                tags.add(TPE1(encoding=3, text=artist))
            if not tags.getall("TIT2"):
                tags.add(TIT2(encoding=3, text=full_title))
            tags.add(TXXX(encoding=3, desc="UNZ_SOURCE", text=source))
            tags.add(TXXX(encoding=3, desc="UNZ_TRACK_ID", text=str(track_id)))
            if not tags.getall("COMM"):
                tags.add(COMM(encoding=3, lang="eng", desc="", text=source))
            tags.save(path)
        else:  # aiff/wav: best effort through mutagen's generic interface
            f = mutagen.File(path, easy=True)
            if f is not None and f.tags is not None:
                if not f.tags.get("artist"):
                    f.tags["artist"] = artist
                if not f.tags.get("title"):
                    f.tags["title"] = full_title
                f.save()
    except Exception as e:  # a tagging problem must not lose the file
        log.warning("could not tag %s: %s", path, e)


def import_file(
    src: Path,
    library_dir: Path,
    *,
    artist: str,
    title: str,
    mix: str | None,
    source_urls: list[str],
    track_id: int,
) -> Path:
    library_dir.mkdir(parents=True, exist_ok=True)
    dest = unique_path(library_dir / library_name(artist, title, mix, src.suffix))
    shutil.move(src, dest)
    try:  # tidy the per-folder directory slskd created
        src.parent.rmdir()
    except OSError:
        pass
    write_tags(dest, artist=artist, title=title, mix=mix, source_urls=source_urls, track_id=track_id)
    return dest
