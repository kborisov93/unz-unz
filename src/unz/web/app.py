"""Dashboard: FastAPI + Jinja templates, with the worker running in the same event loop."""

from __future__ import annotations

import asyncio
import json
import logging
from contextlib import asynccontextmanager
from datetime import datetime
from pathlib import Path
from typing import Annotated
from urllib.parse import parse_qs, quote, urlencode, urlparse

from fastapi import FastAPI, Form, HTTPException, Request
from fastapi.responses import FileResponse, HTMLResponse, RedirectResponse
from fastapi.templating import Jinja2Templates
from sqlalchemy import func, or_, select

from unz import playlists, settings_store
from unz.config import Settings
from unz.db import Database
from unz.library_index import AUDIO_SUFFIXES
from unz.models import (
    Candidate,
    Download,
    DownloadState,
    LibraryFile,
    Source,
    SourceItem,
    SourceKind,
    Track,
    TrackStatus,
    utcnow,
)
from unz.pipeline import Pipeline
from unz.slskd import SlskdClient, SlskdError
from unz.slskd_manager import SlskdManager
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
    TrackStatus.in_library,
    TrackStatus.ignored,
]
HAVE_FILE = (TrackStatus.imported, TrackStatus.in_library)
FORMAT_CHOICES = ["flac", "aiff", "wav", "alac", "ape", "wv"]
AUDIO_TYPES = {".flac": "audio/flac", ".mp3": "audio/mpeg", ".m4a": "audio/mp4", ".wav": "audio/wav",
               ".aiff": "audio/aiff", ".aif": "audio/aiff", ".ogg": "audio/ogg", ".opus": "audio/ogg"}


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


def embed_url(item: SourceItem, kind: SourceKind) -> str | None:
    """The platform's own player for a source item, or None."""
    meta = json.loads(item.meta or "{}")
    url = item.source_url or ""
    if kind is SourceKind.youtube:
        vid = meta.get("video_id") or item.external_id
        if not vid and "youtu" in url:
            vid = (parse_qs(urlparse(url).query).get("v") or [None])[0]
        return f"https://www.youtube-nocookie.com/embed/{quote(vid)}?autoplay=1" if vid else None
    if kind is SourceKind.soundcloud and url:
        return f"https://w.soundcloud.com/player/?url={quote(url, safe='')}&auto_play=true&visual=false&color=%23f0b429"
    if kind is SourceKind.bandcamp_wishlist:
        tid = meta.get("bandcamp_track_id") or item.external_id.rsplit(":", 1)[-1].lstrip("t")
        if str(tid).isdigit():
            return (f"https://bandcamp.com/EmbeddedPlayer/track={tid}/size=large/bgcol=1a1c1f/linkcol=f0b429/"
                    "tracklist=false/artwork=small/transparent=true/")
    return None


def size(n: int | None) -> str:
    return f"{n / 1e6:.1f} MB" if n else ""


TEMPLATES.env.filters.update(size=size, ago=ago, dur=dur, local=local, fname=fname, folder=folder, fromjson=lambda s: json.loads(s or "{}"))


def create_app(settings: Settings, *, start_worker: bool = True) -> FastAPI:
    @asynccontextmanager
    async def lifespan(app: FastAPI):  # noqa: ANN202
        app.state.settings = settings
        app.state.db = Database(settings.db_path)
        app.state.worker = WorkerState()
        app.state.client = None
        app.state.manager = manager = SlskdManager(app.state.db, settings) if start_worker else None
        handler = ActivityHandler(app.state.worker)
        logging.getLogger("unz").addHandler(handler)
        logging.getLogger("unz").setLevel(logging.INFO)
        stop = asyncio.Event()
        tasks = []
        if manager is not None:
            app.state.manager_task = asyncio.create_task(manager.run())  # may download slskd first: don't wait
            tasks.append(app.state.manager_task)
        if start_worker:
            ready = (lambda: manager.ready) if manager is not None else (lambda: True)
            worker = asyncio.create_task(run_worker(settings, app.state.db, app.state.worker, stop, ready))
        try:
            yield
        finally:
            stop.set()
            if start_worker:
                await asyncio.wait_for(worker, timeout=30)
            for t in tasks:
                t.cancel()
            if manager is not None:
                await manager.stop()
            if app.state.client is not None:
                await app.state.client.aclose()
            logging.getLogger("unz").removeHandler(handler)

    app = FastAPI(title="unz", lifespan=lifespan)

    def db(request: Request) -> Database:
        return request.app.state.db

    def back(request: Request, default: str = "/") -> RedirectResponse:
        return RedirectResponse(request.headers.get("referer") or default, status_code=303)

    def cfg(request: Request) -> Settings:
        """config.toml/env plus the changes made on the settings page."""
        return settings_store.effective(db(request), request.app.state.settings)

    async def client(request: Request) -> SlskdClient:
        """A client for the current slskd address and key (the key may be generated after startup)."""
        s = cfg(request)
        c = request.app.state.client
        if c is None or (c.base_url, c.api_key) != (s.slskd.url, s.slskd.api_key):
            if c is not None:
                await c.aclose()
            c = request.app.state.client = SlskdClient(s.slskd.url, s.slskd.api_key)
        return c

    def manager(request: Request) -> SlskdManager | None:
        return getattr(request.app.state, "manager", None)

    def restart_slskd(request: Request) -> None:
        m = manager(request)
        if m is not None:
            request.app.state.manager_task = asyncio.create_task(m.restart())

    def counts(s) -> dict[TrackStatus, int]:  # noqa: ANN001
        return dict(s.execute(select(Track.status, func.count()).group_by(Track.status)).all())

    # ------------------------------------------------------------- overview

    @app.get("/", response_class=HTMLResponse)
    def index(request: Request) -> HTMLResponse:
        m = manager(request)
        if m is not None and m.status == "needs_setup":
            return RedirectResponse("/setup", status_code=303)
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
    def worker_pause(request: Request, what: str = "downloads") -> RedirectResponse:
        """Toggle a pause (what = downloads | sync); remembered across restarts."""
        if what not in ("downloads", "sync"):
            raise HTTPException(400)
        key = f"{what}_paused"
        paused = not getattr(cfg(request).worker, key)
        settings_store.save(db(request), {f"worker.{key}": paused})
        setattr(request.app.state.worker, "paused" if what == "downloads" else "sync_paused", paused)
        log.info("%s %s", "syncing sources" if what == "sync" else "searching and downloading", "paused" if paused else "resumed")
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
                    "items": [(i, src, embed_url(i, src.kind), json.loads(i.meta or "{}")) for i, src in items],
                    "settings": cfg(request),
                    "file_tags": json.loads(t.file_tags or "{}"),
                    "library_file": s.scalar(select(LibraryFile).where(LibraryFile.path == t.local_path)) if t.local_path else None,
                    "nav": "tracks",
                },
            )

    @app.post("/tracks/{track_id}/pick/{candidate_id}")
    async def pick(request: Request, track_id: int, candidate_id: int) -> RedirectResponse:
        p = Pipeline(db(request), await client(request), cfg(request))
        try:
            await p.download_candidate(track_id, candidate_id)
        except KeyError as e:
            raise HTTPException(404) from e
        return back(request)

    @app.get("/tracks/{track_id}/audio")
    def audio(request: Request, track_id: int) -> FileResponse:
        """The downloaded (or already owned) file, for the browser's player. Supports seeking (Range)."""
        with db(request).session() as s:
            t = s.get(Track, track_id)
            path = Path(t.local_path) if t and t.local_path else None
        if path is None or not path.is_file() or path.suffix.lower() not in AUDIO_SUFFIXES:
            raise HTTPException(404)
        return FileResponse(path, media_type=AUDIO_TYPES.get(path.suffix.lower(), "application/octet-stream"))

    @app.post("/tracks/{track_id}/force")
    def force(request: Request, track_id: int) -> RedirectResponse:
        """Download it even though a copy is already in the library."""
        with db(request).session() as s:
            t = s.get(Track, track_id)
            if t:
                t.force_download, t.status, t.next_attempt_at, t.error, t.attempts = True, TrackStatus.new, None, None, 0
                t.local_path = None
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
                    .where(SourceItem.removed_at.is_(None), Track.status.in_(HAVE_FILE))
                    .group_by(SourceItem.source_id)
                ).all()
            )
            rows = s.scalars(select(Source).order_by(Source.id)).all()
            settings = cfg(request)
            return TEMPLATES.TemplateResponse(
                request,
                "sources.html",
                {
                    "sources": rows,
                    "listed": listed,
                    "done": done,
                    "error": error,
                    "sync_hours": round(settings.worker.sync_interval_min / 60, 1),
                    "library_dir": settings.library_dir,
                    "playlist": {r.id: playlists.playlist_path(Path(settings.library_dir), r) for r in rows},
                    "write_playlists": settings.library.write_playlists,
                    "sync_paused": settings.worker.sync_paused,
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

    @app.post("/sources/{source_id}/folder")
    def source_folder(request: Request, source_id: int, folder: Annotated[str, Form()] = "") -> RedirectResponse:
        """Where this source's downloads go: a subfolder of the library, or an absolute path."""
        with db(request).session() as s:
            src = s.get(Source, source_id)
            if src:
                src.folder = folder.strip() or None
        return RedirectResponse("/sources", status_code=303)

    @app.post("/sources/{source_id}/delete")
    def delete_source(request: Request, source_id: int) -> RedirectResponse:
        with db(request).session() as s:
            src = s.get(Source, source_id)
            if src:
                s.delete(src)
        return RedirectResponse("/sources", status_code=303)

    # ------------------------------------------------------------- settings

    @app.get("/settings", response_class=HTMLResponse)
    def settings_page(request: Request, saved: bool = False, error: str | None = None) -> HTMLResponse:
        with db(request).session() as s:
            files = s.scalar(select(func.count(LibraryFile.id))) or 0
            by_ext = dict(s.execute(select(LibraryFile.ext, func.count()).group_by(LibraryFile.ext)).all())
        return TEMPLATES.TemplateResponse(
            request,
            "settings.html",
            {
                "c": cfg(request),
                "w": request.app.state.worker,
                "files": files,
                "by_ext": sorted(by_ext.items(), key=lambda x: -x[1]),
                "formats": FORMAT_CHOICES,
                "saved": saved,
                "error": error,
                "nav": "settings",
            },
        )

    @app.post("/settings")
    async def save_settings(
        request: Request,
        library_dir: Annotated[str, Form()],
        scan_dirs: Annotated[str, Form()] = "",
        lossless_formats: Annotated[list[str] | None, Form()] = None,
        skip_existing: Annotated[bool, Form()] = False,
        write_playlists: Annotated[bool, Form()] = False,
        accept_mp3_320: Annotated[bool, Form()] = False,
        accept_mp3_v0: Annotated[bool, Form()] = False,
        auto_threshold: Annotated[float, Form()] = 85,
        review_threshold: Annotated[float, Form()] = 60,
        bandcamp_browser: Annotated[str, Form()] = "",
    ) -> RedirectResponse:
        before = cfg(request)
        lib = Path(library_dir.strip()).expanduser()
        dirs = [str(Path(x.strip()).expanduser()) for x in scan_dirs.splitlines() if x.strip()]
        fmts = [f for f in (lossless_formats or []) if f in FORMAT_CHOICES]
        problem = None
        if not library_dir.strip():
            problem = "the download folder can't be empty"
        elif lib.exists() and not lib.is_dir():
            problem = f"{lib} is a file, not a folder"
        elif not fmts and not accept_mp3_320 and not accept_mp3_v0:
            problem = "accept at least one format"
        elif not 0 < review_threshold <= auto_threshold <= 100:
            problem = "thresholds must satisfy 0 < review <= auto <= 100"
        if problem:
            return RedirectResponse("/settings?" + urlencode({"error": problem}), status_code=303)
        lib.mkdir(parents=True, exist_ok=True)
        settings_store.save(
            db(request),
            {
                "library_dir": str(lib),
                "library.scan_dirs": dirs,
                "library.skip_existing": skip_existing,
                "library.write_playlists": write_playlists,
                "match.lossless_formats": fmts,
                "match.accept_mp3_320": accept_mp3_320,
                "match.accept_mp3_v0": accept_mp3_v0,
                "match.auto_threshold": auto_threshold,
                "match.review_threshold": review_threshold,
                "bandcamp.cookies_from_browser": bandcamp_browser.strip() or None,
            },
        )
        if str(lib) != str(before.library_dir):
            restart_slskd(request)  # the managed slskd shares the library folder
        request.app.state.worker.scan_requested = True
        log.info("settings saved")
        return RedirectResponse("/settings?saved=1", status_code=303)

    @app.get("/slskd/status", response_class=HTMLResponse)
    def slskd_status(request: Request) -> HTMLResponse:
        """Banner partial: empty while the Soulseek client is fine."""
        return TEMPLATES.TemplateResponse(request, "_slskd.html", {"m": manager(request)})

    @app.get("/setup", response_class=HTMLResponse)
    def setup_page(request: Request, error: str | None = None) -> HTMLResponse:
        c = cfg(request)
        lib = c.library_dir
        if str(lib) == "data/library":  # the built-in default: suggest the user's Music folder instead
            lib = Path.home() / "Music" / "unz-unz"
        return TEMPLATES.TemplateResponse(
            request, "setup.html", {"c": c, "lib": lib, "m": manager(request), "error": error, "nav": "setup"}
        )

    @app.post("/setup")
    async def setup_save(
        request: Request,
        username: Annotated[str, Form()],
        password: Annotated[str, Form()] = "",
        library_dir: Annotated[str, Form()] = "",
    ) -> RedirectResponse:
        c = cfg(request)
        username = username.strip()
        password = password or c.soulseek.password  # blank keeps the saved one
        if not username or not password:
            return RedirectResponse("/setup?" + urlencode({"error": "enter a username and a password"}), status_code=303)
        values: dict = {"soulseek.username": username, "soulseek.password": password}
        if library_dir.strip():
            lib = Path(library_dir.strip()).expanduser()
            if lib.exists() and not lib.is_dir():
                return RedirectResponse("/setup?" + urlencode({"error": f"{lib} is a file, not a folder"}), status_code=303)
            lib.mkdir(parents=True, exist_ok=True)
            values["library_dir"] = str(lib)
        settings_store.save(db(request), values)
        restart_slskd(request)
        log.info("Soulseek account saved; (re)starting the Soulseek client")
        return RedirectResponse("/", status_code=303)

    @app.post("/library/scan")
    def library_scan(request: Request) -> RedirectResponse:
        request.app.state.worker.scan_requested = True
        log.info("library scan requested")
        return back(request, "/settings")

    @app.post("/library/playlists")
    def library_playlists(request: Request) -> RedirectResponse:
        out = playlists.write_all(db(request), Path(cfg(request).library_dir))
        log.info("wrote %d playlists", len(out))
        return back(request, "/sources")

    @app.get("/health")
    async def health(request: Request) -> dict:
        try:
            info = await (await client(request)).application()
            logged_in = (info.get("server") or {}).get("isLoggedIn", False)
        except SlskdError as e:
            return {"slskd": str(e), "worker": request.app.state.worker.running}
        m = manager(request)
        return {
            "slskd": "logged in" if logged_in else "not logged in",
            "managed": m.status if m else None,
            "worker": request.app.state.worker.running,
        }

    return app
