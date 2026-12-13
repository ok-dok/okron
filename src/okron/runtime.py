"""CLI 兼容层与 ACP 运行时的业务桥接。

``agents.spawn()`` 对 ``protocol=acp`` 的 agent 调用 ``run_acp``；返回值与 CLI
harness 保持同一形状，调度层不需要知道下面跑的是哪种协议。
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import sys
import time
from collections.abc import Callable
from pathlib import Path
from typing import Any

from . import core
from .acp import AcpError, AcpProvider, AcpSession, Turn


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


def _hub_servers(profile: str | None) -> list[dict]:
    if not profile:
        return []
    if importlib.util.find_spec("mcp") is None:
        raise AcpError("MCP hub requires okron[hub]", "missing_dependency")
    return [{"name": "okron", "command": sys.executable,
             "args": ["-m", "okron.cli", "--home", str(core.home().resolve()),
                      "mcp", "serve", "--profile", profile], "env": []}]


def _wait_turn(turn: Turn, timeout: float, interrupt: Callable[[], str | None] | None) -> tuple[str, str | None]:
    deadline = time.monotonic() + timeout
    while not turn.completed:
        remaining = deadline - time.monotonic()
        cause = "timeout" if remaining <= 0 else interrupt() if interrupt else None
        if cause:
            turn.cancel()
            try:
                reason = turn.wait(2.0)
            except AcpError:
                return ("timeout" if cause == "timeout" else "interrupted"), None
            if cause == "timeout" or reason == "cancelled":
                return cause, reason
            break
        turn.wait_done(min(remaining, 0.1) if interrupt else remaining)
    reason = turn.wait(0)
    return ("ok" if reason == "end_turn" else "error"), reason


class AcpRunner:
    """同一个 Webhook 任务串行复用一个 Provider。无状态文件时只跑一次。"""

    def __init__(self, state_path: Path | None = None) -> None:
        self.state_path = state_path
        self.provider: AcpProvider | None = None
        self.session: AcpSession | None = None
        self.fingerprint = ""

    def __enter__(self) -> AcpRunner:
        return self

    def __exit__(self, *args: object) -> None:
        self.close()

    def close(self) -> None:
        if self.provider is not None:
            self.provider.stop()
        self.session = None
        self.provider = None

    def _connect(self, agent: dict, cwd: str, env: dict[str, str]) -> tuple[AcpSession, str]:
        servers = _hub_servers(agent.get("mcp_hub"))
        identity = json.dumps([agent, cwd, servers], sort_keys=True).encode()
        fingerprint = hashlib.sha256(identity).hexdigest()
        if self.provider and self.session and fingerprint == self.fingerprint:
            client = self.provider.client
            if client and client.proc and client.proc.poll() is None:
                return self.session, "reused"
        self.close()
        self.fingerprint = fingerprint
        saved = core.read_json(self.state_path, {}) if self.state_path else {}
        previous = None
        if isinstance(saved, dict) and saved.get("fingerprint") == fingerprint:
            previous = saved.get("session_id")
        self.provider = AcpProvider(agent, cwd=cwd, env=env).start()
        action = "new"
        if isinstance(previous, str) and previous:
            try:
                self.session = self.provider.open_session(cwd, servers, load_id=previous)
                return self.session, "loaded"
            except AcpError as exc:
                if exc.code not in ("unsupported", "protocol_error"):
                    raise
                action = "fallback"
                core.append_log({"kind": "acp", "action": "load_fallback", "code": exc.code,
                                 "job": env.get("OKRON_JOB")})
        self.session = self.provider.open_session(cwd, servers)
        if self.state_path:
            core.write_json(self.state_path, {"fingerprint": fingerprint, "session_id": self.session.session_id})
        return self.session, action

    def __call__(self, agent: dict, prompt: str, values: dict[str, str] | None = None,
                 timeout_s: float | None = None, *,
                 interrupt: Callable[[], str | None] | None = None) -> dict[str, Any]:
        # 常驻进程不能沿用首轮的运行 ID。显式按轮展开的启动配置变化时重建进程。
        fields = {k: v for k, v in (values or {}).items() if k != "prompt"}
        command = _expand(agent.get("command") or "", fields).strip()
        args = [_expand(arg, fields) for arg in agent.get("args") or []]
        cwd = os.path.abspath(_expand(agent.get("cwd") or "", fields) or os.getcwd())
        overrides = {k: _expand(v, fields) for k, v in (agent.get("env") or {}).items()}
        config = {**agent, "command": command, "args": args, "env": overrides}
        env = _env_for(agent, fields)
        if self.state_path:
            for key in ("OKRON_RUN_ID", "OKCRON_RUN_ID", "OKDO_RUN_ID"):
                env.pop(key, None)
        timeout = float(timeout_s or agent.get("timeout_s") or 1800)
        started = time.monotonic()
        session_id = action = reason = None
        turn = None
        status = "error"
        stderr = ""
        client = None
        try:
            session, action = self._connect(config, cwd, env)
            session_id = session.session_id
            client = session.provider.client
            turn = session.prompt(prompt)
            status, reason = _wait_turn(turn, timeout, interrupt)
            if status == "error":
                stderr = f"ACP stopReason={reason}"
            if reason is None and self.state_path:
                # 未确认取消，下一批不能接上可能仍在运行的旧会话。
                self.state_path.unlink(missing_ok=True)
        except (AcpError, OSError, ValueError) as exc:
            stderr = f"{type(exc).__name__}: {exc}"
            if isinstance(exc, AcpError) and exc.code == "timeout":
                status = "timeout"
        finally:
            if self.state_path is None or reason is None or status in ("timeout", "interrupted"):
                self.close()
        if client and client.stderr_tail:
            stderr = (client.stderr_tail + "\n" + stderr).strip()
        output = turn.full_output() if turn else ""
        exit_code = {"ok": 0, "timeout": 124, "replaced": 130, "interrupted": 130}.get(status, 1)
        return {
            "status": status, "exit": exit_code, "ms": int((time.monotonic() - started) * 1000),
            "stdout": output[-8000:], "stderr": stderr[-4000:], "argv": [command, *args],
            "truncated": len(output) > 8000 or len(stderr) > 4000, "protocol": "acp",
            "session_id": session_id, "stop_reason": reason, "session_action": action,
        }


def run_acp(agent: dict[str, Any], prompt: str, values: dict[str, str] | None = None,
            timeout_s: float | int | None = None) -> dict[str, Any]:
    return AcpRunner()(agent, prompt, values, timeout_s)
