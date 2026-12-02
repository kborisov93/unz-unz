"""Background loop: sync sources now and then, search one track at a time, run downloads."""

from __future__ import annotations

import asyncio
import logging
import time
from collections import deque
from dataclasses import dataclass, field
from datetime import datetime

from unz.config import Settings
from unz.db import Database
from unz.models import utcnow
from unz.pipeline import Pipeline, SearchBudgetExhausted
from unz.slskd import SlskdClient, SlskdError
from unz.sync import sync_all

log = logging.getLogger(__name__)


@dataclass
class WorkerState:
    running: bool = False
    paused: bool = False
    last_tick: datetime | None = None
    last_sync: datetime | None = None
    last_error: str | None = None
    sync_requested: bool = False
    activity: deque[tuple[datetime, str, str]] = field(default_factory=lambda: deque(maxlen=200))


class ActivityHandler(logging.Handler):
    """Feeds unz log lines into WorkerState.activity for the dashboard."""

    def __init__(self, state: WorkerState):
        super().__init__(logging.INFO)
        self.state = state

    def emit(self, record: logging.LogRecord) -> None:
        if record.name.startswith("unz"):
            self.state.activity.appendleft((utcnow(), record.levelname, record.getMessage()))


async def run_worker(settings: Settings, db: Database, state: WorkerState, stop: asyncio.Event) -> None:
    state.running = True
    last_sync = 0.0
    async with SlskdClient(settings.slskd.url, settings.slskd.api_key) as client:
        pipe = Pipeline(db, client, settings)
        while not stop.is_set():
            try:
                if state.sync_requested or time.monotonic() - last_sync > settings.worker.sync_interval_min * 60:
                    state.sync_requested = False
                    last_sync = time.monotonic()
                    for o in await asyncio.to_thread(sync_all, db):
                        if o.error:
                            log.warning("sync %s failed: %s", o.label, o.error)
                        elif o.result.new_items:
                            log.info("sync %s: %d new items", o.label, o.result.new_items)
                    state.last_sync = utcnow()
                if not state.paused:
                    await pipe.tick()
                else:
                    await pipe.poll_downloads()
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
    state.running = False
