"""Webhook CLI, real loopback ingress and resident worker lifecycle."""
from __future__ import annotations

import hmac
import http.client
import json
import select
import subprocess
import sys
import time
from contextlib import contextmanager
from pathlib import Path

import pytest

from okron import agents, cli, core, jobs
from okron.webhook_queue import WebhookQueue


def wait_for(probe, timeout=8):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = probe()
        if value:
            return value
        time.sleep(0.03)
    raise AssertionError("expected state was not reached")


def register(name, agent, policy="queue"):
    assert cli.main(["job", "add", name, "--schedule", "webhook", "--agent", agent,
                     "--prompt", "triage", "--after-agent", policy]) == 0


@pytest.fixture()
def inbox(okdo_home):
    assert cli.main(["webhook", "init"]) == 0
    agents.add({"name": "echo", "command": "/bin/cat", "prompt_mode": "stdin"})
    return WebhookQueue(okdo_home / "webhook.sqlite3")


@contextmanager
def serve(workers=4):
    proc = subprocess.Popen([sys.executable, "-m", "okron.cli", "webhook", "serve", "--port", "0",
                             "--workers", str(workers)],
                            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        assert select.select([proc.stdout], [], [], 8)[0]
        line = proc.stdout.readline()
        assert line, proc.stderr.read()
        yield int(line.strip().split(":")[-1])
    finally:
        proc.terminate()
        try:
            _, err = proc.communicate(timeout=10)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
            raise
        assert proc.returncode == 0, err


def post(port, secret, job, event_id, payload):
    body = json.dumps(payload).encode()
    timestamp = str(int(time.time()))
    data = f"{timestamp}.{job}.{event_id}.".encode() + body
    signature = hmac.digest(secret, data, "sha256").hex()
    client = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
    try:
        client.request("POST", f"/webhook/{job}", body, {
            "X-Okron-Id": event_id, "X-Okron-Timestamp": timestamp,
            "X-Okron-Signature": "sha256=" + signature})
        return client.getresponse().status
    finally:
        client.close()


def test_signed_delivery_gate_and_dedupe_after_restart(inbox, okdo_home, scripts_dir, capsys):
    key = okdo_home / "secrets" / "webhook.key"
    assert key.stat().st_mode & 0o777 == 0o600
    secret = key.read_bytes().strip()
    assert cli.main(["webhook", "init"]) == 0
    assert key.read_bytes().strip() == secret
    assert secret.decode() not in capsys.readouterr().out
    gate = scripts_dir / "filter.py"
    gate.write_text(
        "#!/usr/bin/env python3\n"
        "import json, os\n"
        "from pathlib import Path\n"
        "events = json.loads(Path(os.environ['OKRON_EVENT_FILE']).read_text())\n"
        "skip = any(e['payload'].get('ignore') for e in events)\n"
        "print(json.dumps({'decision': 'skip' if skip else 'run', 'reason': 'filtered'}))\n",
        encoding="utf-8",
    )
    gate.chmod(0o700)
    assert cli.main(["job", "add", "hook", "--schedule", "webhook", "--agent", "echo",
                     "--gate", "filter", "--prompt", "triage"]) == 0
    jobs.add({"name": "cron", "agent": "echo", "schedule": "every 1m", "prompt": "timer"})
    with serve() as port:
        assert post(port, secret, "cron", "a", {}) == 404
        assert post(port, secret, "hook", "e0", {"ignore": True}) == 202
        wait_for(lambda: inbox.recent("hook")[0]["status"] == "skipped")
        assert post(port, secret, "hook", "e1", {"issue": 22}) == 202
        wait_for(lambda: inbox.recent("hook")[0]["status"] == "ok")
        jobs.set_enabled("hook", False)
        assert post(port, secret, "hook", "e2", {}) == 404
        jobs.set_enabled("hook", True)
        other = subprocess.run([sys.executable, "-m", "okron.cli", "webhook", "serve", "--port", "0"],
                               capture_output=True, text=True, timeout=4)
        assert other.returncode != 0 and "already running" in other.stderr
    with serve() as port:
        assert post(port, secret, "hook", "e1", {}) == 200
    runs = jobs.recent_runs("hook")
    assert [(r["status"], r["event_ids"], r["session_id"]) for r in runs] == [
        ("ok", ["e1"], None), ("skipped", ["e0"], None)]
    assert '"issue":22' in runs[0]["stdout_tail"]
    capsys.readouterr()
    assert cli.main(["webhook", "events", "--job", "hook", "--limit", "2"]) == 0
    rows = json.loads(capsys.readouterr().out)
    assert [(r["id"], r["status"]) for r in rows] == [("e1", "ok"), ("e0", "skipped")]
    assert all("payload" not in r for r in rows)


def test_queue_merge_pause_and_lock_contention(inbox):
    register("fifo", "echo")
    register("batch", "echo", "merge")
    for name in ("fifo", "batch"):
        for number in range(3):
            inbox.enqueue(name, f"item{number}", {"n": number})
    jobs.set_enabled("batch", False)
    lock = core.acquire_lock("job-fifo")
    try:
        with serve(workers=1):
            time.sleep(0.3)
            assert jobs.recent_runs() == []
            jobs.set_enabled("batch", True)
            wait_for(lambda: jobs.recent_runs("batch"), timeout=3)
            core.release_lock(lock)
            lock = None
            wait_for(lambda: len(jobs.recent_runs("fifo")) == 3)
    finally:
        core.release_lock(lock)
    assert [r["event_ids"] for r in reversed(jobs.recent_runs("fifo"))] == [["item0"], ["item1"], ["item2"]]
    assert [r["event_ids"] for r in jobs.recent_runs("batch")] == [["item0", "item1", "item2"]]


def test_replace_waits_for_cancel_then_reuses_acp_and_restores_on_restart(inbox, tmp_path):
    trace = tmp_path / "trace"
    peer = Path(__file__).parent / "fixtures" / "fake_acp.py"
    agents.add({"name": "peer", "command": sys.executable, "protocol": "acp", "args": [str(peer)],
                "env": [f"FAKE_ACP_TRACE={trace}", "FAKE_ACP_LOAD=yes"]})
    register("updates", "peer", "replace")
    inbox.enqueue("updates", "e1", {"command": "hang"})
    with serve():
        wait_for(lambda: trace.exists() and "session/prompt" in trace.read_text())
        inbox.enqueue("updates", "e2", {"command": "latest"})
        wait_for(lambda: inbox.recent("updates")[0]["status"] == "ok")
    old, new = reversed(jobs.recent_runs("updates"))
    assert (old["status"], old["stop_reason"], old["event_ids"]) == ("replaced", "cancelled", ["e1"])
    assert new["session_action"] == "reused" and new["event_ids"] == ["e2"]
    assert [json.loads(line)["method"] for line in trace.read_text().splitlines()] == [
        "initialize", "session/new", "session/prompt", "session/cancel", "session/prompt"]
    inbox.enqueue("updates", "e3", {"command": "continue"})
    with serve():
        wait_for(lambda: inbox.recent("updates")[0]["status"] == "ok")
    assert jobs.recent_runs("updates")[0]["session_action"] == "loaded"


def test_shutdown_cancels_active_turn_and_preserves_next_event(inbox, tmp_path):
    trace = tmp_path / "trace"
    peer = Path(__file__).parent / "fixtures" / "fake_acp.py"
    agents.add({"name": "peer", "command": sys.executable, "protocol": "acp", "args": [str(peer)],
                "env": [f"FAKE_ACP_TRACE={trace}", "FAKE_ACP_LOAD=yes"]})
    register("updates", "peer")
    inbox.enqueue("updates", "active", {"command": "hang"})
    inbox.enqueue("updates", "next", {})
    with serve():
        wait_for(lambda: trace.exists() and "session/prompt" in trace.read_text())
    assert [r["status"] for r in inbox.recent()] == ["queued", "interrupted"]
    with serve():
        wait_for(lambda: inbox.recent()[0]["status"] == "ok")
    assert len(jobs.recent_runs("updates")) == 2
    assert trace.read_text().count("session/prompt") == 2
