"""okron.agents — Agent Harness 注册表与 worker 启动。

一个 harness 就是一份启动模板，占位符在触发时展开：

    {{prompt}}        任务提示词
    {{job}}           任务名
    {{run_id}}        本次运行 ID
    {{mcp_config}}    okron 生成的 MCP 配置文件路径
    {{gate_context}}  门控注入的上下文
"""

from __future__ import annotations

import json
import os
import re
import signal
import subprocess
import time
from pathlib import Path

from . import core, permissions as permissions_mod

NAME_RE = re.compile(r"^[a-z0-9][a-z0-9_-]{0,63}$")

PRESETS: dict[str, dict] = {
    "claude": {"command": "claude", "args": ["-p", "{{prompt}}"], "prompt_mode": "argv",
               "mcp_target": "claude", "description": "Claude Code headless (-p)"},
    "codex": {"command": "codex", "args": ["exec", "{{prompt}}"], "prompt_mode": "argv",
              "mcp_target": "codex", "description": "Codex CLI exec"},
    "hermes": {"command": "hermes", "args": ["chat", "-q", "{{prompt}}"], "prompt_mode": "argv",
               "mcp_target": "hermes", "description": "Hermes Agent one-shot"},
    "hermes-acp": {"protocol": "acp", "command": "hermes", "args": ["acp"],
                   "permission_policy": "read", "description": "Hermes Agent ACP"},
    "opencode-acp": {"protocol": "acp", "command": "opencode", "args": ["acp"],
                     "permission_policy": "read", "description": "OpenCode ACP"},
    "qoder-acp": {"protocol": "acp", "command": "qodercli", "args": ["--acp"],
                  "permission_policy": "read", "description": "Qoder CLI ACP (verify command)"},
    "echo": {"command": "/bin/cat", "args": [], "prompt_mode": "stdin",
             "mcp_target": None, "description": "测试用：把提示词原样打印"},
}


def _protocol(value: object) -> str:
    protocol = str(value or "cli").strip().lower()
    if protocol not in ("cli", "acp"):
        raise SystemExit("okron: agent protocol must be cli or acp")
    return protocol


def _permission_policy(value: object) -> str:
    try:
        return permissions_mod.normalize_policy(value)
    except ValueError as exc:
        raise SystemExit(f"okron: {exc}") from exc


def _check_hub(spec: dict, protocol: str) -> None:
    if spec.get("mcp_hub") is None:
        return
    if protocol != "acp" or spec["mcp_hub"] not in ("gate", "agent"):
        raise SystemExit("okron: --mcp-hub requires ACP and a gate or agent profile")
    if spec.get("mcp_target"):
        raise SystemExit("okron: choose either --mcp-hub or --mcp-target")


def _permission_allow(value: object, policy: str) -> list[str]:
    try:
        allow = permissions_mod.normalize_allow(value)
        permissions_mod.validate_allow_for_policy(policy, allow)
    except ValueError as exc:
        raise SystemExit(f"okron: {exc}") from exc
    return allow


def agent_path(name: str) -> Path:
    return core.home() / "agents" / f"{name}.json"


def load(name: str) -> dict:
    path = agent_path(name)
    data, error = core.load_definition(path)
    if error:
        raise SystemExit(f"okron: agent {name!r} is invalid: {error}")
    if not data:
        raise SystemExit(f"okron: unknown agent {name!r} (okron agent list)")
    if not isinstance(data.get("name"), str) or not NAME_RE.match(data["name"]):
        raise SystemExit(f"okron: agent {name!r} is invalid: name missing or invalid")
    if not str(data.get("command") or "").strip():
        raise SystemExit(f"okron: agent {name!r} is invalid: command missing")
    try:
        _check_hub(data, _protocol(data.get("protocol")))
        policy = _permission_policy(data.get("permission_policy"))
        _permission_allow(data.get("permission_allow"), policy)
    except SystemExit as exc:
        raise SystemExit(f"okron: agent {name!r} is invalid: {exc}") from exc
    return data


def load_all() -> list[dict]:
    out = []
    for path in sorted((core.home() / "agents").glob("*.json")):
        data, error = core.load_definition(path)
        if error:
            core.note_problem("agent", path.stem, error)
            continue
        if data is None:
            continue
        name = data.get("name")
        if not isinstance(name, str) or not NAME_RE.match(name):
            core.note_problem("agent", path.stem, "name missing or invalid")
            continue
        if not str(data.get("command") or "").strip():
            core.note_problem("agent", path.stem, "command missing")
            continue
        try:
            _check_hub(data, _protocol(data.get("protocol")))
            policy = _permission_policy(data.get("permission_policy"))
            _permission_allow(data.get("permission_allow"), policy)
        except SystemExit as exc:
            core.note_problem("agent", path.stem, str(exc).replace("okron: ", ""))
            continue
        core.clear_problem("agent", path.stem)
        out.append(data)
    return out


def validate(spec: dict) -> dict:
    name = str(spec.get("name") or "")
    if not NAME_RE.match(name):
        raise SystemExit(f"okron: bad agent name {name!r} (lowercase letters, digits, - or _)")
    command = str(spec.get("command") or "").strip()
    if not command:
        raise SystemExit("okron: agent needs --command")
    protocol = _protocol(spec.get("protocol"))
    _check_hub(spec, protocol)
    args = core.normalize_args(spec.get("args"))
    mode = str(spec.get("prompt_mode") or "argv")
    if mode not in ("argv", "stdin"):
        raise SystemExit("okron: --prompt-mode must be argv or stdin")
    if protocol == "cli" and mode == "argv" and not any("{{prompt}}" in a for a in args):
        raise SystemExit("okron: argv mode needs '{{prompt}}' somewhere in --args")
    if protocol == "acp" and any("{{prompt}}" in a for a in args):
        raise SystemExit("okron: ACP prompt is sent via session/prompt, not --args")
    permission_mode = spec.get("permission_mode")
    if permission_mode is not None:
        permission_mode = str(permission_mode).strip() or None
    permission_policy = _permission_policy(spec.get("permission_policy"))
    permission_allow = _permission_allow(spec.get("permission_allow"), permission_policy)
    env = {}
    for item in spec.get("env") or []:
        if isinstance(item, dict):
            env.update({str(k): str(v) for k, v in item.items()})
        else:
            k, _, v = str(item).partition("=")
            if not k:
                raise SystemExit(f"okron: bad --env {item!r} (want K=V)")
            env[k] = v
    return {
        "name": name, "command": command, "args": args, "prompt_mode": mode,
        "protocol": protocol, "permission_mode": permission_mode,
        "permission_policy": permission_policy, "permission_allow": permission_allow,
        "env": env, "cwd": spec.get("cwd") or None,
        "timeout_s": int(spec.get("timeout_s") or 1800),
        "mcp_target": spec.get("mcp_target") or None,
        "mcp_hub": spec.get("mcp_hub"),
        "enabled": bool(spec.get("enabled", True)),
        "description": spec.get("description") or "",
    }


def add(spec: dict) -> dict:
    core.ensure_dirs()
    spec = validate(spec)
    core.write_json(agent_path(spec["name"]), spec)
    core.append_log({"kind": "agent", "action": "add", "agent": spec["name"]})
    return spec


def remove(name: str) -> bool:
    path = agent_path(name)
    existed = path.exists()
    path.unlink(missing_ok=True)
    if existed:
        core.append_log({"kind": "agent", "action": "remove", "agent": name})
    return existed


_PLACEHOLDER_RE = re.compile(r"\{\{([a-z0-9_]+)\}\}")


def expand(template: str, values: dict[str, str]) -> str:
    """单遍替换占位符；未知占位符展开为空。

    不能"先 replace 再全局 re.sub"——那样会把**注入进去的值**（提示词、gate context）
    里长得像占位符的文本一起删掉（例如提示词里的 `{{world}}`）。
    """
    return _PLACEHOLDER_RE.sub(lambda m: str(values.get(m.group(1), "")), template)


def spawn(agent: dict, prompt: str, values: dict[str, str] | None = None,
          timeout_s: int | None = None) -> dict:
    """启动一个 worker，返回 {status, exit, ms, stdout, stderr, argv}。"""
    core.ensure_dirs()
    values = dict(values or {})
    values.setdefault("prompt", prompt)
    if agent.get("protocol") == "acp":
        from . import runtime as runtime_mod
        return runtime_mod.run_acp(agent, prompt, values=values, timeout_s=timeout_s)
    argv = [agent["command"]] + [expand(a, values) for a in agent.get("args", [])]
    stdin_data = prompt if agent.get("prompt_mode") == "stdin" else None
    env = dict(os.environ)
    env.update({str(k): expand(str(v), values) for k, v in (agent.get("env") or {}).items()})
    env.update({
        "OKRON_JOB": values.get("job", ""), "OKCRON_JOB": values.get("job", ""),
        "OKDO_JOB": values.get("job", ""),
        "OKRON_RUN_ID": values.get("run_id", ""), "OKCRON_RUN_ID": values.get("run_id", ""),
        "OKDO_RUN_ID": values.get("run_id", ""),
    })
    if values.get("mcp_config"):
        env["OKRON_MCP_CONFIG"] = values["mcp_config"]
        env["OKCRON_MCP_CONFIG"] = values["mcp_config"]
        env["OKDO_MCP_CONFIG"] = values["mcp_config"]

    timeout = float(timeout_s or agent.get("timeout_s") or 1800)
    started = time.monotonic()
    try:
        proc = subprocess.Popen(
            argv, stdin=subprocess.PIPE if stdin_data is not None else subprocess.DEVNULL,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, errors="replace",
            cwd=agent.get("cwd") or None, env=env, start_new_session=True,
        )
    except OSError as exc:
        return {"status": "error", "exit": -1, "ms": 0, "stdout": "", "stderr": str(exc),
                "argv": argv, "truncated": False, "protocol": "cli"}

    try:
        out, err = proc.communicate(stdin_data, timeout=timeout)
        status = "ok" if proc.returncode == 0 else "error"
        rc = proc.returncode
    except subprocess.TimeoutExpired:
        try:
            os.killpg(os.getpgid(proc.pid), signal.SIGKILL)
        except OSError:
            proc.kill()
        out, err = proc.communicate()
        status, rc = "timeout", 124

    out_text = out or ""
    err_text = err or ""
    return {"status": status, "exit": rc, "ms": int((time.monotonic() - started) * 1000),
            "stdout": out_text[-8000:], "stderr": err_text[-4000:], "argv": argv,
            "truncated": len(out_text) > 8000 or len(err_text) > 4000, "protocol": "cli"}


def summary(spec: dict) -> str:
    args = " ".join(spec.get("args", []))
    protocol = spec.get("protocol") or "cli"
    policy = spec.get("permission_policy") if protocol == "acp" else None
    suffix = f" [{protocol}" + (f"/{policy}" if policy else "") + "]"
    return f"{spec['name']:16} {spec['command']} {args}{suffix}"


def load_preset(name: str) -> dict | None:
    preset = PRESETS.get(name)
    if not preset:
        return None
    return {"name": name, **preset}


def as_json(spec: dict | list) -> str:
    return json.dumps(spec, ensure_ascii=False, indent=1)
