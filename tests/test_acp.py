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
from okron.permissions import (
    allowlist_match,
    decide_permission,
    extract_tool_facts,
)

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


def test_missing_stop_reason_is_not_success(okdo_home):
    spec = _register()
    job = jobs.add({"name": "empty", "agent": spec["name"], "prompt": "missing-reason",
                    "schedule": "every 1m"})
    record = jobs.run_job(job)
    assert (record["status"], record["exit"], record["stop_reason"]) == ("error", 1, None)
    assert "stopReason" in record["stderr_tail"]


def test_provider_receives_expanded_arguments(okdo_home):
    spec = _register(args=[str(FAKE_ACP), "{{job}}", "{{run_id}}", "{{gate_context}}", "{{mcp_config}}"])
    result = agents.spawn(spec, "argv", values={"job": "inbox", "run_id": "r1",
                                                "gate_context": "{{literal}}", "mcp_config": "/tmp/config"})
    actual = json.loads(result["stdout"])
    assert actual == ["inbox", "r1", "{{literal}}", "/tmp/config"]
    assert actual == result["argv"][2:]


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
    assert policy_allows("auto", "read", "")
    assert not policy_allows("auto", "edit", "")
    assert not policy_allows("auto", "", "read and write")
    assert not policy_allows("read", "", "read and write")
    assert policy_allows("write", "", "write file")
    assert choose_allow_option([
        {"optionId": "a", "kind": "allow_always"},
        {"optionId": "b", "kind": "allow_once"},
        {"optionId": "c", "kind": "reject_once"},
    ]) == "b"


def test_permission_allowlist_helpers():
    assert allowlist_match(["tool:apply_patch"], kind="edit", title="apply_patch") == "tool:apply_patch"
    assert allowlist_match(["command:git *"], kind="execute", command="git status") == "command:git *"
    assert allowlist_match(["kind:exec*"], kind="execute") == "kind:exec*"
    assert allowlist_match(["*"], kind="mystery") == "*"
    assert allowlist_match(["tool:apply_patch"], kind="edit", title="edit notes") is None

    assert decide_permission("auto", "execute", "git status",
                             allow=["command:git *"], command="git status") == (
                                 True, "auto:command:git *")
    assert decide_permission("auto", "edit", "edit notes",
                             allow=["tool:apply_patch"]) == (False, None)
    assert decide_permission("auto", "edit", "edit notes",
                             allow=["kind:edit"]) == (True, "auto:kind:edit")
    assert decide_permission("write", "edit", "edit notes",
                             allow=["command:git *"]) == (False, None)
    assert decide_permission("write", "execute", "git status",
                             allow=["command:git *"], command="git status") == (
                                 True, "write:command:git *")
    assert decide_permission("write", "edit", "edit notes", allow=[]) == (True, "write")

    assert extract_tool_facts({
        "kind": "execute", "title": "Run command: git status",
    })[3] == "git status"
    assert extract_tool_facts({
        "kind": "execute", "title": "git status", "rawInput": {"command": "git status"},
    })[3] == "git status"


def test_acp_auto_policy_allows_whitelisted_command(okdo_home):
    spec = _register(permission_policy="auto",
                     permission_allow=["command:git *"])
    result = agents.spawn(spec, "permission-command")
    assert result["status"] == "ok"
    assert "approved" in result["stdout"]
    assert "via auto:command:git *" in result["stdout"]


def test_acp_auto_policy_allows_whitelisted_tool(okdo_home):
    spec = _register(permission_policy="auto",
                     permission_allow=["tool:apply_patch"])
    result = agents.spawn(spec, "permission-tool")
    assert result["status"] == "ok"
    assert "approved" in result["stdout"]


def test_acp_auto_policy_denies_unlisted_tool(okdo_home):
    spec = _register(permission_policy="auto",
                     permission_allow=["tool:apply_patch"])
    result = agents.spawn(spec, "permission")
    assert result["status"] == "ok"
    assert "denied" in result["stdout"]


def test_acp_write_policy_allowlist_restricts_writes(okdo_home):
    spec = _register(permission_policy="write",
                     permission_allow=["command:git *"])
    result = agents.spawn(spec, "permission")
    assert result["status"] == "ok"
    assert "denied" in result["stdout"]


def test_acp_auto_policy_denies_unknown_without_match(okdo_home):
    spec = _register(permission_policy="auto")
    result = agents.spawn(spec, "permission-unknown")
    assert result["status"] == "ok"
    assert "denied" in result["stdout"]


def test_permission_allowlist_requires_auto_or_write(okdo_home):
    with pytest.raises(SystemExit):
        agents.add(_spec(permission_policy="read", permission_allow=["tool:x"]))
    with pytest.raises(SystemExit):
        agents.add(_spec(permission_policy="bypass", permission_allow=["tool:x"]))
    with pytest.raises(SystemExit):
        agents.add(_spec(permission_policy="auto", permission_allow=["kind:"]))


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
