"""Database schema.

A Track is one piece of music we want, deduplicated across sources by its
normalized key. SourceItems link tracks to the lists they came from.
Candidates are Soulseek files found for a track; Downloads are attempts to
fetch one of them through slskd.
"""

from __future__ import annotations

import enum
from datetime import UTC, datetime

from sqlalchemy import (
    Boolean,
    DateTime,
    Enum,
    Float,
    ForeignKey,
    Integer,
    String,
    Text,
    TypeDecorator,
    UniqueConstraint,
)
from sqlalchemy.orm import DeclarativeBase, Mapped, mapped_column, relationship


def utcnow() -> datetime:
    return datetime.now(UTC)


class UTCDateTime(TypeDecorator):
    """SQLite has no time zones: store naive UTC, hand back aware UTC."""

    impl = DateTime
    cache_ok = True

    def process_bind_param(self, value, dialect):  # noqa: ANN001, ANN201
        if value is not None and value.tzinfo is not None:
            value = value.astimezone(UTC).replace(tzinfo=None)
        return value

    def process_result_value(self, value, dialect):  # noqa: ANN001, ANN201
        return value.replace(tzinfo=UTC) if value is not None else None


class Base(DeclarativeBase):
    pass


class SourceKind(enum.StrEnum):
    youtube = "youtube"  # playlist or single video
    soundcloud = "soundcloud"  # likes or a set
    bandcamp_wishlist = "bandcamp_wishlist"


class TrackStatus(enum.StrEnum):
    new = "new"
    searching = "searching"
    matched = "matched"
    needs_review = "needs_review"
    not_found = "not_found"
    downloading = "downloading"
    downloaded = "downloaded"
    imported = "imported"
    in_library = "in_library"  # a matching file already exists in the library or a scanned folder
    failed = "failed"
    ignored = "ignored"


class DownloadState(enum.StrEnum):
    queued = "queued"
    in_progress = "in_progress"
    succeeded = "succeeded"
    failed = "failed"
    cancelled = "cancelled"


class Source(Base):
    __tablename__ = "sources"

    id: Mapped[int] = mapped_column(primary_key=True)
    kind: Mapped[SourceKind] = mapped_column(Enum(SourceKind, native_enum=False))
    url: Mapped[str] = mapped_column(String, unique=True)
    name: Mapped[str | None] = mapped_column(String)
    enabled: Mapped[bool] = mapped_column(Boolean, default=True)
    folder: Mapped[str | None] = mapped_column(String)  # library subfolder (or absolute path) for its tracks
    last_synced_at: Mapped[datetime | None] = mapped_column(UTCDateTime())
    created_at: Mapped[datetime] = mapped_column(UTCDateTime(), default=utcnow)

    items: Mapped[list[SourceItem]] = relationship(back_populates="source", cascade="all, delete-orphan")


class Track(Base):
    __tablename__ = "tracks"

    id: Mapped[int] = mapped_column(primary_key=True)
    key: Mapped[str] = mapped_column(String, unique=True, index=True)  # normalized artist|title|mix
    artist: Mapped[str] = mapped_column(String)
    title: Mapped[str] = mapped_column(String)
    mix: Mapped[str | None] = mapped_column(String)
    duration_s: Mapped[float | None] = mapped_column(Float)
    artwork_url: Mapped[str | None] = mapped_column(String)
    kind: Mapped[str] = mapped_column(String, default="track")  # track | set | release (see normalize.py)

    status: Mapped[TrackStatus] = mapped_column(
        Enum(TrackStatus, native_enum=False), default=TrackStatus.new, index=True
    )
    search_override: Mapped[str | None] = mapped_column(String)  # manual query from the dashboard
    local_path: Mapped[str | None] = mapped_column(String)
    force_download: Mapped[bool] = mapped_column(Boolean, default=False)  # ignore an existing library copy
    error: Mapped[str | None] = mapped_column(Text)

    # the downloaded file (filled on import)
    file_format: Mapped[str | None] = mapped_column(String)
    file_bitrate: Mapped[int | None] = mapped_column(Integer)  # kbps
    file_bit_depth: Mapped[int | None] = mapped_column(Integer)
    file_sample_rate: Mapped[int | None] = mapped_column(Integer)
    file_size: Mapped[int | None] = mapped_column(Integer)
    file_duration_s: Mapped[float | None] = mapped_column(Float)
    file_tags: Mapped[str | None] = mapped_column(Text)  # JSON: album, label, year, genre... as in the file
    soulseek_user: Mapped[str | None] = mapped_column(String)
    soulseek_path: Mapped[str | None] = mapped_column(String)
    imported_at: Mapped[datetime | None] = mapped_column(UTCDateTime())
    attempts: Mapped[int] = mapped_column(Integer, default=0)
    next_attempt_at: Mapped[datetime | None] = mapped_column(UTCDateTime())
    created_at: Mapped[datetime] = mapped_column(UTCDateTime(), default=utcnow)
    updated_at: Mapped[datetime] = mapped_column(UTCDateTime(), default=utcnow, onupdate=utcnow)

    items: Mapped[list[SourceItem]] = relationship(back_populates="track")
    candidates: Mapped[list[Candidate]] = relationship(back_populates="track", cascade="all, delete-orphan")
    downloads: Mapped[list[Download]] = relationship(back_populates="track", cascade="all, delete-orphan")


class SourceItem(Base):
    __tablename__ = "source_items"
    __table_args__ = (UniqueConstraint("source_id", "external_id"),)

    id: Mapped[int] = mapped_column(primary_key=True)
    source_id: Mapped[int] = mapped_column(ForeignKey("sources.id", ondelete="CASCADE"))
    track_id: Mapped[int] = mapped_column(ForeignKey("tracks.id"))
    external_id: Mapped[str] = mapped_column(String)
    source_url: Mapped[str | None] = mapped_column(String)
    raw_title: Mapped[str | None] = mapped_column(String)  # title as the source showed it
    position: Mapped[int | None] = mapped_column(Integer)  # order in the list (0 = first)
    meta: Mapped[str | None] = mapped_column(Text)  # JSON: uploader, genre, release date, label, ids...
    added_at: Mapped[datetime] = mapped_column(UTCDateTime(), default=utcnow)
    removed_at: Mapped[datetime | None] = mapped_column(UTCDateTime())

    source: Mapped[Source] = relationship(back_populates="items")
    track: Mapped[Track] = relationship(back_populates="items")


class Candidate(Base):
    __tablename__ = "candidates"
    __table_args__ = (UniqueConstraint("track_id", "username", "filename"),)

    id: Mapped[int] = mapped_column(primary_key=True)
    track_id: Mapped[int] = mapped_column(ForeignKey("tracks.id", ondelete="CASCADE"), index=True)
    query: Mapped[str] = mapped_column(String)
    username: Mapped[str] = mapped_column(String)
    filename: Mapped[str] = mapped_column(String)
    size: Mapped[int] = mapped_column(Integer)
    ext: Mapped[str | None] = mapped_column(String)
    bitrate: Mapped[int | None] = mapped_column(Integer)
    bit_depth: Mapped[int | None] = mapped_column(Integer)
    sample_rate: Mapped[int | None] = mapped_column(Integer)
    length_s: Mapped[float | None] = mapped_column(Float)
    peer_free_slot: Mapped[bool | None] = mapped_column(Boolean)
    peer_queue: Mapped[int | None] = mapped_column(Integer)
    peer_speed: Mapped[int | None] = mapped_column(Integer)
    score: Mapped[float] = mapped_column(Float, default=0.0)
    score_detail: Mapped[str | None] = mapped_column(Text)  # JSON breakdown for the review page
    reject_reason: Mapped[str | None] = mapped_column(String)  # matcher says no (shown as a near miss)
    failed: Mapped[bool] = mapped_column(Boolean, default=False)  # download was tried and failed
    fail_reason: Mapped[str | None] = mapped_column(String)
    created_at: Mapped[datetime] = mapped_column(UTCDateTime(), default=utcnow)

    track: Mapped[Track] = relationship(back_populates="candidates")


class Download(Base):
    __tablename__ = "downloads"

    id: Mapped[int] = mapped_column(primary_key=True)
    track_id: Mapped[int] = mapped_column(ForeignKey("tracks.id", ondelete="CASCADE"), index=True)
    candidate_id: Mapped[int] = mapped_column(ForeignKey("candidates.id", ondelete="CASCADE"))
    slskd_transfer_id: Mapped[str | None] = mapped_column(String)
    state: Mapped[DownloadState] = mapped_column(
        Enum(DownloadState, native_enum=False), default=DownloadState.queued
    )
    slskd_state: Mapped[str | None] = mapped_column(String)  # raw state string from slskd
    progress: Mapped[float] = mapped_column(Float, default=0.0)  # percent
    last_progress_at: Mapped[datetime | None] = mapped_column(UTCDateTime())
    error: Mapped[str | None] = mapped_column(String)
    started_at: Mapped[datetime] = mapped_column(UTCDateTime(), default=utcnow)
    finished_at: Mapped[datetime | None] = mapped_column(UTCDateTime())

    track: Mapped[Track] = relationship(back_populates="downloads")
    candidate: Mapped[Candidate] = relationship()


class SearchLog(Base):
    """Every Soulseek search we ran: rate limiting and history."""

    __tablename__ = "search_log"

    id: Mapped[int] = mapped_column(primary_key=True)
    track_id: Mapped[int | None] = mapped_column(ForeignKey("tracks.id", ondelete="SET NULL"))
    query: Mapped[str] = mapped_column(String)
    responses: Mapped[int] = mapped_column(Integer, default=0)
    files: Mapped[int] = mapped_column(Integer, default=0)
    created_at: Mapped[datetime] = mapped_column(UTCDateTime(), default=utcnow, index=True)


class LibraryFile(Base):
    """An audio file found in the library or an extra scanned folder."""

    __tablename__ = "library_files"

    id: Mapped[int] = mapped_column(primary_key=True)
    path: Mapped[str] = mapped_column(String, unique=True)
    key: Mapped[str] = mapped_column(String, index=True)  # same normalization as Track.key
    artist: Mapped[str | None] = mapped_column(String)
    title: Mapped[str | None] = mapped_column(String)
    mix: Mapped[str | None] = mapped_column(String)
    ext: Mapped[str | None] = mapped_column(String)
    duration_s: Mapped[float | None] = mapped_column(Float)
    bitrate: Mapped[int | None] = mapped_column(Integer)
    bit_depth: Mapped[int | None] = mapped_column(Integer)
    sample_rate: Mapped[int | None] = mapped_column(Integer)
    size: Mapped[int] = mapped_column(Integer, default=0)
    mtime: Mapped[float] = mapped_column(Float, default=0.0)
    tags: Mapped[str | None] = mapped_column(Text)  # JSON
    scanned_at: Mapped[datetime] = mapped_column(UTCDateTime(), default=utcnow)


class AppSetting(Base):
    """Settings changed from the dashboard; they override config.toml."""

    __tablename__ = "app_settings"

    key: Mapped[str] = mapped_column(String, primary_key=True)  # dotted path, e.g. "match.lossless_formats"
    value: Mapped[str] = mapped_column(Text)  # JSON
