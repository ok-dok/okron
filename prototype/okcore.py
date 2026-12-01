#!/usr/bin/env python3
"""okcore — 宿主无关的基础设施：路径、状态、日志、门控引擎、cron、锁。

GATE/1 契约（门控脚本）：stdout 末尾一行 JSON
    {"v":1,"decision":"run"|"skip","reason":str,"context":any,
     "not_before":epoch,"max_consecutive_skips":int}
退出码只表示门控自己坏没坏（0 正常 / 非 0 故障），决定永远在 JSON 里。
"""

from __future__ import annotations

import json
import os
import re
import signal
import subprocess
import time
from datetime import datetime
from pathlib import Path

# ------------------------------------------------------------------ 路径

OKDO_HOME = Path(os.environ.get("OKDO_HOME") or (Path.home() / ".okdokit"))
INSTALL_DIR = Path(__file__).resolve().parent
GATE_DIRS = [OKDO_HOME / "gates", INSTALL_DIR / "gates"]

TIMEOUT_S = float(os.environ.get("OKDO_TIMEOUT", "20"))
MAX_OUTPUT = int(os.environ.get("OKDO_MAX_OUTPUT", "8192"))
MAX_SKIPS = int(os.environ.get("OKDO_MAX_SKIPS", "6"))
ON_ERROR = os.environ.get("OKDO_ON_ERROR", "open").strip().lower()
OVERLAP_S = int(os.environ.get("OKDO_OVERLAP", "300"))
SKIP_EXIT = int(os.environ.get("OKDO_SKIP_EXIT", "10"))


def ensure_dirs() -> None:
    for sub in ("agents", "mcp", "jobs", "state", "runs", "locks", "generated", "gates"):
        (OKDO_HOME / sub).mkdir(parents=True, exist_ok=True)


def read_json(path: Path, default=None):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return default


def write_json(path: Path, obj) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    tmp = path.with_name(path.name + ".tmp")
    tmp.write_text(json.dumps(obj, ensure_ascii=False, indent=1), encoding="utf-8")
    tmp.replace(path)


def iso(ts: float | None) -> str:
    return "" if not ts else time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(ts))


def normalize_args(values) -> list[str]:
    """允许 --args '["-y","pkg"]' 的 JSON 写法，避免 -开头的参数被 argparse 吞掉。"""
    vals = list(values or [])
    if len(vals) == 1 and str(vals[0]).strip().startswith("["):
        try:
            parsed = json.loads(vals[0])
            if isinstance(parsed, list):
                return [str(v) for v in parsed]
        except ValueError:
            pass
    return [str(v) for v in vals]


# ------------------------------------------------------------------ 日志

def append_log(row: dict) -> None:
    try:
        path = OKDO_HOME / "log.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        row.setdefault("ts", iso(time.time()))
        with path.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps(row, ensure_ascii=False) + "\n")
    except OSError:
        pass


# ------------------------------------------------------------------ 锁

def acquire_lock(name: str, stale_s: float = 7200) -> Path | None:
    """O_EXCL 锁；持有者崩了按 mtime 判定 stale。返回锁路径或 None。"""
    path = OKDO_HOME / "locks" / f"{name}.lock"
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    except FileExistsError:
        try:
            if time.time() - path.stat().st_mtime > stale_s:
                path.unlink(missing_ok=True)
                fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
            else:
                return None
        except OSError:
            return None
    with os.fdopen(fd, "w") as fh:
        fh.write(f"{os.getpid()} {iso(time.time())}")
    return path


def release_lock(path: Path | None) -> None:
    if path:
        path.unlink(missing_ok=True)


# ------------------------------------------------------------------ 门控引擎

def resolve_gate(name: str) -> Path:
    if "/" in name or name.startswith("."):
        raise SystemExit(f"okdo: illegal gate name {name!r}")
    for root in GATE_DIRS:
        for cand in (root / name, root / f"{name}.py", root / f"{name}.sh"):
            if cand.is_file():
                return cand
    raise SystemExit(f"okdo: no gate {name!r} in {', '.join(map(str, GATE_DIRS))}")


def gate_state_path(name: str) -> Path:
    return OKDO_HOME / "state" / f"{name}.json"


def load_gate_state(name: str) -> dict:
    return read_json(gate_state_path(name), {}) or {}


def save_gate_state(name: str, st: dict) -> None:
    write_json(gate_state_path(name), st)


def run_gate_script(name: str, gate: Path, st: dict) -> tuple[bool, str, str, int, int]:
    last_admit = float(st.get("last_admit_at") or 0)
    env = dict(os.environ)
    env.update({
        "GATE_NAME": name,
        "GATE_STATE": str(OKDO_HOME / "state"),
        "GATE_NOW": str(int(time.time())),
        "GATE_LAST_ADMIT": iso(max(0.0, last_admit - OVERLAP_S)),
        "GATE_LAST_ADMIT_TS": str(int(max(0.0, last_admit - OVERLAP_S))),
    })
    started = time.monotonic()
    try:
        proc = subprocess.Popen(
            [str(gate)], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            errors="replace", cwd=str(gate.parent), env=env, start_new_session=True,
        )
    except OSError as exc:
        return False, "", f"spawn failed: {exc}", 0, -1
    try:
        out, err = proc.communicate(timeout=TIMEOUT_S)
        ok = proc.returncode == 0
        err = (err or "").strip() or ("" if ok else f"exit {proc.returncode}")
    except subprocess.TimeoutExpired:
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
        except OSError:
            proc.kill()
        out, err = proc.communicate()
        ok, err = False, f"timeout after {TIMEOUT_S:.0f}s"
    return ok, (out or "")[:MAX_OUTPUT], (err or "")[-800:], int((time.monotonic() - started) * 1000), proc.returncode


def parse_verdict(stdout: str) -> dict | None:
    lines = [ln for ln in (stdout or "").splitlines() if ln.strip()]
    if not lines:
        return None
    try:
        raw = json.loads(lines[-1].strip())
    except (ValueError, TypeError):
        return None
    if not isinstance(raw, dict):
        return None
    if "wakeAgent" in raw and "decision" not in raw:
        return {"v": 0, "decision": "run" if raw.get("wakeAgent") is not False else "skip",
                "reason": "legacy wakeAgent", "context": raw.get("context")}
    decision = str(raw.get("decision") or "").lower()
    if decision not in ("run", "skip"):
        return None
    raw["decision"] = decision
    return raw


def format_context(ctx) -> str:
    if ctx is None or ctx == "" or ctx == {} or ctx == []:
        return ""
    if isinstance(ctx, str):
        return ctx.rstrip()
    try:
        return "\n".join(
            f"- {k}: {v}" if isinstance(v, str) else f"- {k}: {json.dumps(v, ensure_ascii=False)}"
            for k, v in ctx.items())
    except AttributeError:
        return json.dumps(ctx, ensure_ascii=False)


def decide(name: str, gate: Path, st: dict) -> dict:
    now = time.time()
    nb = float(st.get("not_before") or 0)
    if nb > now:
        return {"decision": "skip", "reason": f"backoff until {iso(nb)}",
                "context": None, "ms": 0, "error": "", "source": "backoff"}

    ok, out, err, ms, rc = run_gate_script(name, gate, st)
    verdict = parse_verdict(out) if ok else None

    # 兼容 exit-code 约定：0=run / 10=skip；JSON 永远优先
    if verdict is None and rc == SKIP_EXIT and not out.strip():
        verdict = {"v": 0, "decision": "skip", "reason": f"exit {rc} (no-work)"}
    elif verdict is None and ok and not out.strip():
        verdict = {"v": 0, "decision": "skip", "reason": "empty output (no-work)"}

    if verdict is None:
        open_policy = ON_ERROR != "closed"
        return {"decision": "run" if open_policy else "skip",
                "reason": "gate error → wake (fail-open)" if open_policy else "gate error → skip (fail-closed)",
                "context": None, "ms": ms, "error": err or "unparseable verdict", "source": "error"}

    verdict.update(ms=ms, error="", source="gate")

    budget = int(verdict.get("max_consecutive_skips") or MAX_SKIPS)
    if verdict["decision"] == "skip" and int(st.get("consecutive_skips") or 0) >= budget:
        verdict.update(decision="run", reason=f"skip budget exhausted ({budget})", source="budget")
    return verdict


def apply_gate_state(st: dict, verdict: dict) -> dict:
    now = time.time()
    st.update(last_decision=verdict["decision"], last_reason=verdict.get("reason", ""),
              last_evaluated_at=now, last_duration_ms=verdict.get("ms", 0))
    if verdict["decision"] == "run":
        st.update(consecutive_skips=0, last_admit_at=now, total_runs=int(st.get("total_runs") or 0) + 1)
        st.pop("not_before", None)
    else:
        st["consecutive_skips"] = int(st.get("consecutive_skips") or 0) + 1
        st["total_skips"] = int(st.get("total_skips") or 0) + 1
        if verdict.get("not_before"):
            st["not_before"] = float(verdict["not_before"])
    return st


def evaluate_gate(name: str) -> dict:
    ensure_dirs()
    gate = resolve_gate(name)
    st = load_gate_state(name)
    verdict = decide(name, gate, st)
    save_gate_state(name, apply_gate_state(st, verdict))
    append_log({"kind": "gate", "gate": name, "decision": verdict["decision"],
                "reason": verdict.get("reason", ""), "source": verdict.get("source", ""),
                "ms": verdict.get("ms", 0), "error": (verdict.get("error") or "")[:200]})
    verdict["gate"] = name
    return verdict


# ------------------------------------------------------------------ 输出协议

PROTOCOLS = ("hermes", "exit", "json")


def emit(verdict: dict, protocol: str = "hermes") -> int:
    protocol = protocol if protocol in PROTOCOLS else "hermes"
    run = verdict["decision"] == "run"
    if protocol == "json":
        print(json.dumps(verdict, ensure_ascii=False, default=str))
        return 0
    body = format_context(verdict.get("context")) if run else ""
    if body:
        print(body)
    if protocol == "hermes":
        print(json.dumps({"wakeAgent": run}))
        return 0
    return 0 if run else SKIP_EXIT


# ------------------------------------------------------------------ cron

_FIELD_RE = re.compile(r"^\*(\/\d+)?$|^\d+(-\d+)?(\/\d+)?$")


def _parse_field(text: str, lo: int, hi: int) -> set[int]:
    values: set[int] = set()
    for part in text.split(","):
        part = part.strip()
        if not part:
            raise ValueError("empty cron field")
        step = 1
        if "/" in part:
            part, step_s = part.split("/", 1)
            step = int(step_s)
            if step <= 0:
                raise ValueError("bad step")
        if part == "*":
            start, end = lo, hi
        elif "-" in part:
            a, b = part.split("-", 1)
            start, end = int(a), int(b)
        else:
            start = end = int(part)
        if start < lo or end > hi or start > end:
            raise ValueError(f"out of range: {part}")
        values.update(range(start, end + 1, step))
    return values


def parse_cron(expr: str) -> dict:
    fields = expr.split()
    if len(fields) != 5:
        raise ValueError(f"need 5 cron fields, got {len(fields)}: {expr!r}")
    return {
        "minutes": _parse_field(fields[0], 0, 59),
        "hours": _parse_field(fields[1], 0, 23),
        "doms": _parse_field(fields[2], 1, 31),
        "months": _parse_field(fields[3], 1, 12),
        "dows": {d % 7 for d in _parse_field(fields[4], 0, 7)},
        "dom_restricted": fields[2] != "*",
        "dow_restricted": fields[4] != "*",
    }


def cron_matches(parsed: dict, dt: datetime) -> bool:
    if dt.minute not in parsed["minutes"] or dt.hour not in parsed["hours"] or dt.month not in parsed["months"]:
        return False
    dom_ok = dt.day in parsed["doms"]
    dow_ok = (dt.weekday() + 1) % 7 in parsed["dows"]  # Python Mon=0 → cron Sun=0
    if parsed["dom_restricted"] and parsed["dow_restricted"]:
        return dom_ok or dow_ok
    return dom_ok and dow_ok


_INTERVAL_RE = re.compile(r"^(?:every\s+)?(\d+)\s*([smh])$")


def parse_schedule(text: str) -> dict:
    text = (text or "").strip()
    m = _INTERVAL_RE.match(text)
    if m:
        n, unit = int(m.group(1)), m.group(2)
        return {"kind": "interval", "seconds": n * {"s": 1, "m": 60, "h": 3600}[unit], "raw": text}
    parse_cron(text)  # validate
    return {"kind": "cron", "expr": text, "raw": text}


def job_is_due(job: dict, now: datetime | None = None) -> bool:
    now = now or datetime.now()
    sched = job.get("schedule") or {}
    if sched.get("kind") == "interval":
        last = float(job.get("last_run_at") or 0)
        return (now.timestamp() - last) >= max(1, int(sched.get("seconds") or 60))
    slot = now.strftime("%Y-%m-%dT%H:%M")
    if job.get("last_slot") == slot:
        return False
    return cron_matches(parse_cron(sched.get("expr", "")), now)