"""The track lifecycle: search -> pick -> download -> import.

  new / not_found (retry due) --search--> matched | needs_review | not_found
  matched --start_downloads--> downloading --poll--> imported
                                           \\-> (failed) next candidate, else needs_review / not_found
  needs_review --pick (dashboard/CLI)--> downloading

Database sessions are kept short and never held across network calls, so the
CLI, the worker and the dashboard can share the SQLite file.
"""

from __future__ import annotations

import asyncio
import json
import logging
from dataclasses import dataclass
from datetime import timedelta
from pathlib import Path

from sqlalchemy import delete, func, or_, select

from unz.config import Settings
from unz.db import Database
from unz import library_index, playlists
from unz.library import find_download, folder_for, import_file
from unz.matcher import Formats, Scored, Want, build_queries, rank
from unz.models import (
    Candidate,
    Download,
    DownloadState,
    SearchLog,
    Track,
    TrackStatus,
    utcnow,
)
from unz.slskd import SlskdClient, SlskdError, Transfer

log = logging.getLogger(__name__)

ACTIVE = (DownloadState.queued, DownloadState.in_progress)
# statuses where finding the track in the library makes searching/downloading it pointless
CHECK_LIBRARY = (TrackStatus.new, TrackStatus.not_found, TrackStatus.failed, TrackStatus.needs_review, TrackStatus.matched)


class SearchBudgetExhausted(RuntimeError):
    pass


@dataclass
class PollResult:
    active: int = 0
    imported: int = 0
    failed: int = 0


class Pipeline:
    def __init__(self, db: Database, client: SlskdClient, settings: Settings):
        self.db = db
        self.client = client
        self.s = settings
        self._lib_gen: object = None
        self._lib_checked: set[int] = set()
        self.playlists_dirty = False

    # ----------------------------------------------------------------- library

    def mark_in_library(self, track_ids: list[int] | None = None) -> int:
        """Set tracks that are already in the library (or a scan folder) to in_library.

        Each track is checked once per library change, so calling this every tick is cheap.
        """
        if not self.s.library.skip_existing:
            return 0
        with self.db.session() as s:
            gen = library_index.generation(s)
            if gen != self._lib_gen:
                self._lib_gen, self._lib_checked = gen, set()
            if gen[0] == 0:
                return 0
            q = select(Track).where(Track.status.in_(CHECK_LIBRARY), Track.force_download.is_(False))
            if track_ids is not None:
                q = q.where(Track.id.in_(track_ids))
            todo = [t for t in s.scalars(q) if t.id not in self._lib_checked]
            if not todo:
                return 0
            matcher = library_index.LibraryMatcher(s)
            marked = 0
            for t in todo:
                self._lib_checked.add(t.id)
                path = matcher.find(t.artist, t.title, t.mix, t.duration_s)
                if path:
                    t.status, t.local_path, t.error = TrackStatus.in_library, path, None
                    marked += 1
                    log.info("already in library: %s - %s", t.artist, t.title)
            if marked:
                self.playlists_dirty = True
            return marked

    def write_playlists(self) -> None:
        if self.s.library.write_playlists:
            playlists.write_all(self.db, Path(self.s.library_dir))
        self.playlists_dirty = False

    # ------------------------------------------------------------------ search

    async def _search_gate(self) -> None:
        """Wait for the minimum gap between searches; refuse past the daily cap."""
        with self.db.session() as s:
            since = utcnow() - timedelta(days=1)
            count = s.scalar(select(func.count()).select_from(SearchLog).where(SearchLog.created_at >= since)) or 0
            last = s.scalar(select(func.max(SearchLog.created_at)))
        if count >= self.s.search.daily_cap:
            raise SearchBudgetExhausted(f"daily search cap reached ({self.s.search.daily_cap}/24h)")
        if last is not None:
            wait = self.s.search.min_gap_s - (utcnow() - last).total_seconds()
            if wait > 0:
                await asyncio.sleep(wait)

    def seconds_until_search_allowed(self) -> float | None:
        """None if the daily cap is reached, else seconds to wait (0 = now)."""
        with self.db.session() as s:
            since = utcnow() - timedelta(days=1)
            count = s.scalar(select(func.count()).select_from(SearchLog).where(SearchLog.created_at >= since)) or 0
            last = s.scalar(select(func.max(SearchLog.created_at)))
        if count >= self.s.search.daily_cap:
            return None
        if last is None:
            return 0.0
        return max(0.0, self.s.search.min_gap_s - (utcnow() - last).total_seconds())

    def due_track_ids(self, limit: int | None = None) -> list[int]:
        now = utcnow()
        with self.db.session() as s:
            q = (
                select(Track.id)
                .where(
                    or_(
                        Track.status == TrackStatus.new,
                        Track.status.in_([TrackStatus.not_found, TrackStatus.failed])
                        & (or_(Track.next_attempt_at.is_(None), Track.next_attempt_at <= now)),
                    )
                )
                .order_by(Track.attempts, Track.created_at)
            )
            if limit:
                q = q.limit(limit)
            return list(s.scalars(q))

    async def search_track(self, track_id: int) -> TrackStatus:
        with self.db.session() as s:
            t = s.get(Track, track_id)
            if t is None:
                raise KeyError(track_id)
            want = Want(t.artist, t.title, t.mix, t.duration_s)
            queries = build_queries(want, t.search_override)
            t.status = TrackStatus.searching
            failed_keys = {(c.username, c.filename) for c in t.candidates if c.failed}

        best: dict[tuple[str, str], tuple[Scored, str]] = {}
        try:
            for q in queries:
                await self._search_gate()
                responses = await self.client.search(
                    q,
                    timeout_s=self.s.search.timeout_s,
                    response_limit=self.s.search.response_limit,
                    file_limit=self.s.search.file_limit,
                )
                with self.db.session() as s:
                    s.add(
                        SearchLog(
                            track_id=track_id,
                            query=q,
                            responses=len(responses),
                            files=sum(len(r.files) for r in responses),
                        )
                    )
                for sc in rank(want, responses, Formats.from_settings(self.s.match)):
                    key = (sc.response.username, sc.file.filename)
                    if key not in best or sc.score > best[key][0].score:
                        best[key] = (sc, q)
                top = max((sc.score for sc, _ in best.values() if sc.ok and (sc.response.username, sc.file.filename) not in failed_keys), default=0)
                log.info("search %r: %d peers, best score %.0f", q, len(responses), top)
                if top >= self.s.match.auto_threshold:
                    break
        except BaseException:
            with self.db.session() as s:  # don't leave it stuck in "searching"
                t = s.get(Track, track_id)
                if t and t.status is TrackStatus.searching:
                    t.status = TrackStatus.new if t.attempts == 0 else TrackStatus.not_found
            raise

        return self._store_candidates(track_id, list(best.values()), failed_keys)

    def _store_candidates(
        self, track_id: int, found: list[tuple[Scored, str]], failed_keys: set[tuple[str, str]]
    ) -> TrackStatus:
        ok = sorted(
            (x for x in found if x[0].ok and (x[0].response.username, x[0].file.filename) not in failed_keys),
            key=lambda x: x[0].score,
            reverse=True,
        )[: self.s.match.keep_candidates]
        near = [
            x for x in found if not x[0].ok and (x[0].response.username, x[0].file.filename) not in failed_keys
        ][: self.s.match.keep_near_misses]

        with self.db.session() as s:
            t = s.get(Track, track_id)
            s.execute(delete(Candidate).where(Candidate.track_id == track_id, Candidate.failed.is_(False)))
            for sc, q in ok + near:
                r, f = sc.response, sc.file
                s.add(
                    Candidate(
                        track_id=track_id,
                        query=q,
                        username=r.username,
                        filename=f.filename,
                        size=f.size,
                        ext=sc.ext,
                        bitrate=f.bit_rate,
                        bit_depth=f.bit_depth,
                        sample_rate=f.sample_rate,
                        length_s=f.length,
                        peer_free_slot=r.has_free_upload_slot,
                        peer_queue=r.queue_length,
                        peer_speed=r.upload_speed,
                        score=sc.score,
                        score_detail=json.dumps(sc.detail),
                        reject_reason=sc.reject,
                    )
                )
            top = ok[0][0].score if ok else 0.0
            if top >= self.s.match.auto_threshold:
                t.status, t.error = TrackStatus.matched, None
            elif top >= self.s.match.review_threshold:
                t.status, t.error = TrackStatus.needs_review, f"best match scored {top:.0f}"
            else:
                self._back_off(t, "no acceptable file found" if not near else f"no acceptable file ({len(near)} near misses)")
            return t.status

    def _back_off(self, t: Track, reason: str) -> None:
        days = self.s.match.retry_days
        t.status = TrackStatus.not_found
        t.error = reason
        t.next_attempt_at = utcnow() + timedelta(days=days[min(t.attempts, len(days) - 1)])
        t.attempts += 1

    # --------------------------------------------------------------- downloads

    def _best_candidate(self, s, track_id: int, min_score: float) -> Candidate | None:  # noqa: ANN001
        return s.scalar(
            select(Candidate)
            .where(
                Candidate.track_id == track_id,
                Candidate.reject_reason.is_(None),
                Candidate.failed.is_(False),
                Candidate.score >= min_score,
            )
            .order_by(Candidate.score.desc())
            .limit(1)
        )

    async def start_downloads(self) -> int:
        """Queue the best candidate of matched tracks, up to max_active concurrent downloads."""
        started = 0
        while True:
            with self.db.session() as s:
                active = s.scalar(select(func.count()).select_from(Download).where(Download.state.in_(ACTIVE))) or 0
                if active >= self.s.download.max_active:
                    return started
                t = s.scalar(
                    select(Track).where(Track.status == TrackStatus.matched).order_by(Track.updated_at).limit(1)
                )
                if t is None:
                    return started
                c = self._best_candidate(s, t.id, self.s.match.auto_threshold)
                if c is None:
                    self._after_failure(s, t)
                    continue
                track_id, cand_id = t.id, c.id
            if await self.download_candidate(track_id, cand_id):
                started += 1

    async def download_candidate(self, track_id: int, candidate_id: int) -> bool:
        """Queue one specific candidate (also used for manual picks)."""
        with self.db.session() as s:
            c = s.get(Candidate, candidate_id)
            if c is None or c.track_id != track_id:
                raise KeyError(candidate_id)
            username, filename, size = c.username, c.filename, c.size
        try:
            await self.client.enqueue_download(username, [(filename, size)])
        except SlskdError as e:
            log.warning("enqueue failed for %s from %s: %s", filename, username, e)
            with self.db.session() as s:
                c = s.get(Candidate, candidate_id)
                c.failed, c.fail_reason = True, f"could not queue: {e}"[:300]
                self._after_failure(s, s.get(Track, track_id))
            return False
        with self.db.session() as s:
            s.add(Download(track_id=track_id, candidate_id=candidate_id, state=DownloadState.queued, last_progress_at=utcnow()))
            t = s.get(Track, track_id)
            t.status, t.error = TrackStatus.downloading, None
        log.info("queued %s from %s", filename.replace("\\", "/").rsplit("/", 1)[-1], username)
        return True

    def _after_failure(self, s, t: Track) -> None:  # noqa: ANN001
        """A download failed (or none could start): move on to the next candidate if there is one."""
        if self._best_candidate(s, t.id, self.s.match.auto_threshold) is not None:
            t.status = TrackStatus.matched
        elif self._best_candidate(s, t.id, self.s.match.review_threshold) is not None:
            t.status, t.error = TrackStatus.needs_review, "the best files failed to download"
        else:
            self._back_off(t, "all good files failed to download")
            t.status = TrackStatus.failed

    async def poll_downloads(self) -> PollResult:
        res = PollResult()
        with self.db.session() as s:
            active = [
                (d.id, d.track_id, d.candidate.username, d.candidate.filename, d.started_at)
                for d in s.scalars(select(Download).where(Download.state.in_(ACTIVE)))
            ]
        if not active:
            return res
        transfers = await self.client.downloads()
        latest: dict[tuple[str, str], Transfer] = {}
        for tr in transfers:
            key = (tr.username, tr.filename)
            prev = latest.get(key)
            if prev is None or (tr.requested_at or utcnow()) >= (prev.requested_at or utcnow()):
                latest[key] = tr

        now = utcnow()
        for dl_id, track_id, username, filename, started_at in active:
            tr = latest.get((username, filename))
            if tr is not None and tr.requested_at and tr.requested_at < started_at - timedelta(minutes=1):
                tr = None  # an older transfer of the same file, not ours
            if tr is None:
                if now - started_at > timedelta(minutes=3):
                    self._fail_download(dl_id, "transfer disappeared from slskd")
                    res.failed += 1
                else:
                    res.active += 1
                continue

            if tr.is_complete:
                if tr.succeeded:
                    if self._import(dl_id, tr):
                        res.imported += 1
                        await self._forget_transfer(tr)  # keep slskd's list tidy
                    else:
                        res.failed += 1
                else:
                    self._fail_download(dl_id, tr.state, tr)
                    await self._forget_transfer(tr)
                    res.failed += 1
                continue

            # still going: watch for peers that queue us forever or transfers that stall
            with self.db.session() as s:
                d = s.get(Download, dl_id)
                d.slskd_transfer_id, d.slskd_state = tr.id, tr.state
                if tr.percent_complete > d.progress:
                    d.progress, d.last_progress_at = tr.percent_complete, now
                d.state = DownloadState.in_progress if tr.state == "InProgress" else DownloadState.queued
                waited = now - (d.last_progress_at or d.started_at)
                queued = "Queued" in tr.state or "Requested" in tr.state or "Initializing" in tr.state
            limit = self.s.download.queue_timeout_min if queued else self.s.download.stall_timeout_min
            if waited > timedelta(minutes=limit):
                reason = f"{'queued' if queued else 'stalled'} for over {limit} min"
                try:
                    await self.client.cancel_download(tr.username, tr.id, remove=True)
                except SlskdError as e:
                    log.warning("cancel failed: %s", e)
                self._fail_download(dl_id, reason, tr)
                res.failed += 1
            else:
                res.active += 1
        return res

    async def _forget_transfer(self, tr: Transfer) -> None:
        try:
            await self.client.cancel_download(tr.username, tr.id, remove=True)
        except SlskdError:
            pass

    def _fail_download(self, dl_id: int, reason: str, tr: Transfer | None = None) -> None:
        with self.db.session() as s:
            d = s.get(Download, dl_id)
            d.state = DownloadState.failed
            d.error = reason
            d.finished_at = utcnow()
            if tr is not None:
                d.slskd_state = tr.state
            c = d.candidate
            c.failed, c.fail_reason = True, reason[:300]
            log.info("download failed (%s): %s", reason, c.filename.replace("\\", "/").rsplit("/", 1)[-1])
            self._after_failure(s, d.track)

    def _import(self, dl_id: int, tr: Transfer) -> bool:
        with self.db.session() as s:
            d = s.get(Download, dl_id)
            t, c = d.track, d.candidate
            src = find_download(Path(self.s.slskd.downloads_dir), c.filename, c.size)
            if src is None:
                d.state, d.error = DownloadState.failed, "slskd says done but the file is not in downloads_dir"
                t.status, t.error = TrackStatus.downloaded, d.error + f" ({self.s.slskd.downloads_dir})"
                log.warning("%s: %s", t.title, d.error)
                return False
            items = sorted(t.items, key=lambda i: i.added_at)
            urls = [i.source_url for i in items if i.source_url]
            folder = next((i.source.folder for i in items if i.source.folder), None)
            dest = import_file(
                src,
                folder_for(Path(self.s.library_dir), folder),
                artist=t.artist,
                title=t.title,
                mix=t.mix,
                source_urls=urls,
                track_id=t.id,
            )
            d.state, d.finished_at, d.progress, d.slskd_state = DownloadState.succeeded, utcnow(), 100.0, tr.state
            t.status, t.local_path, t.error = TrackStatus.imported, str(dest), None
            t.soulseek_user, t.soulseek_path, t.imported_at = c.username, c.filename, utcnow()
            info = library_index.read_audio(dest)
            if info is not None:
                t.file_format, t.file_bitrate, t.file_bit_depth = info.codec, info.bitrate, info.bit_depth
                t.file_sample_rate, t.file_size, t.file_duration_s = info.sample_rate, info.size, info.duration_s
                t.file_tags = json.dumps(info.tags)
            library_index.add_file(s, dest)
            self.playlists_dirty = True
            log.info("imported %s", dest.name)
        return True

    # ------------------------------------------------------------------- tick

    async def tick(self) -> None:
        """One worker step: progress downloads, start new ones, search one due track."""
        self.mark_in_library()
        await self.poll_downloads()
        await self.start_downloads()
        if self.playlists_dirty:
            self.write_playlists()
        wait = self.seconds_until_search_allowed()
        if wait == 0:
            ids = self.due_track_ids(limit=1)
            if ids:
                status = await self.search_track(ids[0])
                log.info("track %d -> %s", ids[0], status.value)
                await self.start_downloads()
