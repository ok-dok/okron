"""CLI 兼容层与 ACP 运行时的业务桥接。

``agents.spawn()`` 对 ``protocol=acp`` 的 agent 调用 ``run_acp``；返回值与 CLI
harness 保持同一形状，调度层不需要知道下面跑的是哪种协议。
"""

from __future__ import annotations

import os
import time
from typing import Any

from .acp import AcpError, AcpProvider


def _expand(value: Any, values: dict[str, str]) -> str:
    # 延迟 import，避免 agents -> runtime -> agents 的模块初始化环。
    from . import agents as agents_mod
    return agents_mod.expand(str(value), values)


def _env_for(agent: dict[str, Any], values: dict[str, str]) -> dict[str, str]:
    env = dict(os.environ)
    env.update({str(k): _expand(v, values) for k, v in (agent.get("env") or {}).items()})
    job = values.get("job", "")
    run_id = values.get("run_id", "")
    env.update({
        "OKRON_JOB": job, "OKCRON_JOB": job, "OKDO_JOB": job,
        "OKRON_RUN_ID": run_id, "OKCRON_RUN_ID": run_id, "OKDO_RUN_ID": run_id,
    })
    if values.get("mcp_config"):
        env["OKRON_MCP_CONFIG"] = values["mcp_config"]
        env["OKCRON_MCP_CONFIG"] = values["mcp_config"]
        env["OKDO_MCP_CONFIG"] = values["mcp_config"]
    return env


def run_acp(agent: dict[str, Any], prompt: str, values: dict[str, str] | None = None,
            timeout_s: float | int | None = None) -> dict[str, Any]:
    """执行一次 ephemeral ACP prompt，返回 CLI spawn 兼容的结果。"""
    values = dict(values or {})
    values.setdefault("prompt", prompt)
    # prompt 只走 session/prompt，绝不进入 ACP 启动 argv / env 模板。
    argv_values = {k: v for k, v in values.items() if k != "prompt"}
    command = _expand(agent.get("command") or "", argv_values).strip()
    args = [_expand(arg, argv_values) for arg in (agent.get("args") or [])]
    argv = [command] + args
    cwd = _expand(agent.get("cwd") or "", argv_values).strip() or os.getcwd()
    timeout = float(timeout_s or agent.get("timeout_s") or 1800)
    started = time.monotonic()

    provider: AcpProvider | None = None
    session = None
    turn = None
    timed_out = False
    stop_reason: str | None = None
    session_id: str | None = None
    error: BaseException | None = None
    stderr = ""

    try:
        provider = AcpProvider(agent, cwd=cwd, env=_env_for(agent, argv_values))
        provider.start()
        session = provider.open_session(cwd=cwd)
        session_id = session.session_id
        turn = session.prompt(prompt)
        try:
            stop_reason = turn.wait(timeout)
        except AcpError as exc:
            if exc.code == "timeout":
                timed_out = True
                stop_reason = "cancelled"
                turn.cancel()
                try:
                    turn.wait(2.0)
                except AcpError:
                    pass
            else:
                error = exc
    except BaseException as exc:
        error = exc
    finally:
        output = turn.output() if turn is not None else ""
        full_output = turn.full_output() if turn is not None else ""
        client = provider.client if provider is not None else None
        if provider is not None:
            provider.stop()
        if client is not None:
            stderr = client.stderr_tail

    if timed_out:
        status, exit_code = "timeout", 124
    elif error is not None:
        status, exit_code = "error", 1
        if not stderr:
            stderr = f"{type(error).__name__}: {error}"
    elif stop_reason == "end_turn":
        status, exit_code = "ok", 0
    elif stop_reason:
        status, exit_code = "error", 1
        if not stderr:
            stderr = f"ACP stopReason={stop_reason}"
    else:
        status, exit_code = "error", 1
        if not stderr:
            stderr = "ACP prompt returned no stopReason"

    return {
        "status": status,
        "exit": exit_code,
        "ms": int((time.monotonic() - started) * 1000),
        "stdout": output[-8000:],
        "stderr": stderr[-4000:],
        "argv": argv,
        "truncated": len(full_output) > len(output) or len(stderr) > 4000,
        "protocol": "acp",
        "session_id": session_id,
        "stop_reason": stop_reason,
    }