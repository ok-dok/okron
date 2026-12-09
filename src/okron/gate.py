"""okron.gate — GATE/1 判定引擎与三种宿主协议输出。

门控脚本契约：stdout 最后一行非空文本是一个 JSON 对象，
    {"v":1,"decision":"run"|"skip","reason":str,"context":any,
     "not_before":epoch,"max_consecutive_skips":int}
退出码只表示门控自己坏没坏（0 正常 / 非 0 故障），决定永远在 JSON 里。
"""

from __future__ import annotations

import json
import os
import signal
import subprocess
import time
from pathlib import Path

from . import core

PROTOCOLS = ("hermes", "exit", "json")


# ------------------------------------------------------------------ 定位与状态


def resolve_gate(name: str) -> Path:
    if "/" in name or name.startswith("."):
        raise SystemExit(f"okron: illegal gate name {name!r}")
    dirs = core.gate_dirs()
    for root in dirs:
        for cand in (root / name, root / f"{name}.py", root / f"{name}.sh"):
            if cand.is_file():
                return cand
    raise SystemExit(f"okron: no gate {name!r} in {', '.join(map(str, dirs))}")


def gate_state_path(name: str) -> Path:
    return core.home() / "state" / f"{name}.json"


def load_gate_state(name: str) -> dict:
    return core.read_json(gate_state_path(name), {}) or {}


def save_gate_state(name: str, st: dict) -> None:
    core.write_json(gate_state_path(name), st)


# ------------------------------------------------------------------ 执行


def run_gate_script(name: str, gate: Path, st: dict,
                    env_extra: dict | None = None) -> tuple[bool, str, str, int, int]:
    """跑门控脚本，返回 (ok, stdout, stderr, ms, returncode)。"""
    timeout = core.env_float("OKRON_TIMEOUT", 20.0)
    max_output = core.env_int("OKRON_MAX_OUTPUT", 8192)
    overlap = core.env_int("OKRON_OVERLAP", 300)

    last_admit = float(st.get("last_admit_at") or 0)
    env = dict(os.environ)
    env.update({
        "GATE_NAME": name,
        "GATE_STATE": str(core.home() / "state"),
        "GATE_NOW": str(int(time.time())),
        "GATE_LAST_ADMIT": core.iso(max(0.0, last_admit - overlap)),
        "GATE_LAST_ADMIT_TS": str(int(max(0.0, last_admit - overlap))),
    })
    if env_extra:
        env.update({str(k): str(v) for k, v in env_extra.items() if v is not None})
    started = time.monotonic()
    try:
        proc = subprocess.Popen(
            [str(gate)], stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
            errors="replace", cwd=str(gate.parent), env=env, start_new_session=True,
        )
    except OSError as exc:
        return False, "", f"spawn failed: {exc}", 0, -1
    try:
        out, err = proc.communicate(timeout=timeout)
        ok = proc.returncode == 0
        err = (err or "").strip() or ("" if ok else f"exit {proc.returncode}")
    except subprocess.TimeoutExpired:
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
        except OSError:
            proc.kill()
        out, err = proc.communicate()
        ok, err = False, f"timeout after {timeout:.0f}s"
    return ok, (out or "")[-max_output:], (err or "")[-800:], int((time.monotonic() - started) * 1000), proc.returncode


def parse_verdict(stdout: str) -> dict | None:
    """取 stdout 最后一行非空文本解析判定；不认识就返回 None。"""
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


def verdict_problem(verdict: dict) -> str | None:
    """校验判定对象的可选字段类型；返回问题描述，None 表示合法。

    门控是半可信代码：把 `not_before` 写成 ISO 字符串这种错误必须在**判定层**
    折算成「门控失败」，否则会在 apply_gate_state 里抛 ValueError，
    越过断路器（状态没保存，连续失败计数永远不增加）。
    """
    nb = verdict.get("not_before")
    if nb is not None and (isinstance(nb, bool) or not isinstance(nb, (int, float))):
        return f"not_before must be epoch seconds (number), got {type(nb).__name__}"
    budget = verdict.get("max_consecutive_skips")
    if budget is not None and (isinstance(budget, bool) or not isinstance(budget, int) or budget < 0):
        return f"max_consecutive_skips must be a non-negative integer, got {budget!r}"
    return None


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


# ------------------------------------------------------------------ 判定


MAX_CONTEXT_CHARS = 8192


def clip_context(ctx):
    """门控 context 落 state：超长截断并显式标记，避免状态文件无限膨胀。"""
    if ctx is None:
        return None
    text = ctx if isinstance(ctx, str) else json.dumps(ctx, ensure_ascii=False)
    if len(text) <= MAX_CONTEXT_CHARS:
        return ctx
    return text[:MAX_CONTEXT_CHARS] + "…(truncated)"


def error_code(err: str, rc: int | None) -> str:
    """把失败归到稳定的审计码上：timeout / parse_error / crashed。"""
    text = (err or "").lower()
    if text.startswith("timeout"):
        return "timeout"
    if "invalid verdict" in text or "unparseable" in text:
        return "parse_error"
    return "crashed"


def decide(name: str, gate: Path, st: dict, env_extra: dict | None = None) -> dict:
    now = time.time()
    nb = float(st.get("not_before") or 0)
    if nb > now:
        return {"decision": "skip", "reason": f"backoff until {core.iso(nb)}",
                "context": None, "ms": 0, "error": "", "source": "backoff"}

    ok, out, err, ms, rc = run_gate_script(name, gate, st, env_extra=env_extra)
    verdict = parse_verdict(out) if ok else None
    if verdict is not None:
        problem = verdict_problem(verdict)
        if problem:
            verdict = None
            err = f"invalid verdict: {problem}"

    skip_exit = core.env_int("OKRON_SKIP_EXIT", 10)
    # 兼容 exit-code 约定：10=skip；JSON 永远优先
    if verdict is None and rc == skip_exit and not out.strip():
        verdict = {"v": 0, "decision": "skip", "reason": f"exit {rc} (no-work)"}
    elif verdict is None and ok and not out.strip():
        verdict = {"v": 0, "decision": "skip", "reason": "empty output (no-work)"}

    if verdict is None:
        detail = err or "unparseable verdict"
        errors = int(st.get("consecutive_errors") or 0) + 1
        limit = max(1, core.env_int("OKRON_MAX_ERRORS", 3))
        if errors >= limit:
            base = max(1.0, core.env_float("OKRON_ERROR_BACKOFF", 300.0))
            backoff = base * (2 ** min(errors - limit, 4))
            until = now + backoff
            return {"decision": "skip",
                    "reason": f"circuit open: {errors} consecutive errors, "
                              f"retry after {core.iso(until)}",
                    "context": None, "ms": ms, "error": detail,
                    "source": "circuit", "errors": errors, "opened": errors == limit,
                    "code": error_code(detail, rc), "exit": rc,
                    "not_before": until}
        open_policy = core.on_error_policy() != "closed"
        return {"decision": "run" if open_policy else "skip",
                "reason": "gate error → wake (fail-open)" if open_policy else "gate error → skip (fail-closed)",
                "context": None, "ms": ms, "error": detail,
                "source": "error", "errors": errors,
                "code": error_code(detail, rc), "exit": rc}

    verdict.update(ms=ms, error="", source="gate")
    if verdict.get("context") is not None:
        verdict["context"] = clip_context(verdict["context"])

    budget = int(verdict.get("max_consecutive_skips") or core.env_int("OKRON_MAX_SKIPS", 6))
    if verdict["decision"] == "skip" and int(st.get("consecutive_skips") or 0) >= budget:
        verdict.update(decision="run", reason=f"skip budget exhausted ({budget})", source="budget")
    return verdict


def apply_gate_state(st: dict, verdict: dict) -> dict:
    now = time.time()
    st.update(last_decision=verdict["decision"], last_reason=verdict.get("reason", ""),
              last_evaluated_at=now, last_duration_ms=verdict.get("ms", 0))
    source = verdict.get("source")
    if source == "error":
        st["consecutive_errors"] = int(st.get("consecutive_errors") or 0) + 1
        st["last_error"] = (verdict.get("error") or "")[:400]
    elif source == "circuit":
        st["consecutive_errors"] = int(verdict.get("errors") or st.get("consecutive_errors") or 0)
    elif source == "gate":
        st["consecutive_errors"] = 0
        st.pop("last_error", None)
    if verdict["decision"] == "run":
        st.update(consecutive_skips=0, last_admit_at=now, total_runs=int(st.get("total_runs") or 0) + 1)
        st.pop("not_before", None)
    else:
        st["consecutive_skips"] = int(st.get("consecutive_skips") or 0) + 1
        st["total_skips"] = int(st.get("total_skips") or 0) + 1
        if verdict.get("not_before"):
            st["not_before"] = float(verdict["not_before"])
    return st


def evaluate_gate(name: str, env_extra: dict | None = None) -> dict:
    core.ensure_dirs()
    # 同一门控可能被多个任务共用：读—跑—写必须串行，否则并发的两次评估
    # 会各自读到旧状态再互相覆盖（计数丢失、水位线回退），门控脚本也会被并发执行。
    with core.file_lock(f"gate-{name}"):
        gate = resolve_gate(name)
        st = load_gate_state(name)
        verdict = decide(name, gate, st, env_extra=env_extra)
        st = apply_gate_state(st, verdict)
        save_gate_state(name, st)
        core.append_log({"kind": "gate", "gate": name, "decision": verdict["decision"],
                         "reason": verdict.get("reason", ""), "source": verdict.get("source", ""),
                         "code": verdict.get("code", ""),
                         "ms": verdict.get("ms", 0), "error": (verdict.get("error") or "")[:200]})
        if verdict.get("source") == "circuit" and verdict.get("opened"):
            # 一次故障事件只告警一次：后续重试仍失败只更新状态，
            # 不然门控长期坏掉会按退避节奏一直刷告警。
            core.append_log({"kind": "alert", "code": "circuit_open", "gate": name,
                             "message": verdict.get("reason", ""),
                             "errors": st.get("consecutive_errors", 0),
                             "retry_at": core.iso(verdict.get("not_before")),
                             "last_error": (st.get("last_error") or "")[:200]})
    verdict["gate"] = name
    return verdict


# ------------------------------------------------------------------ 输出协议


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
    return 0 if run else core.env_int("OKRON_SKIP_EXIT", 10)