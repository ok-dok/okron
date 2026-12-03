"""第 5 轮 review 的回归测试：F1/F2/F3/F5/F6/F10。"""

import json
import os
import subprocess
import sys
import threading
import time
from datetime import datetime
from pathlib import Path

from okdokit import agents, core, gate, jobs
from okdokit import mcp as registry

FIXTURE = Path(__file__).parent / "fixtures" / "fake_mcp.py"


def run_okdo(home, *args):
    env = {**os.environ, "OKDO_HOME": str(home)}
    return subprocess.run([sys.executable, "-m", "okdokit.cli", *args],
                          capture_output=True, text=True, env=env, timeout=180)


def log_rows(home):
    path = home / "log.jsonl"
    if not path.exists():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line.strip()]


def write_gate(scripts_dir, name, body):
    path = scripts_dir / f"{name}.py"
    path.write_text("#!/usr/bin/env python3\n" + body, encoding="utf-8")
    path.chmod(0o755)
    return path


def fast_agent():
    agents.add({"name": "fast", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})


# ------------------------------------------------------------------ F1


def test_commit_admit_clears_circuit(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    monkeypatch.setenv("OKDO_MAX_ERRORS", "1")
    monkeypatch.setenv("OKDO_ERROR_BACKOFF", "3600")
    write_gate(scripts_dir, "crash", "import sys\nsys.exit(3)\n")
    assert gate.evaluate_gate("crash")["source"] == "circuit"
    assert gate.load_gate_state("crash").get("not_before")

    proc = run_okdo(okdo_home, "commit", "crash", "--admit")
    assert proc.returncode == 0, proc.stderr
    assert json.loads(proc.stdout)["circuit_cleared"] is True

    st = gate.load_gate_state("crash")
    assert "not_before" not in st
    assert not st.get("consecutive_errors")
    assert not st.get("last_error")


# ------------------------------------------------------------------ F2


def test_shared_gate_state_survives_concurrent_jobs(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    write_gate(scripts_dir, "shared",
               "import json, time\n"
               "time.sleep(0.5)\n"
               "print(json.dumps({'decision': 'skip', 'reason': 'nothing'}))\n")
    fast_agent()
    for name in ("j1", "j2"):
        jobs.add({"name": name, "schedule": "*/1 * * * *", "gate": "shared",
                  "agent": "fast", "prompt": "go"})

    done = jobs.tick(now=datetime(2026, 12, 1, 15, 0), max_parallel=2)
    assert len(done) == 2

    st = gate.load_gate_state("shared")
    assert st.get("consecutive_skips") == 2, "两个任务并发评估同一个门控，跳过计数被写丢了"
    assert st.get("total_skips") == 2


# ------------------------------------------------------------------ F3/F4


def test_append_log_serializes_rotation(okdo_home, monkeypatch):
    real = core._rotate_log

    def slow_rotate(path):
        time.sleep(0.05)
        real(path)

    monkeypatch.setattr(core, "_rotate_log", slow_rotate)
    threads = [threading.Thread(target=core.append_log, args=({"kind": "t", "i": i},))
               for i in range(4)]
    started = time.perf_counter()
    for t in threads:
        t.start()
    for t in threads:
        t.join()
    elapsed = time.perf_counter() - started

    assert elapsed >= 0.18, f"轮转与写入没有被同一把锁串行化（{elapsed:.3f}s）"
    rows = log_rows(okdo_home)
    assert len(rows) == 4


# ------------------------------------------------------------------ F5


def add_env_server(name="demo"):
    registry.add({"name": name, "command": sys.executable, "args": [str(FIXTURE)],
                  "env": [f"FAKE_NAME={name}"]})


def test_bad_env_section_is_skipped_not_fatal(okdo_home):
    add_env_server()
    folder = okdo_home / "secrets"
    folder.mkdir(exist_ok=True)
    (folder / "demo.json").write_text(json.dumps({"env": ["not-an-object"]}), encoding="utf-8")

    proc = run_okdo(okdo_home, "call", "demo", "env_token")
    payload = json.loads(proc.stdout)
    assert payload["ok"] is True, payload
    assert any(row.get("code") == "secrets_bad_shape" for row in log_rows(okdo_home))


# ------------------------------------------------------------------ F6


def test_legacy_sse_definition_is_rejected_with_hint(okdo_home):
    folder = okdo_home / "mcp"
    folder.mkdir(exist_ok=True)
    (folder / "legacy.json").write_text(json.dumps({
        "name": "legacy", "transport": "sse", "url": "http://127.0.0.1:9/sse",
        "args": [], "env": {}, "headers": {}, "read_only": True, "enabled": True,
    }), encoding="utf-8")

    proc = run_okdo(okdo_home, "call", "legacy", "search", "--timeout", "2")
    payload = json.loads(proc.stdout)
    assert payload["ok"] is False
    assert "sse" in payload["error"]["message"]

    export = run_okdo(okdo_home, "mcp", "export", "--target", "claude")
    assert export.returncode != 0
    assert "sse" in (export.stderr + export.stdout)


# ------------------------------------------------------------------ F10


def test_one_broken_job_does_not_abort_tick(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    path = write_gate(scripts_dir, "gone", "print('{}')\n")
    fast_agent()
    jobs.add({"name": "j1", "schedule": "*/1 * * * *", "gate": "gone",
              "agent": "fast", "prompt": "go"})
    jobs.add({"name": "j2", "schedule": "*/1 * * * *", "agent": "fast", "prompt": "go"})
    path.unlink()

    done = jobs.tick(now=datetime(2026, 12, 1, 15, 0), max_parallel=2)
    assert [record["job"] for record in done] == ["j1", "j2"]
    assert done[0]["status"] == "error"
    assert done[1]["status"] == "ok"
    assert any(row.get("status") == "error" and row.get("job") == "j1"
               for row in log_rows(okdo_home))