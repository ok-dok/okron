"""Multi-source webhook verification, per-job keys, queue pruning, doctor & status JSON."""
from __future__ import annotations

import hmac
import http.client
import json
import select
import subprocess
import sys
import time
from contextlib import contextmanager

import pytest

from okron import agents, cli, core, jobs, webhook_queue
from okron.webhook_queue import WebhookQueue


def wait_for(probe, timeout=8):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = probe()
        if value:
            return value
        time.sleep(0.03)
    raise AssertionError("expected state was not reached")


@contextmanager
def serve(workers=2):
    proc = subprocess.Popen(
        [sys.executable, "-m", "okron.cli", "webhook", "serve", "--port", "0", "--workers", str(workers)],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
    )
    try:
        assert select.select([proc.stdout], [], [], 8)[0]
        line = proc.stdout.readline()
        assert line, proc.stderr.read()
        yield int(line.strip().split(":")[-1])
    finally:
        proc.terminate()
        _, err = proc.communicate(timeout=10)
        assert proc.returncode == 0, err


def post_raw(port: int, path: str, payload: dict, headers: dict[str, str]) -> int:
    body = json.dumps(payload).encode("utf-8")
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=3)
    try:
        conn.request("POST", path, body, headers)
        return conn.getresponse().status
    finally:
        conn.close()


def test_webhook_source_validation(okdo_home):
    agents.add({"name": "echo", "command": "/bin/cat", "prompt_mode": "stdin"})
    for bad, msg in [
        ({"schedule": "every 5m", "webhook_source": "github"}, "only applies to webhook"),
        ({"schedule": "webhook", "webhook_source": "slack"}, "webhook_source"),
    ]:
        with pytest.raises(SystemExit, match=msg):
            jobs.add({"name": "j", "agent": "echo", "prompt": "hi", **bad})

    job = jobs.add({"name": "gh", "schedule": "webhook", "agent": "echo",
                    "prompt": "hi", "webhook_source": "github"})
    assert jobs.load("gh")["webhook_source"] == "github"
    core.write_json(jobs.job_path("gh"), {**job, "webhook_source": "unknown"})
    with pytest.raises(SystemExit, match="webhook_source"):
        jobs.load("gh")


def test_github_gitlab_codeup_and_per_job_keys_end_to_end(okdo_home, capsys):
    agents.add({"name": "echo", "command": "/bin/cat", "prompt_mode": "stdin"})
    for name, src in [("ok", "okron"), ("gh", "github"), ("gl", "gitlab"), ("cu", "codeup")]:
        assert cli.main(["webhook", "init", "--job", name]) == 0
        assert cli.main(["job", "add", name, "--schedule", "webhook",
                         "--webhook-source", src, "--agent", "echo", "--prompt", "handle"]) == 0
    capsys.readouterr()

    keys = {
        name: (okdo_home / "secrets" / f"webhook-{name}.key").read_bytes().strip()
        for name in ("ok", "gh", "gl", "cu")
    }
    assert len(set(keys.values())) == 4
    queue = WebhookQueue(okdo_home / "webhook.sqlite3")

    with serve() as port:
        # 1. GitHub HMAC over raw body + X-GitHub-Delivery + X-GitHub-Event
        gh_body = {"action": "opened", "number": 7}
        gh_raw = json.dumps(gh_body).encode("utf-8")
        gh_sig = "sha256=" + hmac.digest(keys["gh"], gh_raw, "sha256").hex()
        assert post_raw(port, "/webhook/gh", gh_body, {
            "X-GitHub-Delivery": "deliv-gh-1",
            "X-GitHub-Event": "pull_request",
            "X-Hub-Signature-256": gh_sig,
        }) == 202
        assert post_raw(port, "/webhook/gh", gh_body, {
            "X-GitHub-Delivery": "deliv-gh-1",
            "X-GitHub-Event": "pull_request",
            "X-Hub-Signature-256": gh_sig,
        }) == 200
        # Cross-job & cross-protocol isolation: gh headers rejected by okron job; wrong key rejected
        assert post_raw(port, "/webhook/ok", gh_body, {
            "X-GitHub-Delivery": "deliv-gh-2",
            "X-Hub-Signature-256": gh_sig,
        }) == 400
        bad_gh_sig = "sha256=" + hmac.digest(keys["cu"], gh_raw, "sha256").hex()
        assert post_raw(port, "/webhook/gh", gh_body, {
            "X-GitHub-Delivery": "deliv-gh-2",
            "X-Hub-Signature-256": bad_gh_sig,
        }) == 401

        # 2. Codeup token + delivery + event
        assert post_raw(port, "/webhook/cu", {"mr": 12}, {
            "X-Codeup-Delivery": "cu-evt-1",
            "X-Codeup-Event": "Merge Request Hook",
            "X-Codeup-Token": keys["cu"].decode("ascii"),
        }) == 202
        assert post_raw(port, "/webhook/cu", {"mr": 12}, {
            "X-Codeup-Delivery": "cu-evt-2",
            "X-Codeup-Token": keys["gl"].decode("ascii"),
        }) == 401

        # 3. GitLab token + UUID
        assert post_raw(port, "/webhook/gl", {"ref": "refs/heads/main"}, {
            "X-Gitlab-Event-UUID": "gl-uuid-1",
            "X-Gitlab-Event": "Push Hook",
            "X-Gitlab-Token": keys["gl"].decode("ascii"),
        }) == 202

        wait_for(lambda: (
            jobs.recent_runs("gh") and jobs.recent_runs("cu") and jobs.recent_runs("gl")
        ))

        # Doctor detects running webhook service and valid keys
        assert cli.main(["doctor"]) == 0
        doc_out = capsys.readouterr().out
        assert "webhook : running, 4 key(s) ok" in doc_out

    gh_run = jobs.recent_runs("gh")[0]
    assert '"event":"pull_request"' in gh_run["stdout_tail"]
    cu_run = jobs.recent_runs("cu")[0]
    assert '"event":"Merge Request Hook"' in cu_run["stdout_tail"]
    recent_gh = queue.recent("gh", 1)[0]
    assert recent_gh["event_type"] == "pull_request" and "payload" not in recent_gh


def test_webhook_prune_and_auto_retention_preserve_active_events(okdo_home, monkeypatch, capsys):
    queue = WebhookQueue(okdo_home / "webhook.sqlite3")
    for idx in range(4):
        assert queue.enqueue("alpha", f"done-{idx}", {"i": idx})
        claimed = queue.claim("alpha", merge=False)
        assert len(claimed) == 1
        queue.finish("alpha", [f"done-{idx}"], "ok", f"run-{idx}")
    assert queue.enqueue("alpha", "pending-1", {"live": True})
    assert queue.enqueue("beta", "b-done-1", {})
    assert queue.claim("beta", merge=False)
    queue.finish("beta", ["b-done-1"], "skipped", "run-b1")
    assert queue.enqueue("beta", "b-running", {})
    assert queue.claim("beta", merge=False)

    assert cli.main(["webhook", "prune", "--keep", "1", "--job", "alpha", "--dry-run"]) == 0
    dry = json.loads(capsys.readouterr().out)
    assert dry == {"job": "alpha", "kept": 1, "removed": 3, "dry_run": True}

    assert cli.main(["webhook", "prune", "--keep", "1"]) == 0
    real = json.loads(capsys.readouterr().out)
    assert real == {"job": "*", "kept": 2, "removed": 3, "dry_run": False}
    alpha_ids = [r["id"] for r in queue.recent("alpha", 10)]
    assert alpha_ids == ["pending-1", "done-3"]
    beta_rows = {r["id"]: r["status"] for r in queue.recent("beta", 10)}
    assert beta_rows == {"b-running": "running", "b-done-1": "skipped"}

    # Auto-retention cap during finish()
    monkeypatch.setattr(webhook_queue, "MAX_TERMINAL_PER_JOB", 2)
    for idx in range(3):
        assert queue.enqueue("capped", f"c-{idx}", {})
        assert queue.claim("capped", merge=False)
        queue.finish("capped", [f"c-{idx}"], "ok", f"rc-{idx}")
    assert [r["id"] for r in queue.recent("capped", 10)] == ["c-2", "c-1"]


def test_status_json_output_and_doctor_stopped(okdo_home, capsys):
    assert cli.main(["status", "--json"]) == 0
    empty = json.loads(capsys.readouterr().out)
    assert empty == {"gates": {}, "open_circuits": [], "alerts": []}

    core.append_log({"kind": "gate", "gate": "inbox", "decision": "skip", "ms": 10})
    core.append_log({"kind": "gate", "gate": "inbox", "decision": "run", "ms": 30})
    core.append_log({"kind": "alert", "code": "job_invalid", "name": "broken", "error": "bad cron"})
    assert cli.main(["status", "--json"]) == 0
    data = json.loads(capsys.readouterr().out)
    assert data["gates"]["inbox"]["run"] == 1
    assert data["gates"]["inbox"]["skip"] == 1
    assert data["gates"]["inbox"]["skip_rate"] == 0.5
    assert data["gates"]["inbox"]["avg_ms"] == 20
    assert data["alerts"][0]["code"] == "job_invalid"

    assert cli.main(["doctor"]) == 0
    assert "webhook : not configured" in capsys.readouterr().out
