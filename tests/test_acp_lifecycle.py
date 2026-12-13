"""Exercise the real stdio boundary with an isolated, deterministic ACP peer."""
import json
import sys
from pathlib import Path

import pytest

from okron import agents, cli, runtime

PEER = Path(__file__).parent / "fixtures" / "fake_acp.py"


def register(tmp_path, load="yes"):
    return agents.add({"name": "peer", "protocol": "acp", "command": sys.executable,
                       "args": [str(PEER)], "mcp_hub": "gate",
                       "env": [f"FAKE_ACP_TRACE={tmp_path / 'trace'}", f"FAKE_ACP_LOAD={load}"]})


def messages(root, method):
    rows = (json.loads(line) for line in (root / "trace").read_text().splitlines())
    return [row for row in rows if row["method"] == method]


def test_hub_is_opt_in_and_passes_only_local_launch_config(okdo_home, tmp_path):
    assert cli.main(["agent", "add", "peer", "--protocol", "acp", "--command", sys.executable,
                     "--args", str(PEER), "--env", f"FAKE_ACP_TRACE={tmp_path / 'trace'}",
                     "--mcp-hub", "gate"]) == 0
    spec = agents.load("peer")
    assert agents.spawn(spec, "hi")["status"] == "ok"
    plain = dict(spec, mcp_hub=None)
    assert agents.spawn(plain, "hi")["status"] == "ok"
    enabled, disabled = messages(tmp_path, "session/new")
    assert enabled["params"]["mcpServers"] == [
        {"name": "okron", "command": sys.executable, "args": ["-m", "okron.cli", "--home",
         str(okdo_home.resolve()), "mcp", "serve", "--profile", "gate"], "env": []}]
    assert disabled["params"]["mcpServers"] == []
    with pytest.raises(SystemExit):
        agents.add({"name": "cli", "command": "cat", "prompt_mode": "stdin", "mcp_hub": "agent"})


@pytest.mark.parametrize("capability,action", [("yes", "loaded"), ("reject", "fallback"), ("", "fallback")])
def test_restart_loads_only_when_supported_and_records_fallback(okdo_home, tmp_path, capability, action):
    spec = register(tmp_path, capability)
    state = tmp_path / "session.json"
    with runtime.AcpRunner(state) as runner:
        assert runner(spec, "first")["session_action"] == "new"
        assert runner(spec, "second")["session_action"] == "reused"
    with runtime.AcpRunner(state) as runner:
        result = runner(spec, "third")
        assert result["session_action"] == action
        assert result["status"] == "ok"
        assert "replayed text" not in result["stdout"]
    opened = messages(tmp_path, "session/new")
    assert len(opened) == (1 if capability == "yes" else 2)
    loaded = messages(tmp_path, "session/load")
    assert len(loaded) == int(bool(capability))
    if loaded:
        assert loaded[0]["params"]["sessionId"] == "s1"
        assert loaded[0]["params"]["mcpServers"] == opened[0]["params"]["mcpServers"]
    assert len(messages(tmp_path, "session/prompt")) == 3


def test_crash_does_not_replay_prompt_and_changed_config_starts_fresh(okdo_home, tmp_path):
    spec = register(tmp_path)
    with runtime.AcpRunner(tmp_path / "session.json") as runner:
        assert runner(spec, "first")["status"] == "ok"
        assert runner(spec, "exit")["status"] == "error"
        assert runner(spec, "next")["session_action"] == "loaded"
        assert runner(dict(spec, permission_policy="auto"), "next")["session_action"] == "new"
    assert len(messages(tmp_path, "session/prompt")) == 4
    assert len(messages(tmp_path, "session/load")) == 1


def test_unconfirmed_cancellation_discards_checkpoint(okdo_home, tmp_path):
    spec = register(tmp_path)
    state = tmp_path / "session.json"
    with runtime.AcpRunner(state) as runner:
        result = runner(spec, "ignore-cancel", interrupt=lambda: "replaced")
        assert result["status"] == "interrupted"
        assert result["stop_reason"] is None
        assert not state.exists()
        assert runner(spec, "next")["session_action"] == "new"
    assert not messages(tmp_path, "session/load")
