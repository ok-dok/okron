"""任务调度：schedule 解析、到期判定、去重、单飞、run record。"""

import json
import time
from datetime import datetime, timedelta

import pytest

from okdokit import agents, core, jobs


def _job(name="t", **kw):
    base = {"name": name, "prompt": "hi", "schedule": "*/5 * * * *",
            "gate": None, "agent": "cat", "enabled": True}
    base.update(kw)
    return base


@pytest.fixture(autouse=True)
def _cat_agent(okdo_home):
    agents.add({"name": "cat", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})


def test_parse_cron_and_interval():
    assert core.parse_schedule("*/5 * * * *")["kind"] == "cron"
    assert core.parse_schedule("every 30m")["seconds"] == 1800
    assert core.parse_schedule("10s")["seconds"] == 10


def test_bad_schedule_is_rejected_at_registration(okdo_home):
    with pytest.raises(ValueError):
        core.parse_schedule("every 5 minutes")
    with pytest.raises(ValueError):
        core.parse_schedule("61 * * * *")


def test_job_needs_prompt(okdo_home):
    with pytest.raises(SystemExit):
        jobs.add({"name": "noprompt", "schedule": "*/5 * * * *"})


def test_due_on_the_minute_and_not_again():
    job = _job()
    job["schedule"] = core.parse_schedule("*/5 * * * *")
    at_1505 = datetime(2026, 12, 1, 15, 5)
    assert core.job_is_due(job, at_1505)
    job["last_slot"] = "2026-12-01T15:05"
    assert not core.job_is_due(job, at_1505)
    assert not core.job_is_due(job, at_1505 + timedelta(minutes=1))


def test_interval_job_uses_last_run():
    job = _job(schedule=core.parse_schedule("every 10m"), last_run_at=time.time() - 601)
    assert core.job_is_due(job)
    job["last_run_at"] = time.time() - 60
    assert not core.job_is_due(job)


def test_run_record_written_for_ok(okdo_home):
    spec = jobs.add(_job(name="ok"))
    rec = jobs.run_job(spec)
    assert rec["status"] == "ok"
    path = okdo_home / "runs" / "ok" / f"{rec['run_id']}.json"
    assert path.exists()
    assert json.loads(path.read_text())["status"] == "ok"


def test_skip_produces_no_worker(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    gate = scripts_dir / "nope.py"
    gate.write_text('#!/usr/bin/env python3\nprint(\'{"decision":"skip","reason":"none"}\')\n')
    gate.chmod(0o755)
    spec = jobs.add(_job(name="sk", gate="nope"))
    rec = jobs.run_job(spec)
    assert rec["status"] == "skipped"
    assert rec["stdout_tail"] == ""
    assert rec["prompt_chars"] == 0


def test_lock_prevents_double_run(okdo_home):
    lock = core.acquire_lock("job-x", stale_s=3600)
    assert lock is not None
    assert core.acquire_lock("job-x", stale_s=3600) is None
    core.release_lock(lock)
    assert core.acquire_lock("job-x", stale_s=3600) is not None


def test_stale_lock_is_reclaimed(okdo_home):
    lock = core.acquire_lock("job-y", stale_s=0)
    assert lock is not None
    import os
    os.utime(lock, (time.time() - 10, time.time() - 10))
    again = core.acquire_lock("job-y", stale_s=1)
    assert again is not None
    core.release_lock(again)


def test_tick_runs_due_jobs_once(okdo_home):
    jobs.add(_job(name="tickme"))
    at = datetime(2026, 12, 1, 15, 5)
    first = jobs.tick(now=at)
    assert len(first) == 1
    second = jobs.tick(now=at + timedelta(seconds=30))
    assert second == []


def test_output_is_truncated_in_record(okdo_home):
    agents.add({"name": "loud", "command": "/bin/sh",
                "args": ["-c", "yes x | head -c 20000"], "prompt_mode": "stdin"})
    spec = jobs.add(_job(name="loud", agent="loud"))
    rec = jobs.run_job(spec)
    assert rec["status"] == "ok"
    assert len(rec["stdout_tail"]) <= 8000