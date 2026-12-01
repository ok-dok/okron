"""okdo call：输出契约、只读策略、超时、截断、审计。"""

import json
import os
import subprocess
import sys
from pathlib import Path

from okdokit import mcp as registry

FIXTURE = Path(__file__).parent / "fixtures" / "fake_mcp.py"


def add_fake(name, read_only=True):
    registry.add({"name": name, "command": sys.executable, "args": [str(FIXTURE)],
                  "env": [f"FAKE_NAME={name}"], "read_only": read_only})


def okdo(home, *args, extra_env=None):
    env = {**os.environ, "OKDO_HOME": str(home)}
    env.update(extra_env or {})
    return subprocess.run([sys.executable, "-m", "okdokit.cli", *args],
                          capture_output=True, text=True, env=env, timeout=180)


def test_success_contract(okdo_home):
    add_fake("a")
    proc = okdo(okdo_home, "call", "a", "search", "--args", '{"q":"x"}')
    assert proc.returncode == 0
    payload = json.loads(proc.stdout)
    assert payload["ok"] is True
    assert payload["result"]["content"][0]["text"] == "a:search:x"


def test_write_server_is_refused_by_default(okdo_home):
    add_fake("rw", read_only=False)
    proc = okdo(okdo_home, "call", "rw", "write_item", "--args", '{"text":"x"}')
    assert proc.returncode == 2
    payload = json.loads(proc.stdout)
    assert payload["ok"] is False
    assert payload["error"]["code"] == "write_not_allowed"


def test_allow_write_permits_the_call(okdo_home):
    add_fake("rw", read_only=False)
    proc = okdo(okdo_home, "call", "rw", "write_item", "--args", '{"text":"x"}', "--allow-write")
    assert proc.returncode == 0
    assert json.loads(proc.stdout)["ok"] is True


def test_timeout_returns_a_clear_error(okdo_home):
    add_fake("a")
    proc = okdo(okdo_home, "call", "a", "slow", "--args", '{"seconds":5}', "--timeout", "1")
    assert proc.returncode == 3
    assert json.loads(proc.stdout)["error"]["code"] == "timeout"


def test_output_is_truncated(okdo_home):
    add_fake("a")
    proc = okdo(okdo_home, "call", "a", "big")
    assert proc.returncode == 0
    payload = json.loads(proc.stdout)
    assert payload.get("truncated") is True
    assert len(proc.stdout) < 9000


def test_every_call_is_audited(okdo_home):
    add_fake("a")
    okdo(okdo_home, "call", "a", "search", "--args", '{"q":"y"}',
         extra_env={"OKDO_JOB": "inbox", "OKDO_RUN_ID": "inbox-1"})
    rows = [json.loads(line) for line in
            (okdo_home / "log.jsonl").read_text(encoding="utf-8").splitlines()]
    calls = [r for r in rows if r.get("kind") == "call"]
    assert calls and calls[-1]["tool"] == "search"
    assert calls[-1]["run_id"] == "inbox-1"
    assert calls[-1]["ok"] is True


def test_bad_args_json_is_rejected(okdo_home):
    add_fake("a")
    proc = okdo(okdo_home, "call", "a", "search", "--args", "not-json")
    assert proc.returncode == 1
    assert json.loads(proc.stdout)["error"]["code"] == "bad_args"


def test_unknown_server_is_reported(okdo_home):
    proc = okdo(okdo_home, "call", "ghost", "search")
    assert proc.returncode == 1
    assert json.loads(proc.stdout)["error"]["code"] == "unknown_server"