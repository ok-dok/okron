"""全面审计第三批：坏定义诊断、commit 幽灵门控、写标记原子消费、runs prune、doctor。"""

import json
import os
import subprocess
import sys
import time

from okron import core, hub


def run_okdo(home, *args):
    env = {**os.environ, "OKRON_HOME": str(home)}
    return subprocess.run([sys.executable, "-m", "okron.cli", *args],
                          capture_output=True, text=True, env=env, timeout=180)


def log_rows(home):
    path = home / "log.jsonl"
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def write_gate(scripts_dir, name, body="print('{\"decision\":\"skip\"}')\n"):
    path = scripts_dir / f"{name}.py"
    path.write_text("#!/usr/bin/env python3\n" + body, encoding="utf-8")
    path.chmod(0o755)
    return path


def test_broken_agent_definitions_are_reported_not_crashed(okdo_home):
    agents_dir = okdo_home / "agents"
    agents_dir.mkdir(exist_ok=True)
    (agents_dir / "badjson.json").write_text("{not json", encoding="utf-8")
    (agents_dir / "nocmd.json").write_text(json.dumps({"name": "nocmd"}), encoding="utf-8")
    (agents_dir / "good.json").write_text(json.dumps({
        "name": "good", "command": "/bin/true", "args": [], "prompt_mode": "argv",
    }), encoding="utf-8")

    first = run_okdo(okdo_home, "agent", "list")
    assert first.returncode == 0, first.stderr
    assert "good" in first.stdout
    assert "Traceback" not in first.stderr

    second = run_okdo(okdo_home, "agent", "list")
    assert second.returncode == 0
    alerts = [r for r in log_rows(okdo_home) if r.get("code") == "agent_invalid"]
    assert len(alerts) == 2, alerts  # 两个坏文件，第二次 list 不重复告警
    assert {a["name"] for a in alerts} == {"badjson", "nocmd"}


def test_broken_job_json_is_reported(okdo_home):
    jobs_dir = okdo_home / "jobs"
    jobs_dir.mkdir(exist_ok=True)
    (jobs_dir / "bad.json").write_text("{oops", encoding="utf-8")
    result = run_okdo(okdo_home, "job", "list")
    assert result.returncode == 0, result.stderr
    alerts = [r for r in log_rows(okdo_home) if r.get("code") == "job_invalid"]
    assert alerts and "bad JSON" in alerts[0]["error"]
    tick = run_okdo(okdo_home, "tick")
    assert tick.returncode == 0


def test_commit_unknown_gate_does_not_create_state(okdo_home):
    result = run_okdo(okdo_home, "commit", "ghost", "--admit")
    assert result.returncode != 0
    assert "no gate" in result.stderr
    assert not (okdo_home / "state" / "ghost.json").exists()


def test_commit_existing_gate_still_works(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKRON_GATE_DIRS", str(scripts_dir))
    write_gate(scripts_dir, "real")
    result = run_okdo(okdo_home, "commit", "real", "--admit")
    assert result.returncode == 0, result.stderr
    assert (okdo_home / "state" / "real.json").exists()


def test_take_writes_is_atomic(okdo_home):
    core.ensure_dirs()
    core.mark_write("run-1", "a")
    core.mark_write("run-1", "b")
    assert core.take_writes("run-1") == 2
    assert core.take_writes("run-1") == 0


def test_prune_runs_keeps_newest(okdo_home):
    root = okdo_home / "runs" / "j"
    root.mkdir(parents=True)
    now = time.time()
    for i in range(5):
        path = root / f"j-{i}.json"
        path.write_text(json.dumps({"run_id": f"j-{i}"}), encoding="utf-8")
        os.utime(path, (now + i, now + i))  # i 越大越新

    dry = run_okdo(okdo_home, "runs", "prune", "--keep", "2", "--dry-run")
    assert dry.returncode == 0, dry.stderr
    assert json.loads(dry.stdout)["removed"] == 3
    assert len(list(root.glob("*.json"))) == 5

    real = run_okdo(okdo_home, "runs", "prune", "--keep", "2")
    assert real.returncode == 0, real.stderr
    left = sorted(p.name for p in root.glob("*.json"))
    assert left == ["j-3.json", "j-4.json"]

    bad = run_okdo(okdo_home, "runs", "prune", "--keep", "-1")
    assert bad.returncode == 2


def test_doctor_reports_health_checks(okdo_home):
    result = run_okdo(okdo_home, "doctor")
    assert result.returncode == 0, result.stderr
    for label in ("writable:", "secrets :", "hub sdk :", "timer   :"):
        assert label in result.stdout, result.stdout


def test_home_option_only_before_subcommand(okdo_home, tmp_path):
    target = tmp_path / "other-home"
    result = run_okdo(okdo_home, "--home", str(target), "init")
    assert result.returncode == 0, result.stderr
    assert str(target) in result.stdout
    assert target.exists()


def test_home_option_wins_over_okron_home(okdo_home, tmp_path, monkeypatch):
    target = tmp_path / "explicit-home"
    monkeypatch.setenv("OKRON_HOME", str(okdo_home))
    result = run_okdo(okdo_home, "--home", str(target), "init")
    assert result.returncode == 0, result.stderr
    assert target.exists(), "--home 被 OKRON_HOME 覆盖了"


def test_env_value_accepts_legacy_prefixes(monkeypatch):
    monkeypatch.delenv("OKRON_PROTOCOL", raising=False)
    monkeypatch.setenv("OKDO_PROTOCOL", "exit")
    assert core.env_value("OKRON_PROTOCOL") == "exit"
    monkeypatch.setenv("OKCRON_PROTOCOL", "json")
    assert core.env_value("OKRON_PROTOCOL") == "json"
    monkeypatch.setenv("OKRON_PROTOCOL", "hermes")
    assert core.env_value("OKRON_PROTOCOL") == "hermes"


def test_home_falls_back_to_legacy_dirs(monkeypatch, tmp_path):
    monkeypatch.delenv("OKRON_HOME", raising=False)
    monkeypatch.delenv("OKCRON_HOME", raising=False)
    monkeypatch.delenv("OKDO_HOME", raising=False)
    monkeypatch.setenv("HOME", str(tmp_path))
    legacy = tmp_path / ".okcron"
    legacy.mkdir()
    assert core.home() == legacy
    (tmp_path / ".okron").mkdir()
    assert core.home() == tmp_path / ".okron"


def test_duplicate_qualified_tool_is_logged(okdo_home):
    from mcp import types

    tool = types.Tool(name="search", description="", inputSchema={"type": "object"})
    up1 = hub.Upstream(name="a", session=None, tools=[tool])
    up2 = hub.Upstream(name="a", session=None, tools=[tool])
    hub.build_server([up1, up2], profile="agent")
    rows = log_rows(okdo_home)
    assert any(r.get("code") == "hub_duplicate_tool" for r in rows)


def test_unsupported_schedule_message_lists_forms(okdo_home):
    result = run_okdo(okdo_home, "job", "add", "x", "--schedule", "every 5 minutes",
                      "--prompt", "p")
    assert result.returncode == 2
    assert "use cron" in result.stderr
    assert "every 30m" in result.stderr


def test_status_shows_recent_alerts(okdo_home):
    (okdo_home / "log.jsonl").write_text(
        json.dumps({"kind": "gate", "gate": "g", "decision": "skip", "ts": "t"}) + "\n" +
        json.dumps({"kind": "alert", "code": "secrets_permissions",
                    "server": "s", "error": "mode 0644", "ts": "2026-12-04T10:00:00"}) + "\n",
        encoding="utf-8",
    )
    result = run_okdo(okdo_home, "status")
    assert result.returncode == 0, result.stderr
    assert "secrets_permissions" in result.stdout
    assert "mode 0644" in result.stdout