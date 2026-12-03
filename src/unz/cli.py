"""unz command line."""

from __future__ import annotations

import asyncio
import logging
from typing import Annotated

import typer
from rich.console import Console
from rich.logging import RichHandler
from rich.markup import escape
from rich.table import Table
from sqlalchemy import func, select

from pathlib import Path

from unz import library_index, playlists, settings_store
from unz.config import Settings, get_settings
from unz.db import Database
from unz.models import Candidate, Download, DownloadState, Source, SourceItem, Track, TrackStatus
from unz.pipeline import Pipeline, SearchBudgetExhausted
from unz.slskd import SlskdClient, SlskdError
from unz.sources import SourceError, detect_kind
from unz.sync import sync_all

app = typer.Typer(no_args_is_help=True, help="Sync online music lists and fetch them from Soulseek.")
slskd_app = typer.Typer(no_args_is_help=True, help="Talk to slskd directly.")
source_app = typer.Typer(no_args_is_help=True, help="Manage the lists to sync.")
app.add_typer(slskd_app, name="slskd")
app.add_typer(source_app, name="source")

console = Console()

AUDIO_EXTS = {"flac", "mp3", "wav", "aiff", "aif", "m4a", "ogg", "opus", "alac"}


@app.callback()
def _main(verbose: Annotated[bool, typer.Option("--verbose", "-v", help="More logging")] = False) -> None:
    logging.basicConfig(
        level=logging.DEBUG if verbose else logging.INFO,
        format="%(message)s",
        handlers=[RichHandler(console=console, show_path=False, show_level=False, markup=False)],
    )
    for noisy in ("httpx", "httpcore", "uvicorn.access"):
        logging.getLogger(noisy).setLevel(logging.WARNING)


def _client() -> SlskdClient:
    s = _settings()
    if not s.slskd.api_key:
        console.print("[red]No slskd API key yet.[/] Start the app once (unz start) and finish the setup page, "
                      "or set UNZ_SLSKD__API_KEY in .env for your own slskd.")
        raise typer.Exit(1)
    return SlskdClient(s.slskd.url, s.slskd.api_key)


def _db() -> Database:
    return Database(get_settings().db_path)


def _settings() -> Settings:
    """config.toml/env plus the changes made on the dashboard's settings page."""
    return settings_store.effective(_db(), get_settings())


def _fail(msg: str) -> typer.Exit:
    console.print(f"[red]{escape(msg)}[/]")
    return typer.Exit(1)


def _run(coro):  # noqa: ANN001, ANN202
    try:
        return asyncio.run(coro)
    except SlskdError as e:
        console.print(f"[red]{escape(str(e))}[/]")
        raise typer.Exit(1) from e


def _fname(remote: str) -> str:
    return remote.replace("\\", "/").rsplit("/", 1)[-1]


def _dur(seconds: float | None) -> str:
    return f"{int(seconds // 60)}:{int(seconds % 60):02d}" if seconds else ""


# --- slskd -----------------------------------------------------------------


@slskd_app.command("check")
def slskd_check() -> None:
    """Check that slskd is reachable, the API key works and it is logged in to Soulseek."""

    async def go() -> dict:
        async with _client() as c:
            return await c.application()

    info = _run(go())
    version = (info.get("version") or {}).get("full") or (info.get("version") or {}).get("current") or "?"
    server = info.get("server") or {}
    user = (info.get("user") or {}).get("username") or "?"
    console.print(f"slskd {version} at {_settings().slskd.url}")
    console.print(f"Soulseek server: {server.get('state', '?')}  user: {user}")
    if server.get("isLoggedIn"):
        console.print("[green]OK — logged in to Soulseek[/]")
    else:
        console.print("[yellow]slskd is up but not logged in to Soulseek; check the account on the dashboard's "
                      "setup page (or SLSKD_SLSK_USERNAME/PASSWORD in .env for Docker)[/]")
        raise typer.Exit(2)


@slskd_app.command("search")
def slskd_search(
    query: str,
    limit: Annotated[int, typer.Option(help="Max rows to print")] = 25,
    all_files: Annotated[bool, typer.Option("--all", help="Include non-audio files")] = False,
) -> None:
    """Run a raw Soulseek search through slskd and print the files found."""
    s = get_settings().search

    async def go():  # noqa: ANN202
        async with _client() as c:
            return await c.search(query, timeout_s=s.timeout_s, response_limit=s.response_limit, file_limit=s.file_limit)

    with console.status(f"Searching Soulseek for [bold]{escape(query)}[/]…"):
        responses = _run(go())

    rows = []
    for r in responses:
        for f in r.files:
            ext = (f.extension or f.filename.rsplit(".", 1)[-1]).lower().lstrip(".")
            if not all_files and ext not in AUDIO_EXTS:
                continue
            rows.append((r, f, ext))
    rows.sort(key=lambda t: (not t[0].has_free_upload_slot, t[0].queue_length, -t[0].upload_speed))

    table = Table(title=f"{len(rows)} files from {len(responses)} peers")
    for col in ("user", "file", "fmt", "kbps", "len", "MB", "slot", "queue", "speed KB/s"):
        table.add_column(col, overflow="fold" if col == "file" else "ellipsis")
    for r, f, ext in rows[:limit]:
        name = f.filename.replace("\\", "/").rsplit("/", 2)
        table.add_row(
            r.username,
            "/".join(name[-2:]),
            ext,
            str(f.bit_rate or (f"{f.bit_depth}/{f.sample_rate // 1000}k" if f.bit_depth and f.sample_rate else "")),
            _dur(f.length),
            f"{f.size / 1e6:.1f}",
            "yes" if r.has_free_upload_slot else "no",
            str(r.queue_length),
            str(r.upload_speed // 1024),
        )
    console.print(table)


# --- sources ---------------------------------------------------------------


@source_app.command("add")
def source_add(url: str, name: Annotated[str | None, typer.Option(help="Display name")] = None) -> None:
    """Add a YouTube playlist/video, SoundCloud likes/set, or Bandcamp wishlist URL."""
    try:
        kind = detect_kind(url)
    except SourceError as e:
        raise _fail(str(e)) from e
    with _db().session() as s:
        if s.scalar(select(Source).where(Source.url == url)):
            raise _fail(f"already added: {url}")
        src = Source(kind=kind, url=url, name=name)
        s.add(src)
        s.flush()
        console.print(f"Added source #{src.id} ({kind.value}). Run [bold]unz sync[/] to fetch it.")


@source_app.command("list")
def source_list() -> None:
    """List sources."""
    with _db().session() as s:
        counts = dict(
            s.execute(
                select(SourceItem.source_id, func.count())
                .where(SourceItem.removed_at.is_(None))
                .group_by(SourceItem.source_id)
            ).all()
        )
        table = Table()
        for col in ("id", "kind", "name", "items", "last sync", "url"):
            table.add_column(col)
        for src in s.scalars(select(Source).order_by(Source.id)):
            table.add_row(
                str(src.id),
                src.kind.value,
                src.name or "",
                str(counts.get(src.id, 0)),
                src.last_synced_at.strftime("%Y-%m-%d %H:%M") if src.last_synced_at else "never",
                src.url,
            )
        console.print(table)


@source_app.command("remove")
def source_remove(source_id: int) -> None:
    """Remove a source (its tracks stay)."""
    with _db().session() as s:
        src = s.get(Source, source_id)
        if not src:
            raise _fail(f"no source #{source_id}")
        s.delete(src)
        console.print(f"Removed source #{source_id}.")


@app.command()
def sync(source_id: Annotated[int | None, typer.Option("--source", help="Only this source id")] = None) -> None:
    """Fetch the current contents of every enabled source into the database."""
    with console.status("Syncing sources…"):
        outcomes = sync_all(_db(), source_id)
    if not outcomes:
        raise _fail("no sources; add one with: unz source add <url>")
    failed = False
    for o in outcomes:
        if o.error:
            console.print(f"[red]✗ {escape(o.label)}: {escape(o.error)}[/]")
            failed = True
            continue
        r = o.result
        extra = []
        if r.skipped_sets:
            extra.append(f"{r.skipped_sets} sets/releases ignored")
        if r.removed:
            extra.append(f"{r.removed} removed")
        if r.reappeared:
            extra.append(f"{r.reappeared} back")
        if r.unresolved:
            extra.append(f"[yellow]{r.unresolved} unreadable, retry next sync[/]")
        console.print(
            f"[green]✓[/] {escape(o.label)}: {r.listed} listed, {r.new_items} new "
            f"({r.new_tracks} new tracks){'; ' + ', '.join(extra) if extra else ''}"
        )
    if failed:
        raise typer.Exit(1)


# --- pipeline --------------------------------------------------------------


@app.command()
def search(
    limit: Annotated[int, typer.Option(help="Max tracks to search")] = 10,
    track: Annotated[list[int] | None, typer.Option("--track", "-t", help="Search these track ids")] = None,
) -> None:
    """Search Soulseek for tracks that are due (new, or not found and due for a retry)."""
    settings = _settings()
    db = _db()

    async def go() -> None:
        async with _client() as c:
            p = Pipeline(db, c, settings)
            if n := p.mark_in_library(track or None):
                console.print(f"{n} track(s) already in the library, skipped (see: unz tracks --status in_library)")
            ids = track or p.due_track_ids(limit=limit)
            if not ids:
                console.print("Nothing to search.")
                return
            for i, tid in enumerate(ids, 1):
                with db.session() as s:
                    t = s.get(Track, tid)
                    label = f"{t.artist} - {t.title}" + (f" ({t.mix})" if t.mix else "")
                with console.status(f"[{i}/{len(ids)}] {escape(label)}"):
                    try:
                        st = await p.search_track(tid)
                    except SearchBudgetExhausted as e:
                        console.print(f"[yellow]{escape(str(e))}[/]")
                        return
                colour = {"matched": "green", "needs_review": "yellow"}.get(st.value, "red")
                console.print(f"[{colour}]{st.value:12}[/] #{tid} {escape(label)}")

    _run(go())


@app.command()
def download(wait: Annotated[bool, typer.Option(help="Keep polling until active downloads finish")] = True) -> None:
    """Start downloads for matched tracks and follow them."""
    settings = _settings()
    db = _db()

    async def go() -> None:
        async with _client() as c:
            p = Pipeline(db, c, settings)
            p.mark_in_library()
            started = await p.start_downloads()
            console.print(f"Started {started} download(s).")
            if not wait:
                return
            with console.status("Downloading…") as status:
                while True:
                    r = await p.poll_downloads()
                    await p.start_downloads()
                    if r.imported or r.failed:
                        console.print(f"imported {r.imported}, failed {r.failed}")
                    with db.session() as s:
                        rows = s.execute(
                            select(Download.progress, Download.slskd_state, Candidate.filename)
                            .join(Candidate)
                            .where(Download.state.in_([DownloadState.queued, DownloadState.in_progress]))
                        ).all()
                    if not rows:
                        break
                    status.update(
                        " | ".join(f"{_fname(f)[:30]} {st or 'queued'} {pct:.0f}%" for pct, st, f in rows)
                    )
                    await asyncio.sleep(3)
            console.print("No active downloads.")
            if p.playlists_dirty:
                p.write_playlists()

    _run(go())


def _serve(host: str, port: int, open_browser: bool) -> None:
    import threading
    import urllib.request
    import webbrowser

    import uvicorn

    from unz.web.app import create_app

    url = f"http://{'127.0.0.1' if host in ('0.0.0.0', '::') else host}:{port}"

    def open_when_up() -> None:
        for _ in range(60):
            try:
                urllib.request.urlopen(url + "/health", timeout=2)  # noqa: S310 - our own local server
                webbrowser.open(url)
                return
            except OSError:
                threading.Event().wait(0.5)

    console.print(f"Dashboard on [bold]{url}[/]  (keep this window open; close it or press Ctrl+C to stop)")
    if open_browser:
        threading.Thread(target=open_when_up, daemon=True).start()
    uvicorn.run(create_app(get_settings()), host=host, port=port, log_level="warning")


@app.command()
def run(
    host: Annotated[str, typer.Option(help="Dashboard address")] = "127.0.0.1",
    port: Annotated[int, typer.Option(help="Dashboard port")] = 8008,
    open_browser: Annotated[bool, typer.Option("--open/--no-open", help="Open the dashboard in the browser")] = False,
) -> None:
    """Run the worker (sync, search, download, import) and the web dashboard."""
    _serve(host, port, open_browser)


@app.command()
def start(port: Annotated[int, typer.Option(help="Dashboard port")] = 8008) -> None:
    """Start everything and open the dashboard: what the Start unz-unz launchers run."""
    _serve("127.0.0.1", port, True)


def _set_pause(paused: bool, sync: bool, downloads: bool) -> None:
    if not (sync or downloads):
        sync = downloads = True
    values = {}
    if sync:
        values["worker.sync_paused"] = paused
    if downloads:
        values["worker.downloads_paused"] = paused
    settings_store.save(_db(), values)
    what = " and ".join(x for x, on in (("syncing", sync), ("downloading", downloads)) if on)
    console.print(f"{what} {'paused' if paused else 'resumed'} (a running `unz run` picks it up within seconds)")


@app.command()
def pause(
    sync: Annotated[bool, typer.Option("--sync", help="Only stop re-reading sources")] = False,
    downloads: Annotated[bool, typer.Option("--downloads", help="Only stop new searches/downloads")] = False,
) -> None:
    """Pause syncing sources and/or searching and downloading (both by default). Kept across restarts."""
    _set_pause(True, sync, downloads)


@app.command()
def resume(
    sync: Annotated[bool, typer.Option("--sync", help="Only resume re-reading sources")] = False,
    downloads: Annotated[bool, typer.Option("--downloads", help="Only resume searching/downloading")] = False,
) -> None:
    """Resume what `unz pause` stopped (both by default)."""
    _set_pause(False, sync, downloads)


# --- library ---------------------------------------------------------------


@app.command()
def scan() -> None:
    """Index the library and the extra scan folders, then mark tracks you already have."""
    settings = _settings()
    db = _db()
    dirs = settings.library.dirs(settings.library_dir)
    with console.status("Scanning " + ", ".join(str(d) for d in dirs) + "…"):
        res = library_index.scan(db, dirs)
    console.print(f"{res.files} audio files: {res.added} new, {res.updated} changed, {res.removed} gone")
    for d in res.missing_dirs:
        console.print(f"[yellow]folder not found: {escape(d)}[/]")

    class _NoClient:  # marking needs no slskd
        pass

    n = Pipeline(db, _NoClient(), settings).mark_in_library()  # type: ignore[arg-type]
    console.print(f"{n} wanted track(s) are already in the library" + (" (now: in_library)" if n else ""))


@app.command("playlists")
def write_playlists() -> None:
    """Write one .m3u8 per source into <library>/_playlists, in the source's order."""
    settings = _settings()
    for path, n in playlists.write_all(_db(), Path(settings.library_dir)):
        console.print(f"{n:4} tracks  {escape(str(path))}")


# --- tracks ----------------------------------------------------------------


@app.command()
def status() -> None:
    """Track counts by status."""
    with _db().session() as s:
        rows = dict(s.execute(select(Track.status, func.count()).group_by(Track.status)).all())
    table = Table()
    table.add_column("status")
    table.add_column("tracks", justify="right")
    for st in TrackStatus:
        if rows.get(st):
            table.add_row(st.value, str(rows[st]))
    table.add_row("[bold]total[/]", f"[bold]{sum(rows.values())}[/]")
    console.print(table)


@app.command()
def tracks(
    status_: Annotated[TrackStatus | None, typer.Option("--status", help="Only this status")] = None,
    limit: Annotated[int, typer.Option(help="Max rows")] = 50,
) -> None:
    """List tracks, newest first."""
    with _db().session() as s:
        q = select(Track).order_by(Track.id.desc()).limit(limit)
        if status_:
            q = q.where(Track.status == status_)
        table = Table()
        for col in ("id", "status", "artist", "title", "mix", "len", "note"):
            table.add_column(col, overflow="fold")
        for t in s.scalars(q):
            table.add_row(str(t.id), t.status.value, t.artist, t.title, t.mix or "", _dur(t.duration_s), t.error or "")
        console.print(table)


@app.command()
def candidates(
    track_id: int,
    misses: Annotated[bool, typer.Option(help="Also show rejected near misses")] = False,
) -> None:
    """Show the Soulseek files found for a track."""
    with _db().session() as s:
        t = s.get(Track, track_id)
        if not t:
            raise _fail(f"no track #{track_id}")
        console.print(
            f"#{t.id} [bold]{escape(t.artist)} - {escape(t.title)}[/]"
            + (f" ({escape(t.mix)})" if t.mix else "")
            + f"  {_dur(t.duration_s)}  [{t.status.value}]"
        )
        q = select(Candidate).where(Candidate.track_id == track_id).order_by(Candidate.score.desc())
        if not misses:
            q = q.where(Candidate.reject_reason.is_(None))
        table = Table()
        for col in ("id", "score", "file", "fmt", "len", "peer", "note"):
            table.add_column(col, overflow="fold")
        for c in s.scalars(q):
            fmt = c.ext + (f" {c.bitrate}" if c.bitrate else f" {c.bit_depth}bit" if c.bit_depth else "")
            peer = f"{c.username} {'slot' if c.peer_free_slot else f'q{c.peer_queue}'}"
            note = c.fail_reason if c.failed else c.reject_reason or ""
            table.add_row(str(c.id), f"{c.score:.0f}", c.filename.replace("\\", "/")[-70:], fmt, _dur(c.length_s), peer, note)
        console.print(table)


@app.command()
def pick(track_id: int, candidate_id: int) -> None:
    """Download a specific candidate for a track (e.g. after review)."""
    settings = _settings()
    db = _db()

    async def go() -> bool:
        async with _client() as c:
            return await Pipeline(db, c, settings).download_candidate(track_id, candidate_id)

    if _run(go()):
        console.print("Queued. Follow it with [bold]unz download[/] or the dashboard.")
    else:
        raise _fail("could not queue that file (see log above)")


@app.command()
def ignore(track_ids: list[int]) -> None:
    """Stop looking for these tracks."""
    with _db().session() as s:
        for tid in track_ids:
            if t := s.get(Track, tid):
                t.status = TrackStatus.ignored
    console.print(f"Ignored {len(track_ids)} track(s).")


@app.command()
def retry(
    track_id: int,
    query: Annotated[str | None, typer.Option(help="Use this Soulseek query instead of the generated ones")] = None,
) -> None:
    """Queue a track for searching again now (optionally with your own query)."""
    with _db().session() as s:
        t = s.get(Track, track_id)
        if not t:
            raise _fail(f"no track #{track_id}")
        t.status, t.next_attempt_at, t.error, t.attempts = TrackStatus.new, None, None, 0  # manual: go first
        if query is not None:
            t.search_override = query or None
    console.print(f"Track #{track_id} will be searched again.")


if __name__ == "__main__":
    app()
