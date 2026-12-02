"""stdio hub：聚合、命名空间、路由、工具面、故障隔离、凭据。"""

import asyncio
import json
import os
import stat
import sys
from pathlib import Path

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client

from okdokit import mcp as registry

FIXTURE = Path(__file__).parent / "fixtures" / "fake_mcp.py"


def add_fake(name, marker=None, read_only=True, extra_env=None):
    env = [f"FAKE_NAME={marker or name}"] + list(extra_env or [])
    registry.add({"name": name, "command": sys.executable, "args": [str(FIXTURE)],
                  "env": env, "read_only": read_only})


def run_hub(home, profile, action, timeout=60):
    async def main():
        env = {**os.environ, "OKDO_HOME": str(home)}
        params = StdioServerParameters(
            command=sys.executable,
            args=["-m", "okdokit.cli", "mcp", "serve", "--profile", profile],
            env=env)
        async with asyncio.timeout(timeout):
            async with stdio_client(params) as (read, write):
                async with ClientSession(read, write) as session:
                    await session.initialize()
                    return await action(session)
    return asyncio.run(main())


def names(session):
    async def _go():
        listed = await session.list_tools()
        return [t.name for t in listed.tools]
    return _go()


def test_tools_are_namespaced(okdo_home):
    add_fake("a")
    add_fake("b")
    tools = run_hub(okdo_home, "agent", names)
    assert "a__search" in tools and "b__search" in tools
    assert "search" not in tools


def test_call_routes_to_the_right_upstream(okdo_home):
    add_fake("a")
    add_fake("b")

    async def call(session):
        res = await session.call_tool("b__search", {"q": "hi"})
        return res.content[0].text

    assert run_hub(okdo_home, "agent", call) == "b:search:hi"


def test_gate_profile_hides_write_servers(okdo_home):
    add_fake("ro")
    add_fake("rw", read_only=False)
    tools = run_hub(okdo_home, "gate", names)
    assert any(t.startswith("ro__") for t in tools)
    assert not any(t.startswith("rw__") for t in tools)


def test_broken_upstream_does_not_break_the_hub(okdo_home):
    registry.add({"name": "broken", "command": "/nonexistent-okdo-test", "args": []})
    add_fake("good")
    tools = run_hub(okdo_home, "agent", names)
    assert "good__search" in tools
    assert not any(t.startswith("broken__") for t in tools)


def test_hub_secrets_are_injected_but_never_listed(okdo_home, monkeypatch):
    add_fake("a")
    secrets = okdo_home / "secrets"
    secrets.mkdir(exist_ok=True)
    path = secrets / "a.json"
    path.write_text(json.dumps({"SECRET_TOKEN": "SENTINEL-XYZ"}), encoding="utf-8")
    path.chmod(0o600)
    assert stat.S_IMODE(path.stat().st_mode) == 0o600

    async def probe(session):
        listed = await session.list_tools()
        blob = json.dumps([t.model_dump() for t in listed.tools], default=str)
        res = await session.call_tool("a__env_token", {})
        return blob, res.content[0].text

    blob, token = run_hub(okdo_home, "agent", probe)
    assert token == "SENTINEL-XYZ"
    assert "SENTINEL-XYZ" not in blob


def test_stuck_upstream_times_out_but_others_survive(okdo_home, monkeypatch):
    # 3s 而不是 1s：Python 冷启动在负载下可能超过 1s，会把好上游一起判超时
    monkeypatch.setenv("OKDO_HUB_CONNECT_TIMEOUT", "3")
    add_fake("stuck", extra_env=["FAKE_STUCK=5"])
    add_fake("good")
    tools = run_hub(okdo_home, "agent", names)
    assert "good__search" in tools
    assert not any(t.startswith("stuck__") for t in tools)


def test_upstream_failure_is_logged(okdo_home, monkeypatch):
    monkeypatch.setenv("OKDO_HUB_CONNECT_TIMEOUT", "3")
    add_fake("stuck", extra_env=["FAKE_STUCK=5"])
    add_fake("good")
    run_hub(okdo_home, "agent", names)
    log = (okdo_home / "log.jsonl").read_text(encoding="utf-8")
    assert "upstream_failed" in log and "stuck" in log