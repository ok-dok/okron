"""第 6 轮：断路器告警去重、status 跨轮转统计、坏任务留 run record。"""

import json
import os
import subprocess
import sys
from datetime import datetime
from pathlib import Path

from okron import agents, core, gate, jobs

FIXTURE = Path(__file__).parent / "fixtures" / "fake_mcp.py"


def run_okdo(home, *args):
    env = {**os.environ, "OKRON_HOME": str(home)}
    return subprocess.run([sys.executable, "-m", "okron.cli", *args],
                          capture_output=True, text=True, env=env, timeout=180)


def log_rows(home):
    return [json.loads(line) for line in
            (home / "log.jsonl").read_text(encoding="utf-8").splitlines() if line.strip()]


def write_gate(scripts_dir, name, body):
    path = scripts_dir / f"{name}.py"
    path.write_text("#!/usr/bin/env python3\n" + body, encoding="utf-8")
    path.chmod(0o755)
    return path


# ------------------------------------------------------------------ F8


def test_circuit_alerts_once_per_incident(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKRON_GATE_DIRS", str(scripts_dir))
    monkeypatch.setenv("OKRON_MAX_ERRORS", "2")
    monkeypatch.setenv("OKRON_ERROR_BACKOFF", "1")
    write_gate(scripts_dir, "crash", "import sys\nsys.exit(3)\n")

    assert gate.evaluate_gate("crash")["source"] == "error"
    assert gate.evaluate_gate("crash")["source"] == "circuit"

    # 冷却到期后继续失败：断路器保持打开，但不应重复告警
    for _ in range(3):
        st = gate.load_gate_state("crash")
        st["not_before"] = 1  # 早已过期
        gate.save_gate_state("crash", st)
        verdict = gate.evaluate_gate("crash")
        assert verdict["source"] == "circuit"
        assert verdict.get("opened") is False

    alerts = [row for row in log_rows(okdo_home) if row.get("code") == "circuit_open"]
    assert len(alerts) == 1, f"同一轮故障告警了 {len(alerts)} 次"


def test_new_incident_alerts_again(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKRON_GATE_DIRS", str(scripts_dir))
    monkeypatch.setenv("OKRON_MAX_ERRORS", "1")
    monkeypatch.setenv("OKRON_ERROR_BACKOFF", "1")
    write_gate(scripts_dir, "crash", "import sys\nsys.exit(3)\n")

    assert gate.evaluate_gate("crash")["source"] == "circuit"
    # 门控修好一次 → 计数归零 → 再坏就是新事件
    write_gate(scripts_dir, "crash",
               "import json\nprint(json.dumps({'decision': 'skip', 'reason': 'fixed'}))\n")
    st = gate.load_gate_state("crash")
    st["not_before"] = 1
    gate.save_gate_state("crash", st)
    assert gate.evaluate_gate("crash")["source"] == "gate"

    write_gate(scripts_dir, "crash", "import sys\nsys.exit(3)\n")
    assert gate.evaluate_gate("crash")["source"] == "circuit"

    alerts = [row for row in log_rows(okdo_home) if row.get("code") == "circuit_open"]
    assert len(alerts) == 2


# ------------------------------------------------------------------ F9


def test_status_counts_rows_across_rotations(okdo_home, monkeypatch):
    monkeypatch.setenv("OKRON_LOG_MAX_BYTES", "400")
    monkeypatch.setenv("OKRON_LOG_BACKUPS", "3")
    for i in range(30):
        core.append_log({"kind": "gate", "gate": "g",
                         "decision": "skip" if i % 2 else "run", "ms": 10})

    expected = {"run": 0, "skip": 0}
    for path in [okdo_home / "log.jsonl"] + [okdo_home / f"log.jsonl.{i}" for i in (1, 2, 3)]:
        if not path.exists():
            continue
        for line in path.read_text(encoding="utf-8").splitlines():
            if line.strip():
                expected[json.loads(line)["decision"]] += 1
    assert expected["skip"] > 0 and expected["run"] > 0
    assert (okdo_home / "log.jsonl.1").exists(), "前提：日志已经轮转过"

    out = run_okdo(okdo_home, "status").stdout
    row = next(line for line in out.splitlines() if line.startswith("g "))
    parts = row.split()
    assert int(parts[1]) == expected["run"]
    assert int(parts[2]) == expected["skip"]


# ------------------------------------------------------------------ F10b


def fast_agent():
    agents.add({"name": "fast", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})


def test_broken_job_leaves_run_record(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKRON_GATE_DIRS", str(scripts_dir))
    path = write_gate(scripts_dir, "gone", "print('{}')\n")
    fast_agent()
    jobs.add({"name": "j1", "schedule": "*/1 * * * *", "gate": "gone",
              "agent": "fast", "prompt": "go"})
    path.unlink()

    done = jobs.tick(now=datetime(2026, 12, 1, 15, 0))

    assert [record["job"] for record in done] == ["j1"]
    assert done[0]["status"] == "error"
    runs = list((okdo_home / "runs" / "j1").glob("*.json"))
    assert len(runs) == 1
    record = json.loads(runs[0].read_text(encoding="utf-8"))
    assert record["status"] == "error"
    assert "no gate" in record["stderr_tail"]
    assert json.loads((okdo_home / "jobs" / "j1.json").read_text())["last_status"] == "error"

    listing = run_okdo(okdo_home, "job", "logs", "j1")
    assert listing.returncode == 0
    assert "error" in listing.stdout and "j1-" in listing.stdout


# ------------------------------------------------------------------ 路径去重


def test_gate_dirs_are_deduplicated(okdo_home, monkeypatch):
    shared = okdo_home / "gates"
    shared.mkdir(exist_ok=True)
    monkeypatch.setenv("OKRON_GATE_DIRS", str(shared))

    keys = [path.resolve() for path in core.gate_dirs()]
    assert len(keys) == len(set(keys)), keys
    assert keys.count(shared.resolve()) == 1


def test_status_does_not_repeat_active_circuit_alert(okdo_home):
    import time

    state = okdo_home / "state"
    state.mkdir(exist_ok=True)
    (state / "stuck.json").write_text(json.dumps({
        "not_before": time.time() + 3600,
        "consecutive_errors": 2,
        "last_error": "boom",
    }), encoding="utf-8")
    core.append_log({"kind": "alert", "code": "circuit_open", "gate": "stuck",
                     "message": "boom", "last_error": "boom"})

    out = run_okdo(okdo_home, "status").stdout
    assert "circuit open" in out
    assert "circuit_open" not in out, "active circuit 在 status 里重复打印了告警"