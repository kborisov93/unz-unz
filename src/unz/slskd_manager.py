"""Run slskd ourselves, so neither Docker nor a config file is needed.

In "auto" mode an slskd already answering at [slskd] url (e.g. the Docker one) is used as is.
Otherwise the official slskd release for this computer is downloaded once into data/slskd-bin/
and started in the background, bound to localhost, with the Soulseek account from the setup page.
"""

from __future__ import annotations

import asyncio
import logging
import os
import platform
import secrets
import shutil
import subprocess
import sys
import zipfile
from pathlib import Path
from urllib.parse import urlparse

import httpx

from unz import settings_store
from unz.config import Settings
from unz.db import Database

log = logging.getLogger(__name__)

RELEASES = "https://github.com/slskd/slskd/releases/download"
BIN_ROOT = Path("data/slskd-bin")
START_TIMEOUT_S = 120


class ManagerError(RuntimeError):
    pass


def asset_name(version: str, system: str | None = None, machine: str | None = None) -> str:
    """The slskd release zip for this OS and CPU, e.g. slskd-0.26.2-win-x64.zip."""
    system = system or platform.system()
    machine = (machine or platform.machine()).lower()
    os_name = {"Windows": "win", "Darwin": "osx", "Linux": "linux"}.get(system)
    arch = {"x86_64": "x64", "amd64": "x64", "arm64": "arm64", "aarch64": "arm64", "armv7l": "arm"}.get(machine)
    if not os_name or not arch:
        raise ManagerError(f"no slskd build for {system} {machine}; run slskd yourself (see README)")
    return f"slskd-{version}-{os_name}-{arch}.zip"


def executable(bin_dir: Path) -> Path:
    return bin_dir / ("slskd.exe" if sys.platform == "win32" else "slskd")


def http_port(url: str) -> int:
    return urlparse(url).port or 5030


def process_env(s: Settings) -> dict[str, str]:
    """slskd's configuration, as environment variables (nothing is written to its config file)."""
    return {
        "SLSKD_HTTP_IP_ADDRESS": "127.0.0.1",  # only this computer can reach the web UI / API
        "SLSKD_HTTP_PORT": str(http_port(s.slskd.url)),
        "SLSKD_NO_HTTPS": "true",
        # primary key = Administrator; only accepted from this computer
        "SLSKD_API_KEY": f"cidr=127.0.0.1/32,::1/128;{s.slskd.api_key}",
        "SLSKD_USERNAME": "slskd",
        "SLSKD_PASSWORD": s.slskd.web_password,
        "SLSKD_SLSK_USERNAME": s.soulseek.username,
        "SLSKD_SLSK_PASSWORD": s.soulseek.password,
        "SLSKD_SLSK_LISTEN_PORT": str(s.slskd.listen_port),
        "SLSKD_SHARED_DIR": str(Path(s.library_dir).expanduser().resolve()),
        "SLSKD_DOWNLOADS_DIR": str(Path(s.slskd.downloads_dir).resolve()),
        "SLSKD_NO_LOGO": "true",
        "DOTNET_SYSTEM_GLOBALIZATION_INVARIANT": "1",  # Linux without libicu
    }


async def probe(url: str, api_key: str) -> str:
    """'ok', 'unauthorized' (some slskd is there but rejects the key) or 'down'."""
    try:
        async with httpx.AsyncClient(timeout=3) as c:
            r = await c.get(url.rstrip("/") + "/api/v0/application", headers={"X-API-Key": api_key or "-"})
    except httpx.HTTPError:
        return "down"
    if r.status_code == 200:
        return "ok"
    return "unauthorized" if r.status_code in (401, 403) else "down"


class SlskdManager:
    """Owns the slskd process when unz runs it. `status` and `message` are shown on the dashboard."""

    def __init__(self, db: Database, base: Settings):
        self.db, self.base = db, base
        self.status = "checking"  # checking|external|needs_setup|downloading|starting|running|stopped|error
        self.message = ""
        self.progress = 0.0
        self.warning = ""  # e.g. running but the Soulseek login failed
        self.proc: subprocess.Popen | None = None
        self._log_file = None
        self._lock = asyncio.Lock()

    @property
    def ready(self) -> bool:
        return self.status in ("external", "running")

    @property
    def managed(self) -> bool:
        return self.status not in ("checking", "external")

    def settings(self) -> Settings:
        return settings_store.effective(self.db, self.base)

    def _set(self, status: str, message: str = "") -> None:
        self.status, self.message = status, message
        if message:
            (log.warning if status == "error" else log.info)("slskd: %s", message)

    # ------------------------------------------------------------- lifecycle

    async def run(self) -> None:
        """Called once at startup: use a running slskd, or start our own."""
        s = self.settings()
        if s.slskd.mode != "managed":
            state = await probe(s.slskd.url, s.slskd.api_key)
            if state == "ok":
                self._set("external", f"using the slskd at {s.slskd.url}")
                return
            if state == "unauthorized":
                self._set("error", f"an slskd at {s.slskd.url} rejects unz's API key ([slskd] api_key)")
                return
            if s.slskd.mode == "external":
                self._set("error", f"no slskd at {s.slskd.url}; start it, or set [slskd] mode = \"auto\"")
                return
        await self.start()

    async def start(self) -> None:
        async with self._lock:
            if self.proc and self.proc.poll() is None:
                return
            s = self.settings()
            if not (s.soulseek.username and s.soulseek.password):
                self._set("needs_setup", "enter your Soulseek account on the setup page")
                return
            s = self._ensure_secrets(s)
            try:
                exe = await self._ensure_binary(s.slskd.version)
                self._spawn(exe, s)
                await self._wait_ready(s)
            except (ManagerError, OSError, httpx.HTTPError) as e:
                self._set("error", str(e))

    async def stop(self) -> None:
        async with self._lock:
            proc, self.proc = self.proc, None
            if proc and proc.poll() is None:
                proc.terminate()
                try:
                    await asyncio.to_thread(proc.wait, 15)
                except subprocess.TimeoutExpired:
                    proc.kill()
            if self._log_file:
                self._log_file.close()
                self._log_file = None
            if self.managed:
                self.status = "stopped"

    async def restart(self) -> None:
        """After the Soulseek account or library folder changed. Does nothing for an external slskd."""
        if self.status == "external":
            return
        await self.stop()
        await self.start()

    # --------------------------------------------------------------- helpers

    def _ensure_secrets(self, s: Settings) -> Settings:
        new = {}
        if not s.slskd.api_key:
            new["slskd.api_key"] = secrets.token_urlsafe(32)
        if not s.slskd.web_password:
            new["slskd.web_password"] = secrets.token_urlsafe(12)
        if new:
            settings_store.save(self.db, new)
            s = self.settings()
        return s

    async def _ensure_binary(self, version: str) -> Path:
        name = asset_name(version)
        bin_dir = BIN_ROOT / name.removesuffix(".zip")
        exe = executable(bin_dir)
        if exe.is_file():
            return exe
        self._set("downloading", f"downloading the Soulseek client ({name}, about 55 MB; only once)")
        BIN_ROOT.mkdir(parents=True, exist_ok=True)
        part = BIN_ROOT / (name + ".part")
        async with httpx.AsyncClient(follow_redirects=True, timeout=httpx.Timeout(30, read=120)) as c:
            async with c.stream("GET", f"{RELEASES}/{version}/{name}") as r:
                if r.status_code != 200:
                    raise ManagerError(f"could not download {name}: HTTP {r.status_code}")
                total = int(r.headers.get("content-length") or 0)
                done = 0
                with part.open("wb") as f:
                    async for chunk in r.aiter_bytes(1 << 16):
                        f.write(chunk)
                        done += len(chunk)
                        self.progress = done / total if total else 0.0
        tmp = BIN_ROOT / (name + ".tmp")
        shutil.rmtree(tmp, ignore_errors=True)
        try:
            with zipfile.ZipFile(part) as z:
                await asyncio.to_thread(z.extractall, tmp)  # extractall drops absolute and ".." paths
        except zipfile.BadZipFile as e:
            raise ManagerError(f"the downloaded {name} is damaged; it will be fetched again next start") from e
        finally:
            part.unlink(missing_ok=True)
        if not executable(tmp).is_file():
            shutil.rmtree(tmp, ignore_errors=True)
            raise ManagerError(f"{name} has no slskd program in it")
        executable(tmp).chmod(0o755)
        shutil.rmtree(bin_dir, ignore_errors=True)
        tmp.rename(bin_dir)
        self.progress = 1.0
        return exe

    def _spawn(self, exe: Path, s: Settings) -> None:
        app_dir = Path(s.slskd.app_dir).resolve()
        app_dir.mkdir(parents=True, exist_ok=True)
        Path(s.library_dir).expanduser().mkdir(parents=True, exist_ok=True)
        self._log_file = (app_dir / "unz-managed.log").open("ab")
        # same console / process group as unz: closing the window stops slskd too
        self.proc = subprocess.Popen(
            [str(exe.resolve()), "--app-dir", str(app_dir)],
            cwd=str(exe.parent.resolve()),
            env={**os.environ, **process_env(s)},
            stdin=subprocess.DEVNULL,
            stdout=self._log_file,
            stderr=subprocess.STDOUT,
        )
        self._set("starting", "starting the Soulseek client")

    async def _check_login(self, s: Settings, wait_s: int = 30) -> None:
        """Logging in takes a few seconds after start; a wrong password shows up here."""
        self.warning = ""
        state = "?"
        for _ in range(wait_s):
            try:
                async with httpx.AsyncClient(timeout=3) as c:
                    r = await c.get(s.slskd.url.rstrip("/") + "/api/v0/application", headers={"X-API-Key": s.slskd.api_key})
                server = r.json().get("server") or {}
            except (httpx.HTTPError, ValueError):
                server = {}
            if server.get("isLoggedIn"):
                log.info("slskd: logged in to Soulseek as %s", s.soulseek.username)
                return
            state = server.get("state") or state
            await asyncio.sleep(1)
        self.warning = (f"the Soulseek client is running but could not log in as {s.soulseek.username} "
                        f"(state: {state}). The name may be taken with another password: check the setup page.")
        log.warning("slskd: %s", self.warning)

    async def _wait_ready(self, s: Settings) -> None:
        for _ in range(START_TIMEOUT_S):
            if self.proc is None or self.proc.poll() is not None:
                raise ManagerError(f"slskd stopped right away; see {Path(s.slskd.app_dir) / 'unz-managed.log'}")
            if await probe(s.slskd.url, s.slskd.api_key) == "ok":
                self._set("running", "Soulseek client running")
                await self._check_login(s)
                return
            await asyncio.sleep(1)
        raise ManagerError(f"slskd did not start within {START_TIMEOUT_S}s; see {Path(s.slskd.app_dir) / 'unz-managed.log'}")
