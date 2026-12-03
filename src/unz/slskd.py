"""Thin async client for the slskd REST API (https://github.com/slskd/slskd).

Only the endpoints unz needs. The running instance documents the full API at
<slskd-url>/swagger.
"""

from __future__ import annotations

import asyncio
import time
import uuid
from datetime import UTC, datetime
from typing import Any
from urllib.parse import quote

import httpx
from pydantic import BaseModel, ConfigDict, Field, field_validator
from pydantic.alias_generators import to_camel


class _Model(BaseModel):
    model_config = ConfigDict(alias_generator=to_camel, populate_by_name=True, extra="ignore")


class SearchFile(_Model):
    filename: str
    size: int
    extension: str | None = None
    bit_rate: int | None = None
    bit_depth: int | None = None
    sample_rate: int | None = None
    length: int | None = None  # seconds
    is_variable_bit_rate: bool | None = None


class SearchResponse(_Model):
    username: str
    files: list[SearchFile] = Field(default_factory=list)
    locked_files: list[SearchFile] = Field(default_factory=list)
    has_free_upload_slot: bool = False
    queue_length: int = 0
    upload_speed: int = 0


class Search(_Model):
    id: str
    search_text: str
    state: str
    is_complete_flag: bool = Field(False, alias="isComplete")
    response_count: int = 0
    file_count: int = 0

    @property
    def is_complete(self) -> bool:
        # state is a flags enum rendered like "Completed, TimedOut"
        return self.is_complete_flag or self.state.startswith("Completed")


class Transfer(_Model):
    id: str
    username: str
    filename: str
    size: int
    state: str  # e.g. "Queued, Remotely", "InProgress", "Completed, Succeeded", "Completed, Errored"
    bytes_transferred: int = 0
    percent_complete: float = 0.0
    average_speed: float = 0.0
    place_in_queue: int | None = None
    exception: str | None = None
    requested_at: datetime | None = None
    enqueued_at: datetime | None = None
    started_at: datetime | None = None
    ended_at: datetime | None = None

    @field_validator("requested_at", "enqueued_at", "started_at", "ended_at")
    @classmethod
    def _utc(cls, v: datetime | None) -> datetime | None:
        return v.replace(tzinfo=UTC) if v is not None and v.tzinfo is None else v

    @property
    def is_complete(self) -> bool:
        return self.state.startswith("Completed")

    @property
    def succeeded(self) -> bool:
        return self.state == "Completed, Succeeded"


class SlskdError(RuntimeError):
    pass


def _seg(value: str) -> str:
    """Percent-encode a path segment (Soulseek usernames may contain spaces etc.)."""
    return quote(value, safe="")


class SlskdClient:
    def __init__(
        self,
        base_url: str,
        api_key: str,
        *,
        timeout: float = 30.0,
        transport: httpx.AsyncBaseTransport | None = None,
    ):
        self.base_url, self.api_key = base_url, api_key
        self._http = httpx.AsyncClient(
            base_url=base_url.rstrip("/") + "/api/v0",
            headers={"X-API-Key": api_key},
            timeout=timeout,
            transport=transport,
        )

    async def __aenter__(self) -> SlskdClient:
        return self

    async def __aexit__(self, *exc: object) -> None:
        await self.aclose()

    async def aclose(self) -> None:
        await self._http.aclose()

    async def _request(self, method: str, path: str, **kwargs: Any) -> Any:
        try:
            r = await self._http.request(method, path, **kwargs)
        except httpx.HTTPError as e:
            raise SlskdError(f"cannot reach slskd at {self._http.base_url}: {e}") from e
        if r.status_code == 401:
            raise SlskdError("slskd rejected the API key (401). Check UNZ_SLSKD__API_KEY in .env and restart slskd")
        if r.is_error:
            raise SlskdError(f"slskd {method} {path} -> {r.status_code}: {r.text[:300]}")
        if not r.content:
            return None
        return r.json()

    # --- application -------------------------------------------------------

    async def application(self) -> dict[str, Any]:
        """Version, Soulseek server connection state, logged-in user, etc."""
        return await self._request("GET", "/application")

    # --- searches ----------------------------------------------------------

    async def start_search(
        self,
        text: str,
        *,
        timeout_s: int = 15,
        response_limit: int = 100,
        file_limit: int = 10000,
    ) -> Search:
        body = {
            "id": str(uuid.uuid4()),
            "searchText": text,
            "searchTimeout": timeout_s * 1000,  # milliseconds, whatever swagger says (verified on 0.26.2)
            "responseLimit": response_limit,
            "fileLimit": file_limit,
        }
        return Search.model_validate(await self._request("POST", "/searches", json=body))

    async def get_search(self, search_id: str) -> Search:
        return Search.model_validate(await self._request("GET", f"/searches/{search_id}"))

    async def search_responses(self, search_id: str) -> list[SearchResponse]:
        data = await self._request("GET", f"/searches/{search_id}/responses")
        return [SearchResponse.model_validate(x) for x in data or []]

    async def delete_search(self, search_id: str) -> None:
        await self._request("DELETE", f"/searches/{search_id}")

    async def search(
        self,
        text: str,
        *,
        timeout_s: int = 15,
        response_limit: int = 100,
        file_limit: int = 10000,
        poll_s: float = 1.0,
        cleanup: bool = True,
    ) -> list[SearchResponse]:
        """Run a search to completion and return all peer responses."""
        s = await self.start_search(
            text, timeout_s=timeout_s, response_limit=response_limit, file_limit=file_limit
        )
        deadline = time.monotonic() + timeout_s + 30
        try:
            while not s.is_complete:
                if time.monotonic() > deadline:
                    raise SlskdError(f"search {s.id} did not complete in time")
                await asyncio.sleep(poll_s)
                s = await self.get_search(s.id)
            return await self.search_responses(s.id)
        finally:
            if cleanup:
                try:
                    await self.delete_search(s.id)
                except SlskdError:
                    pass

    # --- downloads ---------------------------------------------------------

    async def enqueue_download(self, username: str, files: list[tuple[str, int]]) -> Any:
        body = [{"filename": f, "size": size} for f, size in files]
        return await self._request("POST", f"/transfers/downloads/{_seg(username)}", json=body)

    async def downloads(self, username: str | None = None) -> list[Transfer]:
        if username:
            data = await self._request("GET", f"/transfers/downloads/{_seg(username)}")
            users = [data] if data else []
        else:
            users = await self._request("GET", "/transfers/downloads") or []
        return [
            Transfer.model_validate(f)
            for u in users
            for d in u.get("directories", [])
            for f in d.get("files", [])
        ]

    async def cancel_download(self, username: str, transfer_id: str, *, remove: bool = False) -> None:
        await self._request(
            "DELETE",
            f"/transfers/downloads/{_seg(username)}/{transfer_id}",
            params={"remove": str(remove).lower()},
        )
