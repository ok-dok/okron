"""全面审计（2026-12-03）的回归：A1/A2 + B1–B5。

每条都对应一个已复现的缺陷，修复前应当红。
"""

import json
import os
import subprocess
import sys
import threading
import time
import tomllib
from datetime import datetime

from okdokit import agents, core, gate, jobs, mcp


def write_gate(okdo_home, name: str, body: str):
    path = okdo_home / "gates" / f"{name}.py"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("#!/usr/bin/env python3\n" + body, encoding="utf-8")
    path.chmod(0o755)
    return path


# ------------------------------------------------------------------ A1


def test_invalid_job_definition_does_not_block_other_jobs(okdo_home):
    """一个坏定义只能影响它自己，不能让整轮 tick 崩掉。"""
    agents.add({"name": "echo", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})
    jobs.add({"name": "good", "schedule": "* * * * *", "agent": "echo", "prompt": "go"})
    (okdo_home / "jobs" / "badcron.json").write_text(
        json.dumps({"name": "badcron", "schedule": {"kind": "cron", "expr": "nope"},
                    "agent": "echo", "prompt": "p", "enabled": True}), encoding="utf-8")
    (okdo_home / "jobs" / "noname.json").write_text(
        json.dumps({"schedule": "* * * * *", "agent": "echo", "prompt": "p", "enabled": True}),
        encoding="utf-8")

    done = jobs.tick(now=datetime(2026, 12, 3, 21, 30))

    assert [rec["job"] for rec in done] == ["good"], done
    assert done[0]["status"] == "ok"
    log = (okdo_home / "log.jsonl").read_text(encoding="utf-8")
    assert "job_invalid" in log
    # 告警只记一次：再跑一轮不重复刷
    jobs.tick(now=datetime(2026, 12, 3, 21, 31))
    assert (okdo_home / "log.jsonl").read_text(encoding="utf-8").count("job_invalid") == 2


# ------------------------------------------------------------------ A2


def test_malformed_verdict_fields_are_counted_as_gate_errors(okdo_home, monkeypatch):
    """门控把 not_before/max_consecutive_skips 写错类型，应计为失败而不是炸穿调用栈。"""
    monkeypatch.setenv("OKDO_MAX_ERRORS", "2")
    write_gate(okdo_home, "badnb",
               "import json\nprint(json.dumps({'decision':'skip','not_before':'not-an-epoch'}))\n")
    first = gate.evaluate_gate("badnb")
    assert first["source"] == "error", first
    st = gate.load_gate_state("badnb")
    assert st["consecutive_errors"] == 1

    second = gate.evaluate_gate("badnb")
    assert second["decision"] == "skip" and second["source"] == "circuit", second
    assert second["opened"] is True


def test_bad_skip_budget_is_a_gate_error(okdo_home):
    write_gate(okdo_home, "badbudget",
               "import json\nprint(json.dumps({'decision':'skip','max_consecutive_skips':'x'}))\n")
    verdict = gate.evaluate_gate("badbudget")
    assert verdict["source"] == "error", verdict
    assert gate.load_gate_state("badbudget")["consecutive_errors"] == 1


# ------------------------------------------------------------------ B1


def test_braces_inside_prompt_survive_expansion(okdo_home):
    agents.add({"name": "echo", "command": "/bin/echo", "args": ["{{prompt}}"], "prompt_mode": "argv"})
    res = agents.spawn(agents.load("echo"), "hello {{world}} ok")
    assert res["stdout"].strip() == "hello {{world}} ok"


# ------------------------------------------------------------------ B2


def test_run_id_is_unique_within_the_same_second(okdo_home):
    agents.add({"name": "echo", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})
    jobs.add({"name": "j", "schedule": "* * * * *", "agent": "echo", "prompt": "x"})
    when = datetime(2026, 12, 3, 21, 32, 5)

    first = jobs.run_job(jobs.load("j"), now=when)
    second = jobs.run_job(jobs.load("j"), now=when)

    assert first["run_id"] != second["run_id"]
    files = list((okdo_home / "runs" / "j").glob("*.json"))
    assert len(files) == 2, files


# ------------------------------------------------------------------ B3


def test_job_run_is_single_flight_under_lock(okdo_home):
    agents.add({"name": "echo", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})
    jobs.add({"name": "j2", "schedule": "* * * * *", "agent": "echo", "prompt": "x"})

    lock = core.acquire_lock("job-j2")
    try:
        assert jobs.run_job_locked(jobs.load("j2"), now=datetime(2026, 12, 3, 21, 33)) is None
    finally:
        core.release_lock(lock)
    assert not list((okdo_home / "runs" / "j2").glob("*.json"))

    rec = jobs.run_job_locked(jobs.load("j2"), now=datetime(2026, 12, 3, 21, 34))
    assert rec is not None and rec["status"] == "ok"


# ------------------------------------------------------------------ B4


def test_codex_export_quotes_dotted_server_names(okdo_home):
    mcp.add({"name": "a.b", "command": "/bin/true", "read_only": True})
    data = tomllib.loads(mcp.export("codex"))
    assert list(data["mcp_servers"]) == ["a.b"], data


def test_codex_export_escapes_control_characters(okdo_home):
    mcp.add({"name": "nl", "command": "/bin/true", "read_only": True, "env": ["K=a\nb\tc"]})
    data = tomllib.loads(mcp.export("codex"))
    assert data["mcp_servers"]["nl"]["env"]["K"] == "a\nb\tc"


# ------------------------------------------------------------------ B5


def test_generated_mcp_config_is_written_atomically(okdo_home):
    """写 generated 配置必须换 inode（原子替换），不能截断正在被读的文件。"""
    mcp.add({"name": "one", "command": "/bin/true", "read_only": True})
    path = mcp.write_generated("claude")

    handle = path.open(encoding="utf-8")
    before = handle.read()
    try:
        mcp.add({"name": "two", "command": "/bin/true", "read_only": True})
        mcp.write_generated("claude")
        handle.seek(0)
        assert handle.read() == before, "generated 文件被原地截断/改写，并发读者会看到半截内容"
    finally:
        handle.close()
    assert "two" in path.read_text(encoding="utf-8")