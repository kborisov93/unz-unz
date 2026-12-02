"""Dashboard: FastAPI + Jinja templates, with the worker running in the same event loop."""

from __future__ import annotations

import asyncio
import json
import logging
from contextlib import asynccontextmanager
from datetime import datetime
from pathlib import Path
from typing import Annotated
from urllib.parse import urlencode

from fastapi import FastAPI, Form, HTTPException, Request
from fastapi.responses import HTMLResponse, RedirectResponse
from fastapi.templating import Jinja2Templates
from sqlalchemy import func, or_, select

from unz.config import Settings
from unz.db import Database
from unz.models import Candidate, Download, DownloadState, Source, SourceItem, Track, TrackStatus, utcnow
from unz.pipeline import Pipeline
from unz.slskd import SlskdClient, SlskdError
from unz.sources import SourceError, detect_kind
from unz.worker import ActivityHandler, WorkerState, run_worker

log = logging.getLogger(__name__)
TEMPLATES = Jinja2Templates(directory=str(Path(__file__).parent / "templates"))

STATUS_ORDER = [
    TrackStatus.needs_review,
    TrackStatus.matched,
    TrackStatus.downloading,
    TrackStatus.searching,
    TrackStatus.new,
    TrackStatus.not_found,
    TrackStatus.failed,
    TrackStatus.downloaded,
    TrackStatus.imported,
    TrackStatus.ignored,
]


def ago(dt: datetime | None) -> str:
    if dt is None:
        return "never"
    secs = (utcnow() - dt).total_seconds()
    future = secs < 0
    secs = abs(secs)
    if secs < 60:
        text = f"{int(secs)}s"
    elif secs < 3600:
        text = f"{int(secs // 60)}m"
    elif secs < 86400:
        text = f"{int(secs // 3600)}h"
    else:
        text = f"{int(secs // 86400)}d"
    return f"in {text}" if future else f"{text} ago"


def dur(seconds: float | None) -> str:
    return f"{int(seconds // 60)}:{int(seconds % 60):02d}" if seconds else ""


def fname(remote: str) -> str:
    return remote.replace("\\", "/").rsplit("/", 1)[-1]


def folder(remote: str) -> str:
    parts = remote.replace("\\", "/").split("/")
    return parts[-2] if len(parts) > 1 else ""


def local(dt: datetime | None, fmt: str = "%H:%M:%S") -> str:
    return dt.astimezone().strftime(fmt) if dt else ""


TEMPLATES.env.filters.update(ago=ago, dur=dur, local=local, fname=fname, folder=folder, fromjson=lambda s: json.loads(s or "{}"))


def create_app(settings: Settings, *, start_worker: bool = True) -> FastAPI:
    @asynccontextmanager
    async def lifespan(app: FastAPI):  # noqa: ANN202
        app.state.settings = settings
        app.state.db = Database(settings.db_path)
        app.state.worker = WorkerState()
        app.state.client = SlskdClient(settings.slskd.url, settings.slskd.api_key)
        handler = ActivityHandler(app.state.worker)
        logging.getLogger("unz").addHandler(handler)
        logging.getLogger("unz").setLevel(logging.INFO)
        stop = asyncio.Event()
        task = asyncio.create_task(run_worker(settings, app.state.db, app.state.worker, stop)) if start_worker else None
        try:
            yield
        finally:
            stop.set()
            if task:
                await asyncio.wait_for(task, timeout=30)
            await app.state.client.aclose()
            logging.getLogger("unz").removeHandler(handler)

    app = FastAPI(title="unz", lifespan=lifespan)

    def db(request: Request) -> Database:
        return request.app.state.db

    def back(request: Request, default: str = "/") -> RedirectResponse:
        return RedirectResponse(request.headers.get("referer") or default, status_code=303)

    def counts(s) -> dict[TrackStatus, int]:  # noqa: ANN001
        return dict(s.execute(select(Track.status, func.count()).group_by(Track.status)).all())

    # ------------------------------------------------------------- overview

    @app.get("/", response_class=HTMLResponse)
    def index(request: Request) -> HTMLResponse:
        with db(request).session() as s:
            c = counts(s)
            review = s.scalars(
                select(Track).where(Track.status == TrackStatus.needs_review).order_by(Track.updated_at.desc()).limit(10)
            ).all()
            recent = s.scalars(
                select(Track).where(Track.status == TrackStatus.imported).order_by(Track.updated_at.desc()).limit(10)
            ).all()
            return TEMPLATES.TemplateResponse(
                request,
                "index.html",
                {"counts": c, "order": STATUS_ORDER, "review": review, "recent": recent, "nav": "home"},
            )

    @app.get("/live", response_class=HTMLResponse)
    def live(request: Request) -> HTMLResponse:
        """Partial refreshed every few seconds: worker state, downloads, activity."""
        with db(request).session() as s:
            downloads = s.execute(
                select(Download, Candidate, Track)
                .join(Candidate, Download.candidate_id == Candidate.id)
                .join(Track, Download.track_id == Track.id)
                .where(Download.state.in_([DownloadState.queued, DownloadState.in_progress]))
                .order_by(Download.started_at)
            ).all()
            searching = s.scalars(select(Track).where(Track.status == TrackStatus.searching)).all()
            return TEMPLATES.TemplateResponse(
                request,
                "_live.html",
                {
                    "w": request.app.state.worker,
                    "downloads": downloads,
                    "searching": searching,
                    "counts": counts(s),
                    "order": STATUS_ORDER,
                },
            )

    @app.post("/worker/pause")
    def worker_pause(request: Request) -> RedirectResponse:
        w: WorkerState = request.app.state.worker
        w.paused = not w.paused
        log.info("worker %s", "paused" if w.paused else "resumed")
        return back(request)

    @app.post("/worker/sync")
    def worker_sync(request: Request) -> RedirectResponse:
        request.app.state.worker.sync_requested = True
        log.info("sync requested")
        return back(request)

    # --------------------------------------------------------------- tracks

    @app.get("/tracks", response_class=HTMLResponse)
    def tracks(request: Request, status: str | None = None, q: str | None = None, page: int = 1) -> HTMLResponse:
        per_page = 100
        with db(request).session() as s:
            query = select(Track)
            if status:
                query = query.where(Track.status == TrackStatus(status))
            if q:
                like = f"%{q}%"
                query = query.where(or_(Track.artist.ilike(like), Track.title.ilike(like), Track.mix.ilike(like)))
            total = s.scalar(select(func.count()).select_from(query.subquery()))
            rows = s.scalars(query.order_by(Track.updated_at.desc()).offset((page - 1) * per_page).limit(per_page)).all()
            pages = max(1, -(-total // per_page))
            return TEMPLATES.TemplateResponse(
                request,
                "tracks.html",
                {
                    "tracks": rows,
                    "status": status,
                    "q": q or "",
                    "counts": counts(s),
                    "order": STATUS_ORDER,
                    "total": total,
                    "page": page,
                    "pages": pages,
                    "qs": lambda **kw: urlencode({k: v for k, v in {"status": status, "q": q, **kw}.items() if v}),
                    "nav": "tracks",
                },
            )

    @app.get("/tracks/{track_id}", response_class=HTMLResponse)
    def track(request: Request, track_id: int) -> HTMLResponse:
        with db(request).session() as s:
            t = s.get(Track, track_id)
            if t is None:
                raise HTTPException(404)
            cands = s.scalars(
                select(Candidate).where(Candidate.track_id == track_id).order_by(Candidate.score.desc())
            ).all()
            downloads = s.scalars(
                select(Download).where(Download.track_id == track_id).order_by(Download.started_at.desc())
            ).all()
            items = s.execute(
                select(SourceItem, Source).join(Source).where(SourceItem.track_id == track_id)
            ).all()
            return TEMPLATES.TemplateResponse(
                request,
                "track.html",
                {
                    "t": t,
                    "good": [c for c in cands if c.reject_reason is None and not c.failed],
                    "failed": [c for c in cands if c.failed],
                    "misses": [c for c in cands if c.reject_reason is not None and not c.failed],
                    "downloads": downloads,
                    "items": items,
                    "settings": request.app.state.settings,
                    "nav": "tracks",
                },
            )

    @app.post("/tracks/{track_id}/pick/{candidate_id}")
    async def pick(request: Request, track_id: int, candidate_id: int) -> RedirectResponse:
        p = Pipeline(db(request), request.app.state.client, request.app.state.settings)
        try:
            await p.download_candidate(track_id, candidate_id)
        except KeyError as e:
            raise HTTPException(404) from e
        return back(request)

    @app.post("/tracks/{track_id}/ignore")
    def ignore(request: Request, track_id: int) -> RedirectResponse:
        with db(request).session() as s:
            t = s.get(Track, track_id)
            if t:
                t.status = TrackStatus.ignored
        return back(request)

    @app.post("/tracks/{track_id}/retry")
    def retry(request: Request, track_id: int, query: Annotated[str | None, Form()] = None) -> RedirectResponse:
        with db(request).session() as s:
            t = s.get(Track, track_id)
            if t:
                t.status, t.next_attempt_at, t.error, t.attempts = TrackStatus.new, None, None, 0  # manual: go first
                if query is not None:
                    t.search_override = query.strip() or None
        return back(request)

    @app.post("/tracks/{track_id}/edit")
    def edit(
        request: Request,
        track_id: int,
        artist: Annotated[str, Form()],
        title: Annotated[str, Form()],
        mix: Annotated[str, Form()] = "",
    ) -> RedirectResponse:
        """Fix a badly parsed title; the track is searched again."""
        with db(request).session() as s:
            t = s.get(Track, track_id)
            if t:
                t.artist, t.title, t.mix = artist.strip(), title.strip(), mix.strip() or None
                t.status, t.next_attempt_at, t.error, t.kind = TrackStatus.new, None, None, "track"
        return back(request)

    # -------------------------------------------------------------- sources

    @app.get("/sources", response_class=HTMLResponse)
    def sources(request: Request, error: str | None = None) -> HTMLResponse:
        with db(request).session() as s:
            listed = dict(
                s.execute(
                    select(SourceItem.source_id, func.count())
                    .where(SourceItem.removed_at.is_(None))
                    .group_by(SourceItem.source_id)
                ).all()
            )
            done = dict(
                s.execute(
                    select(SourceItem.source_id, func.count())
                    .join(Track)
                    .where(SourceItem.removed_at.is_(None), Track.status == TrackStatus.imported)
                    .group_by(SourceItem.source_id)
                ).all()
            )
            rows = s.scalars(select(Source).order_by(Source.id)).all()
            return TEMPLATES.TemplateResponse(
                request,
                "sources.html",
                {
                    "sources": rows,
                    "listed": listed,
                    "done": done,
                    "error": error,
                    "sync_hours": round(request.app.state.settings.worker.sync_interval_min / 60, 1),
                    "nav": "sources",
                },
            )

    @app.post("/sources")
    def add_source(request: Request, url: Annotated[str, Form()]) -> RedirectResponse:
        url = url.strip()
        try:
            kind = detect_kind(url)
        except SourceError as e:
            return RedirectResponse("/sources?" + urlencode({"error": str(e)}), status_code=303)
        with db(request).session() as s:
            if not s.scalar(select(Source).where(Source.url == url)):
                s.add(Source(kind=kind, url=url))
        request.app.state.worker.sync_requested = True
        return RedirectResponse("/sources", status_code=303)

    @app.post("/sources/{source_id}/toggle")
    def toggle_source(request: Request, source_id: int) -> RedirectResponse:
        with db(request).session() as s:
            src = s.get(Source, source_id)
            if src:
                src.enabled = not src.enabled
        return RedirectResponse("/sources", status_code=303)

    @app.post("/sources/{source_id}/delete")
    def delete_source(request: Request, source_id: int) -> RedirectResponse:
        with db(request).session() as s:
            src = s.get(Source, source_id)
            if src:
                s.delete(src)
        return RedirectResponse("/sources", status_code=303)

    @app.get("/health")
    async def health(request: Request) -> dict:
        try:
            info = await request.app.state.client.application()
            logged_in = (info.get("server") or {}).get("isLoggedIn", False)
        except SlskdError as e:
            return {"slskd": str(e), "worker": request.app.state.worker.running}
        return {"slskd": "logged in" if logged_in else "not logged in", "worker": request.app.state.worker.running}

    return app
