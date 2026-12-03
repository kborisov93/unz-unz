"""Background loop: sync sources now and then, search one track at a time, run downloads."""

from __future__ import annotations

import asyncio
import logging
import time
from collections import deque
from collections.abc import Callable
from dataclasses import dataclass, field
from datetime import datetime

from unz import settings_store
from unz.config import Settings
from unz.db import Database
from unz.library_index import scan
from unz.models import utcnow
from unz.pipeline import Pipeline, SearchBudgetExhausted
from unz.slskd import SlskdClient, SlskdError
from unz.sync import sync_all

log = logging.getLogger(__name__)


@dataclass
class WorkerState:
    running: bool = False
    paused: bool = False  # downloads/searches
    sync_paused: bool = False
    last_tick: datetime | None = None
    last_sync: datetime | None = None
    last_error: str | None = None
    sync_requested: bool = False
    scan_requested: bool = False
    last_scan: datetime | None = None
    library_files: int | None = None
    activity: deque[tuple[datetime, str, str]] = field(default_factory=lambda: deque(maxlen=200))


class ActivityHandler(logging.Handler):
    """Feeds unz log lines into WorkerState.activity for the dashboard."""

    def __init__(self, state: WorkerState):
        super().__init__(logging.INFO)
        self.state = state

    def emit(self, record: logging.LogRecord) -> None:
        if record.name.startswith("unz"):
            self.state.activity.appendleft((utcnow(), record.levelname, record.getMessage()))


async def run_worker(
    settings: Settings,
    db: Database,
    state: WorkerState,
    stop: asyncio.Event,
    slskd_ready: Callable[[], bool] = lambda: True,
) -> None:
    """Sync and scan always; search and download only while slskd is up."""
    state.running = True
    last_sync = last_scan = 0.0
    base = settings
    client: SlskdClient | None = None
    pipe: Pipeline | None = None
    try:
        while not stop.is_set():
            try:
                settings = settings_store.effective(db, base)  # dashboard changes apply live
                key = (settings.slskd.url, settings.slskd.api_key)
                if client is None or (client.base_url, client.api_key) != key:
                    if client is not None:
                        await client.aclose()
                    client = SlskdClient(*key)
                    pipe = Pipeline(db, client, settings)
                pipe.s = settings
                state.paused, state.sync_paused = settings.worker.downloads_paused, settings.worker.sync_paused
                if state.scan_requested or time.monotonic() - last_scan > settings.library.rescan_min * 60:
                    state.scan_requested = False
                    last_scan = time.monotonic()
                    res = await asyncio.to_thread(scan, db, settings.library.dirs(settings.library_dir))
                    state.last_scan, state.library_files = utcnow(), res.files
                    if res.added or res.updated or res.removed:
                        log.info("library scan: %d files (%d new, %d changed, %d gone)", res.files, res.added, res.updated, res.removed)
                    for d in res.missing_dirs:
                        log.warning("library scan: folder not found: %s", d)
                due = not state.sync_paused and time.monotonic() - last_sync > settings.worker.sync_interval_min * 60
                if state.sync_requested or due:
                    state.sync_requested = False
                    last_sync = time.monotonic()
                    for o in await asyncio.to_thread(sync_all, db, None, settings):
                        if o.error:
                            log.warning("sync %s failed: %s", o.label, o.error)
                        elif o.result.new_items:
                            log.info("sync %s: %d new items", o.label, o.result.new_items)
                    state.last_sync = utcnow()
                    pipe.playlists_dirty = True
                if not slskd_ready():
                    pipe.mark_in_library()
                elif not state.paused:
                    await pipe.tick()
                else:
                    await pipe.poll_downloads()
                if pipe.playlists_dirty:
                    pipe.write_playlists()
                state.last_error = None
            except SearchBudgetExhausted as e:
                state.last_error = str(e)
            except SlskdError as e:
                state.last_error = str(e)
                log.warning("slskd: %s", e)
            except Exception as e:  # keep the worker alive; show the problem in the dashboard
                state.last_error = f"{type(e).__name__}: {e}"
                log.exception("worker tick failed")
            state.last_tick = utcnow()
            try:
                await asyncio.wait_for(stop.wait(), timeout=settings.worker.tick_s)
            except TimeoutError:
                pass
    finally:
        if client is not None:
            await client.aclose()
        state.running = False
