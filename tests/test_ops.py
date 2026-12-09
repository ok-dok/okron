"""S7/S10/S11/S13/S14：传输收敛、并发 tick、断路器、凭据形状、日志轮转。"""

import json
import os
import subprocess
import sys
import time
from datetime import datetime
from pathlib import Path

from okron import agents, core, gate, hub, jobs
from okron import mcp as registry

FIXTURE = Path(__file__).parent / "fixtures" / "fake_mcp.py"


def run_okdo(home, *args, extra_env=None):
    env = {**os.environ, "OKRON_HOME": str(home)}
    env.update(extra_env or {})
    return subprocess.run([sys.executable, "-m", "okron.cli", *args],
                          capture_output=True, text=True, env=env, timeout=180)


def log_rows(home):
    path = home / "log.jsonl"
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


# ------------------------------------------------------------------ S7 传输


def test_sse_transport_is_rejected(okdo_home):
    proc = run_okdo(okdo_home, "mcp", "add", "old", "--url", "https://example/sse",
                    "--transport", "sse")
    assert proc.returncode != 0
    assert "invalid choice" in proc.stderr


def test_http_transport_still_accepted(okdo_home):
    proc = run_okdo(okdo_home, "mcp", "add", "web", "--url", "https://example/mcp")
    assert proc.returncode == 0


# ------------------------------------------------------------------ S10 并发 tick


def test_tick_runs_due_jobs_in_parallel(okdo_home):
    agents.add({"name": "slow", "command": "/bin/sh",
                "args": ["-c", "sleep 1; cat"], "prompt_mode": "stdin"})
    for name in ("alpha", "beta"):
        jobs.add({"name": name, "schedule": "*/1 * * * *", "agent": "slow", "prompt": "go"})

    done = jobs.tick(now=datetime(2026, 12, 1, 15, 0))

    assert len(done) == 2
    assert all(rec["status"] == "ok" for rec in done)
    # 看两个任务的实际启动时刻：并发时相差毫秒级；串行时第二个要等
    # 第一个跑完（≥1s）才开始。比"总耗时 < N 秒"更抗整机负载。
    spread = abs(done[0]["started_at"] - done[1]["started_at"])
    assert spread < 0.6, f"jobs started {spread:.2f}s apart — tick is still serial"


def test_tick_still_respects_single_flight_lock(okdo_home):
    agents.add({"name": "fast", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})
    jobs.add({"name": "locked", "schedule": "*/1 * * * *", "agent": "fast", "prompt": "go"})
    lock = core.acquire_lock("job-locked")
    try:
        assert jobs.tick(now=datetime(2026, 12, 1, 15, 0)) == []
    finally:
        core.release_lock(lock)


# ------------------------------------------------------------------ S11 断路器


def write_gate(scripts_dir, name, body):
    path = scripts_dir / f"{name}.py"
    path.write_text("#!/usr/bin/env python3\n" + body, encoding="utf-8")
    path.chmod(0o755)
    return path


def test_circuit_opens_after_n_errors(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKRON_GATE_DIRS", str(scripts_dir))
    monkeypatch.setenv("OKRON_MAX_ERRORS", "2")
    monkeypatch.setenv("OKRON_ERROR_BACKOFF", "60")
    write_gate(scripts_dir, "crash", "import sys\nsys.exit(3)\n")

    first = gate.evaluate_gate("crash")
    assert first["source"] == "error"
    assert first["decision"] == "run"  # fail-open 仍按配置生效

    second = gate.evaluate_gate("crash")
    assert second["source"] == "circuit"
    assert second["decision"] == "skip"
    assert second["not_before"] > time.time()

    st = gate.load_gate_state("crash")
    assert st["consecutive_errors"] == 2
    alerts = [row for row in log_rows(okdo_home) if row.get("code") == "circuit_open"]
    assert alerts and alerts[-1]["gate"] == "crash"


def test_circuit_blocks_until_backoff_expires(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKRON_GATE_DIRS", str(scripts_dir))
    monkeypatch.setenv("OKRON_MAX_ERRORS", "1")
    monkeypatch.setenv("OKRON_ERROR_BACKOFF", "600")
    write_gate(scripts_dir, "crash", "import sys\nsys.exit(3)\n")

    assert gate.evaluate_gate("crash")["source"] == "circuit"
    again = gate.evaluate_gate("crash")
    assert again["source"] == "backoff", "冷却期内不该再执行门控"
    assert again["decision"] == "skip"


def test_circuit_closes_after_gate_recovers(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKRON_GATE_DIRS", str(scripts_dir))
    monkeypatch.setenv("OKRON_MAX_ERRORS", "1")
    monkeypatch.setenv("OKRON_ERROR_BACKOFF", "600")
    write_gate(scripts_dir, "crash", "import sys\nsys.exit(3)\n")
    gate.evaluate_gate("crash")

    st = gate.load_gate_state("crash")
    st["not_before"] = time.time() - 1
    gate.save_gate_state("crash", st)
    write_gate(scripts_dir, "crash", "import json\nprint(json.dumps({'decision':'skip','reason':'ok now'}))\n")

    verdict = gate.evaluate_gate("crash")
    assert verdict["source"] == "gate"
    assert gate.load_gate_state("crash")["consecutive_errors"] == 0


# ------------------------------------------------------------------ S13 凭据形状


def add_env_server(name="demo"):
    registry.add({"name": name, "command": sys.executable, "args": [str(FIXTURE)],
                  "env": [f"FAKE_NAME={name}"]})


def write_secrets(home, payload, mode=0o600, name="demo"):
    folder = home / "secrets"
    folder.mkdir(exist_ok=True)
    path = folder / f"{name}.json"
    path.write_text(json.dumps(payload), encoding="utf-8")
    path.chmod(mode)
    return path


def token_via_call(home):
    proc = run_okdo(home, "call", "demo", "env_token")
    payload = json.loads(proc.stdout)
    assert payload["ok"] is True, payload
    return payload["result"]["content"][0]["text"]


def test_structured_secrets_for_stdio(okdo_home):
    add_env_server()
    write_secrets(okdo_home, {"env": {"SECRET_TOKEN": "S-STRUCT"}})
    assert token_via_call(okdo_home) == "S-STRUCT"


def test_flat_secrets_still_work(okdo_home):
    add_env_server()
    write_secrets(okdo_home, {"SECRET_TOKEN": "S-FLAT"})
    assert token_via_call(okdo_home) == "S-FLAT"


def test_nested_secret_is_skipped_and_logged(okdo_home):
    add_env_server()
    write_secrets(okdo_home, {"env": {"SECRET_TOKEN": "S-NEST", "BAD": {"nested": 1}}})
    assert token_via_call(okdo_home) == "S-NEST"
    assert any(row.get("action") == "secret_skipped" for row in log_rows(okdo_home))


def test_http_secrets_go_to_headers(okdo_home):
    write_secrets(okdo_home, {"headers": {"Authorization": "Bearer T"},
                              "env": {"IGNORED_FOR_HTTP": "x"}}, name="web")
    merged = hub._merge_secrets({"name": "web", "transport": "http",
                                 "url": "https://example/mcp", "env": {}, "headers": {}})
    assert merged["headers"]["Authorization"] == "Bearer T"
    assert merged["env"]["IGNORED_FOR_HTTP"] == "x"


def test_loose_secrets_permissions_alert(okdo_home):
    add_env_server()
    write_secrets(okdo_home, {"env": {"SECRET_TOKEN": "S-P"}}, mode=0o644)
    token_via_call(okdo_home)
    assert any(row.get("code") == "secrets_permissions" for row in log_rows(okdo_home))


# ------------------------------------------------------------------ S14 日志轮转


def test_log_rotates_by_size(okdo_home, monkeypatch):
    monkeypatch.setenv("OKRON_LOG_MAX_BYTES", "600")
    monkeypatch.setenv("OKRON_LOG_BACKUPS", "2")
    for i in range(40):
        core.append_log({"kind": "test", "i": i, "pad": "x" * 60})

    base = okdo_home / "log.jsonl"
    assert (okdo_home / "log.jsonl.1").exists()
    assert (okdo_home / "log.jsonl.2").exists()
    assert not (okdo_home / "log.jsonl.3").exists()
    assert base.stat().st_size < 1200


def test_status_survives_rotation(okdo_home, monkeypatch):
    monkeypatch.setenv("OKRON_LOG_MAX_BYTES", "300")
    for i in range(20):
        core.append_log({"kind": "gate", "gate": "g", "decision": "skip", "ms": 1})
    proc = run_okdo(okdo_home, "status")
    assert proc.returncode == 0
    assert "gate" in proc.stdout