import pytest

from unz import slskd_manager
from unz.config import Settings
from unz.db import Database
from unz.settings_store import effective, save
from unz.slskd_manager import ManagerError, SlskdManager, asset_name, process_env


@pytest.mark.parametrize(
    ("system", "machine", "name"),
    [
        ("Windows", "AMD64", "slskd-0.26.2-win-x64.zip"),
        ("Darwin", "arm64", "slskd-0.26.2-osx-arm64.zip"),
        ("Darwin", "x86_64", "slskd-0.26.2-osx-x64.zip"),
        ("Linux", "aarch64", "slskd-0.26.2-linux-arm64.zip"),
    ],
)
def test_asset_for_platform(system, machine, name):
    assert asset_name("0.26.2", system, machine) == name


def test_unknown_platform():
    with pytest.raises(ManagerError):
        asset_name("0.26.2", "Plan9", "mips")


def test_process_env_is_local_only(tmp_path):
    s = Settings(library_dir=tmp_path / "lib", slskd={"api_key": "k" * 20, "web_password": "w", "url": "http://localhost:5099"},
                 soulseek={"username": "someone", "password": "pw"})
    env = process_env(s)
    assert env["SLSKD_HTTP_IP_ADDRESS"] == "127.0.0.1" and env["SLSKD_HTTP_PORT"] == "5099"
    assert env["SLSKD_API_KEY"].startswith("cidr=127.0.0.1/32,::1/128;") and env["SLSKD_API_KEY"].endswith("k" * 20)
    assert (env["SLSKD_SLSK_USERNAME"], env["SLSKD_SLSK_PASSWORD"]) == ("someone", "pw")
    assert env["SLSKD_SHARED_DIR"] == str((tmp_path / "lib").resolve())


def manager(tmp_path, **kw) -> SlskdManager:
    s = Settings(db_path=tmp_path / "unz.db", library_dir=tmp_path / "lib", **kw)
    return SlskdManager(Database(s.db_path), s)


async def test_running_slskd_is_used_as_is(tmp_path, monkeypatch):
    async def ok(url, key):
        return "ok"

    monkeypatch.setattr(slskd_manager, "probe", ok)
    m = manager(tmp_path)
    await m.run()
    assert m.status == "external" and m.ready and not m.managed


async def test_wrong_key_for_running_slskd(tmp_path, monkeypatch):
    async def unauthorized(url, key):
        return "unauthorized"

    monkeypatch.setattr(slskd_manager, "probe", unauthorized)
    m = manager(tmp_path)
    await m.run()
    assert m.status == "error" and "API key" in m.message


async def test_no_slskd_and_no_account_asks_for_setup(tmp_path, monkeypatch):
    async def down(url, key):
        return "down"

    monkeypatch.setattr(slskd_manager, "probe", down)
    m = manager(tmp_path)
    await m.run()
    assert m.status == "needs_setup" and not m.ready
    m2 = manager(tmp_path, slskd={"mode": "external"})
    await m2.run()
    assert m2.status == "error"


async def test_start_generates_secrets_and_spawns(tmp_path, monkeypatch):
    m = manager(tmp_path, soulseek={"username": "someone", "password": "pw"})
    spawned = {}

    async def fake_binary(version):
        return tmp_path / "slskd"

    async def fake_wait(s):
        m._set("running")

    monkeypatch.setattr(m, "_ensure_binary", fake_binary)
    monkeypatch.setattr(m, "_spawn", lambda exe, s: spawned.update(exe=exe, s=s))
    monkeypatch.setattr(m, "_wait_ready", fake_wait)
    await m.start()
    assert m.status == "running" and spawned["exe"] == tmp_path / "slskd"
    eff = effective(m.db, m.base)
    assert len(eff.slskd.api_key) >= 16 and eff.slskd.web_password
    assert spawned["s"].slskd.api_key == eff.slskd.api_key
    key = eff.slskd.api_key
    save(m.db, {"soulseek.password": "new"})
    await m.start()  # secrets are generated once
    assert effective(m.db, m.base).slskd.api_key == key


def test_setup_suggests_music_folder_for_default_library(tmp_path):
    from fastapi.testclient import TestClient

    from unz.web.app import create_app

    app = create_app(Settings(db_path=tmp_path / "unz.db"), start_worker=False)
    with TestClient(app) as c:
        assert "Music" in c.get("/setup").text
