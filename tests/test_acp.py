"""ACP runtime：真实子进程、权限、取消与调度集成。"""

from __future__ import annotations

import json
import os
import sys
import time
from pathlib import Path

import pytest

from okron import agents, jobs
from okron.acp import AcpProvider
from okron.acp.runtime import choose_allow_option, policy_allows

FAKE_ACP = Path(__file__).parent / "fixtures" / "fake_acp.py"


def _spec(**overrides) -> dict:
    spec = {
        "name": "fake-acp",
        "protocol": "acp",
        "command": sys.executable,
        "args": [str(FAKE_ACP)],
        "permission_policy": "read",
        "timeout_s": 10,
    }
    spec.update(overrides)
    return spec


def _register(**overrides) -> dict:
    agents.add(_spec(**overrides))
    return agents.load("fake-acp")


def test_acp_runs_prompt_and_collects_updates(okdo_home):
    spec = _register()
    result = agents.spawn(spec, "hello")
    assert result["status"] == "ok"
    assert result["exit"] == 0
    assert result["protocol"] == "acp"
    assert result["session_id"] == "s1"
    assert result["stop_reason"] == "end_turn"
    assert "hello world done" in result["stdout"]
    assert "[tool] read notes" in result["stdout"]


def test_acp_default_permission_policy_denies_edit(okdo_home):
    spec = _register()
    result = agents.spawn(spec, "permission")
    assert result["status"] == "ok"
    assert "denied" in result["stdout"]


def test_acp_write_policy_allows_edit(okdo_home):
    spec = _register(permission_policy="write")
    result = agents.spawn(spec, "permission")
    assert result["status"] == "ok"
    assert "approved" in result["stdout"]


def test_acp_policy_helpers():
    assert policy_allows("read", "read", "")
    assert not policy_allows("read", "edit", "edit file")
    assert policy_allows("write", "edit", "")
    assert not policy_allows("write", "other", "unknown tool")
    assert policy_allows("bypass", "other", "unknown tool")
    assert not policy_allows("read", "", "read and write")
    assert policy_allows("write", "", "write file")
    assert choose_allow_option([
        {"optionId": "a", "kind": "allow_always"},
        {"optionId": "b", "kind": "allow_once"},
        {"optionId": "c", "kind": "reject_once"},
    ]) == "b"


def test_acp_timeout_is_reported_and_process_is_reaped(okdo_home):
    spec = _register()
    result = agents.spawn(spec, "hang", timeout_s=1)
    assert result["status"] == "timeout"
    assert result["exit"] == 124


def test_acp_provider_exit_is_error_not_hang(okdo_home):
    spec = _register()
    result = agents.spawn(spec, "exit")
    assert result["status"] == "error"
    assert result["exit"] == 1
    assert "exited" in result["stderr"]


def test_acp_cancel_then_prompt_same_session(okdo_home):
    spec = _register()
    provider = AcpProvider(spec, cwd=os.getcwd())
    try:
        provider.start()
        session = provider.open_session(cwd=os.getcwd())
        turn = session.prompt("hang")
        time.sleep(0.2)
        session.cancel()
        assert turn.wait(3) == "cancelled"

        second = session.prompt("hello")
        assert second.wait(3) == "end_turn"
        assert "done" in second.output()
    finally:
        provider.stop()


def test_acp_protocol_validation(okdo_home):
    with pytest.raises(SystemExit):
        agents.add(_spec(protocol="bogus"))
    with pytest.raises(SystemExit):
        agents.add(_spec(args=["--prompt", "{{prompt}}"]))


def test_acp_run_record_includes_protocol_and_session(okdo_home):
    spec = _register()
    job = jobs.add({
        "name": "acp-job", "prompt": "hello", "schedule": "*/5 * * * *",
        "gate": None, "agent": spec["name"],
    })
    record = jobs.run_job(job)
    assert record["status"] == "ok"
    assert record["protocol"] == "acp"
    assert record["session_id"] == "s1"
    assert record["stop_reason"] == "end_turn"
    assert "hello world done" in record["stdout_tail"]

    path = okdo_home / "runs" / "acp-job" / f"{record['run_id']}.json"
    stored = json.loads(path.read_text())
    assert stored["protocol"] == "acp"
    assert stored["session_id"] == "s1"


def test_acp_missing_command_is_error(okdo_home):
    spec = _register(command="/definitely/not/installed/okron-acp")
    result = agents.spawn(spec, "hello")
    assert result["status"] == "error"
    assert result["exit"] == 1
    assert "failed to start" in result["stderr"]