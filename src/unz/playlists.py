"""One .m3u8 playlist per source, in the source's order, for Rekordbox or any player.

Rekordbox: File > Import > Import Playlist, or drag the .m3u8 into the tree.
"""

from __future__ import annotations

import logging
import os
import re
from pathlib import Path

from sqlalchemy import select

from unz.db import Database
from unz.models import Source

log = logging.getLogger(__name__)

UNSAFE = re.compile(r'[<>:"/\\|?*\x00-\x1f]')
PLAYLIST_DIR = "_playlists"


def playlist_path(library_dir: Path, source: Source) -> Path:
    name = UNSAFE.sub("-", source.name or f"source {source.id}").strip(" .")[:120] or f"source {source.id}"
    return library_dir / PLAYLIST_DIR / f"{name}.m3u8"


def render(source: Source, out_dir: Path) -> tuple[str, int]:
    """The playlist text (paths relative to out_dir where possible) and its entry count."""
    lines = ["#EXTM3U", f"#PLAYLIST:{source.name or source.url}"]
    items = sorted(
        (i for i in source.items if i.removed_at is None),
        key=lambda i: (i.position if i.position is not None else 1_000_000, i.id),
    )
    seen: set[int] = set()
    n = 0
    for item in items:
        t = item.track
        if t.id in seen or not t.local_path or not Path(t.local_path).is_file():
            continue
        seen.add(t.id)
        path = Path(t.local_path).resolve()
        try:
            ref = os.path.relpath(path, out_dir.resolve())
        except ValueError:  # another drive (Windows)
            ref = str(path)
        dur = int(t.file_duration_s or t.duration_s or -1)
        label = f"{t.artist} - {t.title}" + (f" ({t.mix})" if t.mix else "")
        lines += [f"#EXTINF:{dur},{label}", ref.replace(os.sep, "/")]
        n += 1
    return "\n".join(lines) + "\n", n


def write_all(db: Database, library_dir: Path) -> list[tuple[Path, int]]:
    """(Re)write the playlist of every source; only touches files whose content changed."""
    out = []
    with db.session() as s:
        for src in s.scalars(select(Source).order_by(Source.id)):
            path = playlist_path(library_dir, src)
            text, n = render(src, path.parent)
            if n == 0 and not path.exists():
                continue
            path.parent.mkdir(parents=True, exist_ok=True)
            if not path.exists() or path.read_text(encoding="utf-8") != text:
                path.write_text(text, encoding="utf-8")
                log.info("playlist %s: %d tracks", path.name, n)
            out.append((path, n))
    return out


