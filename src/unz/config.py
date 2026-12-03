"""Settings, highest priority first: UNZ_* env vars, .env, config.toml (or $UNZ_CONFIG)."""

from __future__ import annotations

import os
from functools import lru_cache
from pathlib import Path
from typing import Literal

from pydantic import BaseModel
from pydantic_settings import (
    BaseSettings,
    PydanticBaseSettingsSource,
    SettingsConfigDict,
    TomlConfigSettingsSource,
)


def config_path() -> Path:
    return Path(os.environ.get("UNZ_CONFIG", "config.toml"))


class SlskdSettings(BaseModel):
    url: str = "http://localhost:5030"
    api_key: str = ""  # generated on first start when unz runs slskd itself
    downloads_dir: Path = Path("data/slskd/downloads")
    # auto: use the slskd at `url` if one is running (e.g. Docker), else download and run it ourselves
    # managed: always run it ourselves; external: never (it must already be running)
    mode: Literal["auto", "managed", "external"] = "auto"
    app_dir: Path = Path("data/slskd")  # the managed slskd's state; downloads land in <app_dir>/downloads
    version: str = "0.26.2"  # slskd release the managed mode downloads
    listen_port: int = 2234  # Soulseek port peers connect to; avoid Windows-reserved 50000-50459
    web_password: str = ""  # managed slskd's own web UI (user "slskd"); generated


class SoulseekSettings(BaseModel):
    """The Soulseek account the managed slskd logs in with (a free name is registered on first login)."""

    username: str = ""
    password: str = ""


class SearchSettings(BaseModel):
    timeout_s: int = 15
    response_limit: int = 100
    file_limit: int = 10000
    min_gap_s: float = 10
    daily_cap: int = 300


class MatchSettings(BaseModel):
    auto_threshold: float = 85  # download without asking at or above this score
    review_threshold: float = 60  # between this and auto: wait for a pick in the dashboard
    # lossless formats to accept; all count the same. Rekordbox plays flac, aiff, wav and alac (.m4a);
    # it cannot play ape or wv, so they are off by default
    lossless_formats: list[str] = ["flac", "aiff", "wav", "alac"]
    accept_mp3_320: bool = True  # fallback when no lossless copy is found
    accept_mp3_v0: bool = False  # also take VBR V0 MP3s (~245-290 kbps)
    keep_candidates: int = 25  # acceptable files stored per track
    keep_near_misses: int = 15  # rejected files stored per track, shown on the review page
    retry_days: list[int] = [1, 3, 7, 14, 30]  # back-off between searches for tracks not found


class DownloadSettings(BaseModel):
    max_active: int = 3  # concurrent downloads
    queue_timeout_min: int = 60  # give up on a peer that keeps us queued this long
    stall_timeout_min: int = 15  # give up on a transfer that stops moving


class WorkerSettings(BaseModel):
    sync_interval_min: int = 360  # re-read sources every N minutes
    tick_s: float = 10  # how often the worker checks downloads / starts work
    sync_paused: bool = False  # stop re-reading sources ("Sync now" still works)
    downloads_paused: bool = False  # no new searches or downloads (running ones still finish and import)


class LibrarySettings(BaseModel):
    # also look in these folders for tracks you already have (e.g. your existing collection)
    scan_dirs: list[Path] = []
    skip_existing: bool = True  # don't search/download tracks already found in the library or scan_dirs
    write_playlists: bool = True  # write one .m3u8 per source into <library>/_playlists
    rescan_min: int = 60  # the worker re-indexes changed files this often

    def dirs(self, library_dir: Path) -> list[Path]:
        return [library_dir, *self.scan_dirs]


class BandcampSettings(BaseModel):
    # Netscape cookies.txt exported from a browser where bandcamp.com opens normally
    cookies_file: Path | None = None
    # or read the browser profile directly, yt-dlp style: "firefox" or "firefox:/path/to/profile"
    cookies_from_browser: str | None = None
    # the browser's User-Agent; the challenge cookie may be tied to it
    user_agent: str | None = None


class Settings(BaseSettings):
    model_config = SettingsConfigDict(
        env_prefix="UNZ_", env_nested_delimiter="__", env_file=".env", extra="ignore"
    )

    db_path: Path = Path("data/unz.db")
    library_dir: Path = Path("data/library")
    slskd: SlskdSettings = SlskdSettings()
    soulseek: SoulseekSettings = SoulseekSettings()
    search: SearchSettings = SearchSettings()
    match: MatchSettings = MatchSettings()
    download: DownloadSettings = DownloadSettings()
    worker: WorkerSettings = WorkerSettings()
    library: LibrarySettings = LibrarySettings()
    bandcamp: BandcampSettings = BandcampSettings()

    @classmethod
    def settings_customise_sources(
        cls,
        settings_cls: type[BaseSettings],
        init_settings: PydanticBaseSettingsSource,
        env_settings: PydanticBaseSettingsSource,
        dotenv_settings: PydanticBaseSettingsSource,
        file_secret_settings: PydanticBaseSettingsSource,
    ) -> tuple[PydanticBaseSettingsSource, ...]:
        return (
            init_settings,
            env_settings,
            dotenv_settings,
            TomlConfigSettingsSource(settings_cls, toml_file=config_path()),
        )


@lru_cache
def get_settings() -> Settings:
    return Settings()
