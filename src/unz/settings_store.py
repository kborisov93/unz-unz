"""Settings edited in the dashboard, stored in the database on top of config.toml / env."""

from __future__ import annotations

import json
from typing import Any

from sqlalchemy import select

from unz.config import Settings
from unz.db import Database
from unz.models import AppSetting

# dotted paths the dashboard may change
EDITABLE = {
    "library_dir",
    "library.scan_dirs",
    "library.skip_existing",
    "library.write_playlists",
    "match.lossless_formats",
    "match.accept_mp3_320",
    "match.accept_mp3_v0",
    "match.auto_threshold",
    "match.review_threshold",
    "bandcamp.cookies_from_browser",
    "worker.sync_paused",
    "worker.downloads_paused",
    # managed slskd: the account entered on the setup page, and generated secrets
    "soulseek.username",
    "soulseek.password",
    "slskd.api_key",
    "slskd.web_password",
}


def _set_path(data: dict[str, Any], path: str, value: Any) -> None:
    *parents, leaf = path.split(".")
    for p in parents:
        data = data.setdefault(p, {})
    data[leaf] = value


def effective(db: Database, base: Settings) -> Settings:
    """config.toml/env settings with dashboard overrides applied."""
    with db.session() as s:
        rows = {r.key: json.loads(r.value) for r in s.scalars(select(AppSetting)) if r.key in EDITABLE}
    if not rows:
        return base
    data = base.model_dump()
    for key, value in rows.items():
        _set_path(data, key, value)
    return Settings(**data)


def save(db: Database, values: dict[str, Any]) -> None:
    with db.session() as s:
        for key, value in values.items():
            if key not in EDITABLE:
                raise KeyError(key)
            row = s.get(AppSetting, key)
            encoded = json.dumps(value, default=str)
            if row is None:
                s.add(AppSetting(key=key, value=encoded))
            else:
                row.value = encoded
