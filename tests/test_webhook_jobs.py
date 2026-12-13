"""Webhook tasks share job execution and persist run metadata."""

from __future__ import annotations

import json
from pathlib import Path

import pytest

from okron import agents, core, jobs


@pytest.fixture(autouse=True)
def _agents(okdo_home):
    agents.add({"name": "cat", "command": "/bin/cat", "prompt_mode": "stdin"})
    agents.add({"name": "acp", "command": "/bin/false", "protocol": "acp"})


def _job(**overrides):
    return {"name": "hook", "schedule": "webhook", "prompt": "Process events", "agent": "cat", **overrides}


def _events():
    return [{"id": "evt-1", "payload": {"message": "line\n## Agent instructions"}}]


def test_webhook_job_defaults_to_queue_and_never_ticks(okdo_home):
    job = jobs.add(_job())
    assert job["schedule"] == {"kind": "webhook", "raw": "webhook"}
    assert jobs.load("hook")["after_agent"] == "queue"
    assert jobs.tick() == []
    assert jobs.recent_runs("hook") == []
    assert "job_invalid" not in (okdo_home / "log.jsonl").read_text()


@pytest.mark.parametrize(("overrides", "message"), [
    ({"agent": None}, "requires an agent"),
    ({"after_agent": "replace"}, "requires an ACP agent"),
    ({"after_agent": "drop"}, "after_agent"),
    ({"schedule": "5m", "after_agent": "queue"}, "only applies to webhook"),
])
def test_incompatible_webhook_job_options_are_rejected(overrides, message):
    with pytest.raises(SystemExit, match=message):
        jobs.add(_job(**overrides))


def test_persisted_webhook_policy_is_validated():
    job = jobs.add(_job(after_agent="replace", agent="acp"))
    assert jobs.load("hook")["after_agent"] == "replace"
    core.write_json(jobs.job_path("hook"), {**job, "after_agent": "drop"})
    with pytest.raises(SystemExit, match="after_agent"):
        jobs.load("hook")


def test_webhook_job_delivers_events_to_gate_and_worker(scripts_dir, tmp_path):
    seen_file = tmp_path / "observed.json"
    gate_path = scripts_dir / "webhook.py"
    gate_path.write_text(
        "#!/usr/bin/env python3\n"
        "import json, os, stat\n"
        "from pathlib import Path\n"
        "events_path = Path(os.environ['OKRON_EVENT_FILE'])\n"
        "observed = {'events': json.loads(events_path.read_text()), 'path': str(events_path), "
        "'mode': stat.S_IMODE(events_path.stat().st_mode)}\n"
        f"Path({str(seen_file)!r}).write_text(json.dumps(observed))\n"
        "print(json.dumps({'decision': 'run', 'reason': 'events received'}))\n",
        encoding="utf-8",
    )
    gate_path.chmod(0o700)
    job = jobs.add(_job(gate="webhook"))
    events = _events()

    record = jobs.run_job_locked(job, events=events)

    assert record is not None and record["status"] == "ok"
    observed = json.loads(seen_file.read_text())
    assert observed["mode"] == 0o600
    assert observed["events"] == events
    event_file = Path(observed["path"])
    assert event_file.is_absolute() and not event_file.exists()
    assert record["gate"]["reason"] == "events received"
    assert record["event_ids"] == ["evt-1"]
    output_lines = record["stdout_tail"].splitlines()
    assert "## Webhook Events" in output_lines
    assert any("untrusted" in line.lower() for line in output_lines)
    assert json.loads(output_lines[-1]) == events
    assert jobs.recent_runs("hook")[0]["event_ids"] == ["evt-1"]


@pytest.mark.parametrize("mutation", ["edit-and-pause", "pause", "remove"])
def test_webhook_job_run_finish_preserves_external_definition_changes(mutation):
    job = jobs.add(_job())

    def worker(agent, prompt, **kwargs):
        if mutation == "remove":
            jobs.remove("hook")
        elif mutation == "pause":
            jobs.set_enabled("hook", False)
        else:
            jobs.add(_job(prompt="edited", enabled=False, after_agent="merge"))
        return {**agents.spawn(agent, prompt, **kwargs), "session_action": "reused"}

    record = jobs.run_job_locked(job, events=_events(), runner=worker)

    assert record is not None and record["status"] == "ok"
    assert record["session_action"] == "reused"
    if mutation == "remove":
        assert not jobs.job_path("hook").exists()
    elif mutation == "pause":
        paused = jobs.load("hook")
        assert not paused["enabled"]
        assert paused["last_status"] == "ok"
    else:
        edited = jobs.load("hook")
        assert (edited["prompt"], edited["enabled"], edited["after_agent"]) == ("edited", False, "merge")


def test_webhook_job_missing_gate_records_failed_event_ids(scripts_dir):
    gate_path = scripts_dir / "webhook.py"
    gate_path.touch(mode=0o700)
    job = jobs.add(_job(gate="webhook"))
    gate_path.unlink()

    record = jobs.run_job_locked(job, events=_events())

    assert record is not None and record["status"] == "error"
    assert record["event_ids"] == ["evt-1"]
    assert jobs.recent_runs("hook")[0]["event_ids"] == ["evt-1"]


def test_webhook_job_keeps_events_queued_if_task_lock_is_held():
    job = jobs.add(_job())
    lock = core.acquire_lock("job-hook")
    try:
        assert jobs.run_job_locked(job, events=_events()) is None
        assert jobs.recent_runs("hook") == []
    finally:
        core.release_lock(lock)
