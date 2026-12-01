"""端到端：门控 + harness + tick，以及跨宿主协议一致性。"""

import json
import os
from datetime import datetime

import pytest

from okdokit import agents, cli, gate, jobs

GATE_BODY = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path

inbox = Path(os.environ["E2E_INBOX"])
since = float(os.environ.get("GATE_LAST_ADMIT_TS") or 0)
fresh = [p.name for p in inbox.iterdir() if p.is_file() and p.stat().st_mtime > since]
if not fresh:
    print(json.dumps({"v": 1, "decision": "skip", "reason": "empty"}))
else:
    print(json.dumps({"v": 1, "decision": "run", "reason": f"{len(fresh)} new",
                      "context": {"files": fresh}}))
"""


@pytest.fixture()
def e2e(okdo_home, scripts_dir, monkeypatch, tmp_path):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    inbox = tmp_path / "inbox"
    inbox.mkdir()
    monkeypatch.setenv("E2E_INBOX", str(inbox))
    gate_file = scripts_dir / "e2e.py"
    gate_file.write_text(GATE_BODY, encoding="utf-8")
    gate_file.chmod(0o755)
    agents.add({"name": "cat", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})
    spec = jobs.add({"name": "e2e", "schedule": "*/1 * * * *", "gate": "e2e",
                     "agent": "cat", "prompt": "handle it"})
    return inbox, spec


def test_empty_run_costs_no_worker(e2e):
    inbox, spec = e2e
    rec = jobs.run_job(spec, now=datetime(2026, 12, 1, 15, 0))
    assert rec["status"] == "skipped"
    assert rec["prompt_chars"] == 0
    assert rec["stdout_tail"] == ""


def test_data_triggers_worker_with_context(e2e):
    inbox, spec = e2e
    (inbox / "a.txt").write_text("x")
    rec = jobs.run_job(spec, now=datetime(2026, 12, 1, 15, 1))
    assert rec["status"] == "ok"
    assert "handle it" in rec["stdout_tail"]
    assert "## Gate Context" in rec["stdout_tail"]
    assert "a.txt" in rec["stdout_tail"]


def test_tick_runs_and_records(e2e):
    inbox, _ = e2e
    (inbox / "b.txt").write_text("y")
    done = jobs.tick(now=datetime(2026, 12, 1, 15, 2))
    assert len(done) == 1 and done[0]["status"] == "ok"
    # 同一分钟第二次 tick 不应重复执行
    assert jobs.tick(now=datetime(2026, 12, 1, 15, 2, 30)) == []


def _hermes_wake(stdout: str) -> bool:
    """复刻 Hermes cron 的判定式：最后一行 JSON 的 wakeAgent 不为 false 即唤醒。"""
    last = [ln for ln in stdout.strip().splitlines() if ln.strip()][-1]
    data = json.loads(last)
    return not isinstance(data, dict) or data.get("wakeAgent", True) is not False


def test_hermes_protocol_round_trip(e2e, capsys):
    inbox, _ = e2e
    assert cli.main(["run", "e2e", "-p", "hermes"]) == 0
    assert _hermes_wake(capsys.readouterr().out) is False

    (inbox / "c.txt").write_text("z")
    assert cli.main(["run", "e2e", "-p", "hermes"]) == 0
    assert _hermes_wake(capsys.readouterr().out) is True


def test_three_protocols_agree(e2e, capsys):
    inbox, _ = e2e
    cli.main(["run", "e2e", "-p", "hermes"])
    hermes_out = capsys.readouterr().out
    assert json.loads(hermes_out.strip().splitlines()[-1])["wakeAgent"] is False

    assert cli.main(["run", "e2e", "-p", "exit"]) == 10
    assert capsys.readouterr().out.strip() == ""

    cli.main(["run", "e2e", "-p", "json"])
    payload = json.loads(capsys.readouterr().out)
    assert payload["decision"] == "skip"

    (inbox / "d.txt").write_text("w")
    assert cli.main(["run", "e2e", "-p", "exit"]) == 0
    assert capsys.readouterr().out.strip() != ""