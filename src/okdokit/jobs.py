"""okdokit.jobs — 任务注册表与调度：gate → agent worker 的编排。

job 是唯一把三样东西绑在一起的地方：
    schedule（何时） + gate（该不该） + agent/prompt（做什么）

``okdo tick`` 由系统 cron 每分钟驱动；okdokit 自己不做长驻进程，
这样崩了也不会留下幽灵调度器。
"""

from __future__ import annotations

import json
import re
import subprocess
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime
from pathlib import Path

from . import agents as agents_mod
from . import core
from . import gate as gate_mod

NAME_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,63}$")


def job_path(name: str) -> Path:
    return core.home() / "jobs" / f"{name}.json"


def load(name: str) -> dict:
    data = core.read_json(job_path(name))
    if not data:
        raise SystemExit(f"okdo: unknown job {name!r} (okdo job list)")
    return data


def load_all(only_enabled: bool = False) -> list[dict]:
    out = []
    for path in sorted((core.home() / "jobs").glob("*.json")):
        data = core.read_json(path)
        if data and (not only_enabled or data.get("enabled", True)):
            out.append(data)
    return out


def validate(spec: dict) -> dict:
    name = str(spec.get("name") or "")
    if not NAME_RE.match(name):
        raise SystemExit(f"okdo: bad job name {name!r}")
    if not spec.get("prompt"):
        raise SystemExit("okdo: job needs --prompt")
    raw_schedule = spec.get("schedule")
    if isinstance(raw_schedule, dict) and raw_schedule.get("kind"):
        schedule = raw_schedule
    else:
        schedule = core.parse_schedule(str(raw_schedule or ""))
    gname = spec.get("gate")
    if gname:
        gate_mod.resolve_gate(str(gname))
    agent = spec.get("agent")
    if agent:
        agents_mod.load(str(agent))
    return {
        "name": name, "schedule": schedule, "gate": gname or None,
        "agent": agent or None, "prompt": str(spec["prompt"]),
        "enabled": bool(spec.get("enabled", True)),
        "allow_write": bool(spec.get("allow_write", False)),
        "timeout_s": int(spec["timeout_s"]) if spec.get("timeout_s") else None,
        "notify_command": spec.get("notify_command") or None,
        "created_at": spec.get("created_at") or time.time(),
        "last_run_at": spec.get("last_run_at"),
        "last_slot": spec.get("last_slot"),
        "last_status": spec.get("last_status"),
    }


def add(spec: dict) -> dict:
    core.ensure_dirs()
    spec = validate(spec)
    core.write_json(job_path(spec["name"]), spec)
    core.append_log({"kind": "job", "action": "add", "job": spec["name"]})
    return spec


def update(name: str, patch: dict) -> dict:
    spec = load(name)
    spec.update({k: v for k, v in patch.items() if v is not None})
    if "schedule" in patch and patch["schedule"]:
        spec["schedule"] = core.parse_schedule(patch["schedule"])
    spec = validate({**spec, "name": name})
    core.write_json(job_path(name), spec)
    return spec


def remove(name: str) -> bool:
    path = job_path(name)
    existed = path.exists()
    path.unlink(missing_ok=True)
    if existed:
        core.append_log({"kind": "job", "action": "remove", "job": name})
    return existed


def set_enabled(name: str, enabled: bool) -> dict:
    spec = load(name)
    spec["enabled"] = enabled
    core.write_json(job_path(name), spec)
    return spec


# ---------------------------------------------------------------- 执行


def build_prompt(job: dict, verdict: dict) -> str:
    prompt = job["prompt"]
    ctx = gate_mod.format_context(verdict.get("context"))
    if ctx:
        prompt += f"\n\n## Gate Context\n{ctx}"
    return prompt


def notify(job: dict, record: dict) -> None:
    cmd = job.get("notify_command")
    if not cmd:
        return
    try:
        subprocess.run(cmd, shell=True, input=json.dumps(record, ensure_ascii=False),
                       text=True, timeout=30, capture_output=True)
    except (OSError, subprocess.SubprocessError):
        pass


def run_job(job: dict, force: bool = False, now: datetime | None = None) -> dict:
    """执行一次：门控 → worker。返回 run record（同时落盘）。"""
    core.ensure_dirs()
    now = now or datetime.now()
    run_id = f"{job['name']}-{now.strftime('%Y%m%dT%H%M%S')}"
    started = time.time()
    record = {"run_id": run_id, "job": job["name"], "agent": job.get("agent"),
              "started_at": started, "gate": None, "status": None, "exit": None,
              "ms": 0, "stdout_tail": "", "stderr_tail": "", "prompt_chars": 0, "writes": 0}

    verdict = None
    if job.get("gate"):
        # 让门控里的 `okdo call` 知道自己在替哪个任务跑（写授权按任务判定）
        verdict = gate_mod.evaluate_gate(job["gate"],
                                         env_extra={"OKDO_JOB": job["name"],
                                                    "OKDO_RUN_ID": run_id})
        record["gate"] = {k: verdict.get(k) for k in ("gate", "decision", "reason", "source", "ms", "error")}
        if verdict["decision"] == "skip":
            if not force:
                record.update(status="skipped", ms=int((time.time() - started) * 1000))
                return _finish(job, record, now)
            verdict["reason"] = "forced by operator"

    if not job.get("agent"):
        record.update(status="error", stderr_tail="job has no agent", ms=0)
        return _finish(job, record, now)

    try:
        agent = agents_mod.load(job["agent"])
    except SystemExit as exc:
        record.update(status="error", exit=-1, ms=int((time.time() - started) * 1000),
                      stderr_tail=str(exc))
        return _finish(job, record, now)

    prompt = build_prompt(job, verdict or {"context": None})
    record["prompt_chars"] = len(prompt)

    values = {"prompt": prompt, "job": job["name"], "run_id": run_id,
              "gate_context": gate_mod.format_context((verdict or {}).get("context"))}
    if agent.get("mcp_target"):
        from . import mcp as mcp_mod
        try:
            values["mcp_config"] = str(mcp_mod.write_generated(agent["mcp_target"], only_readonly=True))
        except SystemExit:
            values["mcp_config"] = ""

    result = agents_mod.spawn(agent, prompt, values=values,
                              timeout_s=job.get("timeout_s") or agent.get("timeout_s"))
    record.update(status=result["status"], exit=result["exit"], ms=result["ms"],
                  stdout_tail=result["stdout"], stderr_tail=result["stderr"])
    return _finish(job, record, now)


def _finish(job: dict, record: dict, now: datetime) -> dict:
    job.update(last_run_at=now.timestamp(), last_slot=now.strftime("%Y-%m-%dT%H:%M"),
               last_status=record["status"])
    record["writes"] = core.take_writes(record.get("run_id"))
    core.write_json(job_path(job["name"]), job)
    runs_dir = core.home() / "runs" / job["name"]
    core.write_json(runs_dir / f"{record['run_id']}.json", record)
    core.append_log({"kind": "run", **{k: record.get(k) for k in
                                       ("run_id", "job", "agent", "status", "exit", "ms")},
                     "gate_decision": (record.get("gate") or {}).get("decision")})
    notify(job, record)
    return record


def _record_failure(job: dict, exc: BaseException, now: datetime) -> dict:
    """worker 根本没起来（门控缺失、配置错）时也要留一条 run record。

    否则 `okdo runs` 看不到这次失败，只剩一行日志——排查时以为任务没到期。
    """
    record = {
        "run_id": f"{job['name']}-{now.strftime('%Y%m%dT%H%M%S')}",
        "job": job["name"], "agent": job.get("agent"), "started_at": time.time(),
        "gate": None, "status": "error", "exit": -1, "ms": 0, "stdout_tail": "",
        "stderr_tail": f"{type(exc).__name__}: {exc}"[:4000], "prompt_chars": 0, "writes": 0,
    }
    job.update(last_run_at=now.timestamp(), last_slot=now.strftime("%Y-%m-%dT%H:%M"),
               last_status="error")
    core.write_json(job_path(job["name"]), job)
    core.write_json(core.home() / "runs" / job["name"] / f"{record['run_id']}.json", record)
    core.append_log({"kind": "run", "run_id": record["run_id"], "job": job["name"],
                     "agent": job.get("agent"), "status": "error", "exit": -1, "ms": 0,
                     "error": record["stderr_tail"][:200]})
    return record


def tick(now: datetime | None = None, max_parallel: int | None = None) -> list[dict]:
    """处理所有到期任务；任务之间并发，默认上限 ``OKDO_TICK_PARALLEL``（4）。

    并发是必需的：一个跑十分钟的 worker 不该把其余到期任务推到下一分钟。
    同一任务仍由单飞锁保证不会被两次 tick 同时跑。
    """
    now = now or datetime.now()
    due = [job for job in load_all(only_enabled=True) if core.job_is_due(job, now)]
    if not due:
        return []

    workers = max(1, int(max_parallel or core.env_int("OKDO_TICK_PARALLEL", 4)))
    results: dict[str, dict | None] = {}
    by_name = {job["name"]: job for job in due}

    def run_one(job: dict) -> dict | None:
        lock = core.acquire_lock(f"job-{job['name']}",
                                 stale_s=(job.get("timeout_s") or 3600) + 300)
        if lock is None:
            return None
        try:
            return run_job(job, now=now)
        finally:
            core.release_lock(lock)

    with ThreadPoolExecutor(max_workers=min(workers, len(due))) as pool:
        futures = {pool.submit(run_one, job): job["name"] for job in due}
        for future, name in futures.items():
            try:
                results[name] = future.result()
            except KeyboardInterrupt:
                raise
            except BaseException as exc:  # 含 SystemExit：坏任务不能掀翻整轮 tick
                results[name] = _record_failure(by_name[name], exc, now)

    out: list[dict] = []
    for job in due:
        record = results.get(job["name"])
        if record:
            out.append(record)
    return out


def recent_runs(job: str | None = None, limit: int = 10) -> list[dict]:
    roots = [core.home() / "runs" / job] if job else sorted((core.home() / "runs").glob("*"))
    rows = []
    for root in roots:
        if not root.is_dir():
            continue
        for path in sorted(root.glob("*.json"), key=lambda p: p.stat().st_mtime, reverse=True)[:limit]:
            data = core.read_json(path)
            if data:
                rows.append(data)
    rows.sort(key=lambda r: r.get("started_at") or 0, reverse=True)
    return rows[:limit]


def summary(spec: dict) -> str:
    sched = spec.get("schedule") or {}
    when = sched.get("raw") or sched.get("expr") or "?"
    rw = " rw" if spec.get("allow_write") else ""
    return (f"{spec['name']:20} {when:16} gate={str(spec.get('gate') or '-'):14} "
            f"agent={str(spec.get('agent') or '-'):10} last={spec.get('last_status') or '-'}{rw}")


def as_json(spec) -> str:
    return json.dumps(spec, ensure_ascii=False, indent=1)