"""全面审计 P2 的回归：CLI 健壮性、审计码、截断标记、只读声明告警。"""

import json
import os
import subprocess
import sys
from datetime import datetime

from okdokit import core, gate, hub, jobs


def run_okdo(home, *args):
    env = {**os.environ, "OKDO_HOME": str(home)}
    return subprocess.run([sys.executable, "-m", "okdokit.cli", *args],
                          capture_output=True, text=True, env=env, timeout=180)


def write_gate(scripts_dir, name, body):
    path = scripts_dir / f"{name}.py"
    path.write_text("#!/usr/bin/env python3\n" + body, encoding="utf-8")
    path.chmod(0o755)
    return path


def test_status_survives_malformed_rows(okdo_home):
    (okdo_home / "log.jsonl").write_text(
        "\n".join([
            json.dumps({"kind": "gate", "decision": "run"}),  # 缺 gate
            json.dumps({"kind": "gate", "gate": "g1", "decision": "skip", "ms": "bad", "ts": "t"}),
            json.dumps({"kind": "gate", "gate": "g1", "decision": "run", "ms": 5, "ts": "t2"}),
        ]) + "\n",
        encoding="utf-8",
    )
    result = run_okdo(okdo_home, "status")
    assert result.returncode == 0, result.stderr
    assert "g1" in result.stdout
    assert "Traceback" not in result.stderr


def test_bad_schedule_is_a_clean_error(okdo_home):
    result = run_okdo(okdo_home, "job", "add", "x", "--schedule", "every 5 minutes", "--prompt", "p")
    assert result.returncode == 2
    assert "invalid job" in result.stderr
    assert "Traceback" not in result.stderr


def test_non_positive_timeout_and_limit_are_rejected(okdo_home):
    bad_timeout = run_okdo(okdo_home, "job", "add", "x", "--schedule", "every 5m",
                           "--prompt", "p", "--timeout", "-5")
    assert bad_timeout.returncode != 0
    assert "timeout" in bad_timeout.stderr
    assert "Traceback" not in bad_timeout.stderr

    bad_limit = run_okdo(okdo_home, "job", "logs", "--limit", "0")
    assert bad_limit.returncode == 2
    assert "--limit" in bad_limit.stderr

    bad_call = run_okdo(okdo_home, "call", "ghost", "tool", "--timeout", "-1")
    assert bad_call.returncode == 2
    assert "must be > 0" in bad_call.stderr


def test_tick_quiet_prints_nothing(okdo_home):
    result = run_okdo(okdo_home, "tick", "--quiet")
    assert result.returncode == 0
    assert result.stdout.strip() == ""


def test_gate_error_has_stable_audit_code(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    write_gate(scripts_dir, "junk", "print('this is not a verdict')\n")
    verdict = gate.evaluate_gate("junk")
    assert verdict["source"] == "error"
    assert verdict["code"] == "parse_error"


def test_context_is_clipped_with_marker():
    clipped = gate.clip_context("y" * 9000)
    assert clipped.endswith("…(truncated)")
    assert len(clipped) == gate.MAX_CONTEXT_CHARS + len("…(truncated)")
    assert gate.clip_context({"a": 1}) == {"a": 1}


def test_record_marks_truncated_output(okdo_home):
    core.ensure_dirs()
    (okdo_home / "agents").mkdir(exist_ok=True)
    (okdo_home / "agents" / "loud.json").write_text(json.dumps({
        "name": "loud", "command": sys.executable,
        "args": ["-c", "import sys; sys.stdout.write('x' * 9000)"],
        "prompt_mode": "stdin", "timeout_s": 10,
    }), encoding="utf-8")
    job = {"name": "loudjob", "prompt": "go", "agent": "loud",
           "schedule": {"kind": "interval", "seconds": 60, "raw": "every 1m"}}
    record = jobs.run_job(job, now=datetime.now())
    assert record["status"] == "ok"
    assert record["truncated"] is True
    assert len(record["stdout_tail"]) == 8000


def test_read_only_server_with_write_tools_alerts(okdo_home):
    from mcp import types

    up = hub.Upstream(name="demo", session=None, read_only=True,
                      tools=[types.Tool(name="delete_item", description="",
                                        inputSchema={"type": "object"})])
    server = hub.build_server([up], profile="gate")
    assert server is not None
    rows = [json.loads(line) for line in
            (okdo_home / "log.jsonl").read_text(encoding="utf-8").splitlines() if line.strip()]
    alerts = [row for row in rows if row.get("code") == "read_only_server_has_write_tools"]
    assert alerts and alerts[0]["server"] == "demo"