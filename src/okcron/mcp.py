"""okcron.mcp — MCP server 定义注册表与多格式导出。

okcron 只持有"怎么连"的定义（command/args/env 或 url/headers），
凭据由 :mod:`okcron.hub` 或宿主自己持有。
"""

from __future__ import annotations

import json
import re
from pathlib import Path

from . import core

NAME_RE = re.compile(r"^[a-z0-9][a-z0-9_.-]{0,63}$")

# 命名约定兜底：工具没给 annotations 时，动词开头/结尾按写处理。
# 宁可误判为写（调用方显式 --allow-write 即可放行），也不要把写工具当只读放过。
WRITE_TOKENS = {
    "write", "create", "update", "delete", "remove", "set", "add", "put", "patch",
    "post", "import", "upload", "send", "publish", "exec", "execute", "run", "apply",
    "approve", "reject", "cancel", "close", "drop", "move", "rename", "grant",
    "revoke", "enable", "disable", "reset", "submit", "commit", "push", "merge",
    "deploy", "start", "stop", "restart", "kill", "assign", "archive", "restore",
    "sync", "save", "insert", "upsert", "modify", "edit", "replace", "clear",
    "purge", "trigger", "invoke", "mark",
}
WRITE_SUFFIX_TOKENS = {"write", "update", "delete", "create", "remove", "upsert"}


def _annotation(annotations, key: str):
    if annotations is None:
        return None
    if isinstance(annotations, dict):
        return annotations.get(key)
    return getattr(annotations, key, None)


def tool_is_read_only(name: str, annotations=None) -> bool:
    """工具级只读判定：annotations 优先，其次命名约定。

    ``readOnlyHint=True`` 是唯一能把它判成只读的正面证据；没标注时按动词猜，
    猜不准一律归为写。
    """
    hint = _annotation(annotations, "readOnlyHint")
    if hint is not None:
        return bool(hint)
    if _annotation(annotations, "destructiveHint"):
        return False
    base = str(name).split("__")[-1].lower()
    tokens = [t for t in re.split(r"[^a-z0-9]+", base) if t]
    if not tokens:
        return True
    return not (tokens[0] in WRITE_TOKENS or tokens[-1] in WRITE_SUFFIX_TOKENS)


def server_path(name: str) -> Path:
    return core.home() / "mcp" / f"{name}.json"


def load(name: str) -> dict:
    path = server_path(name)
    data, error = core.load_definition(path)
    if error:
        raise SystemExit(f"okcron: mcp server {name!r} is invalid: {error}")
    if not data:
        raise SystemExit(f"okcron: unknown mcp server {name!r} (okcron mcp list)")
    if not isinstance(data.get("name"), str) or not NAME_RE.match(data["name"]):
        raise SystemExit(f"okcron: mcp server {name!r} is invalid: name missing or invalid")
    return data


def load_all(only_enabled: bool = False) -> list[dict]:
    out = []
    for path in sorted((core.home() / "mcp").glob("*.json")):
        data, error = core.load_definition(path)
        if error:
            core.note_problem("mcp", path.stem, error)
            continue
        if data is None:
            continue
        name = data.get("name")
        if not isinstance(name, str) or not NAME_RE.match(name):
            core.note_problem("mcp", path.stem, "name missing or invalid")
            continue
        if only_enabled and not data.get("enabled", True):
            continue
        core.clear_problem("mcp", path.stem)
        out.append(data)
    return out


def check_transport(spec: dict) -> str:
    """读侧校验：历史定义里可能留着已删除的 transport。"""
    transport = str(spec.get("transport") or ("stdio" if spec.get("command") else "http"))
    if transport not in ("stdio", "http"):
        raise SystemExit(
            f"okcron: mcp server {spec.get('name')!r} uses removed transport {transport!r}; "
            "re-add it with --transport http (HTTP+SSE deprecated 2025-03-26)")
    return transport


def validate(spec: dict) -> dict:
    name = str(spec.get("name") or "")
    if not NAME_RE.match(name):
        raise SystemExit(f"okcron: bad server name {name!r}")
    if "__" in name:
        raise SystemExit("okcron: server name must not contain '__' (reserved for tool namespacing)")
    transport = check_transport(spec)
    if transport == "stdio" and not spec.get("command"):
        raise SystemExit("okcron: stdio server needs --command")
    if transport == "http" and not spec.get("url"):
        raise SystemExit("okcron: http server needs --url")
    env = {}
    for item in spec.get("env") or []:
        if isinstance(item, dict):
            env.update({str(k): str(v) for k, v in item.items()})
        else:
            k, _, v = str(item).partition("=")
            if not k:
                raise SystemExit(f"okcron: bad --env {item!r} (want K=V)")
            env[k] = v
    headers = {}
    for item in spec.get("headers") or []:
        if isinstance(item, dict):
            headers.update({str(k): str(v) for k, v in item.items()})
        else:
            k, _, v = str(item).partition(":")
            if not k:
                raise SystemExit(f"okcron: bad --header {item!r} (want 'Name: value')")
            headers[k.strip()] = v.strip()
    return {
        "name": name, "transport": transport,
        "command": spec.get("command") or None,
        "args": core.normalize_args(spec.get("args")),
        "env": env,
        "url": spec.get("url") or None,
        "headers": headers,
        "read_only": bool(spec.get("read_only", True)),
        "enabled": bool(spec.get("enabled", True)),
        "description": spec.get("description") or "",
    }


def add(spec: dict) -> dict:
    core.ensure_dirs()
    spec = validate(spec)
    core.write_json(server_path(spec["name"]), spec)
    core.append_log({"kind": "mcp", "action": "add", "server": spec["name"]})
    return spec


def remove(name: str) -> bool:
    path = server_path(name)
    existed = path.exists()
    path.unlink(missing_ok=True)
    if existed:
        core.append_log({"kind": "mcp", "action": "remove", "server": name})
    return existed


# ---------------------------------------------------------------- 导出


def _plain(server: dict) -> dict:
    if server["transport"] == "stdio":
        entry = {"command": server["command"], "args": server.get("args") or []}
        if server.get("env"):
            entry["env"] = server["env"]
        return entry
    entry = {"type": server["transport"], "url": server["url"]}
    if server.get("headers"):
        entry["headers"] = server["headers"]
    return entry


def export_claude(servers: list[dict]) -> str:
    """Claude Code / Cursor / 多数客户端通用的 mcpServers JSON。"""
    return json.dumps({"mcpServers": {s["name"]: _plain(s) for s in servers}},
                      ensure_ascii=False, indent=1)


def _escape_toml_string(value: str) -> str:
    out = []
    for ch in str(value):
        if ch == "\\":
            out.append("\\\\")
        elif ch == '"':
            out.append('\\"')
        elif ch == "\n":
            out.append("\\n")
        elif ch == "\r":
            out.append("\\r")
        elif ch == "\t":
            out.append("\\t")
        elif ch == "\b":
            out.append("\\b")
        elif ch == "\f":
            out.append("\\f")
        elif ord(ch) < 0x20 or ord(ch) == 0x7F:
            out.append(f"\\u{ord(ch):04X}")
        else:
            out.append(ch)
    return "".join(out)


def _toml_str(value: str) -> str:
    return '"' + _escape_toml_string(value) + '"'


def _toml_key(name: str) -> str:
    """表名键：能当 bare key 就裸写，否则加引号。

    带点的 server 名（`a.b`）裸写会被 TOML 解释成嵌套表 `a → b`，
    与"名字叫 a.b 的 server"完全不是一回事。
    """
    text = str(name)
    if re.match(r"^[A-Za-z0-9_-]+$", text):
        return text
    return _toml_str(text)


def export_codex(servers: list[dict]) -> str:
    lines = []
    for s in servers:
        lines.append(f"[mcp_servers.{_toml_key(s['name'])}]")
        if s["transport"] == "stdio":
            lines.append(f"command = {_toml_str(s['command'])}")
            if s.get("args"):
                lines.append("args = [" + ", ".join(_toml_str(a) for a in s["args"]) + "]")
            if s.get("env"):
                pairs = ", ".join(f"{_toml_str(k)} = {_toml_str(v)}" for k, v in s["env"].items())
                lines.append(f"env = {{ {pairs} }}")
        else:
            lines.append(f"url = {_toml_str(s['url'])}")
            if s.get("headers"):
                pairs = ", ".join(f"{_toml_key(k)} = {_toml_str(v)}" for k, v in s["headers"].items())
                lines.append(f"http_headers = {{ {pairs} }}")
        lines.append("")
    return "\n".join(lines).rstrip() + "\n"


def export_hermes(servers: list[dict]) -> str:
    lines = ["mcp_servers:"]
    for s in servers:
        lines.append(f"  {s['name']}:")
        lines.append(f"    enabled: {'true' if s.get('enabled', True) else 'false'}")
        if s["transport"] == "stdio":
            lines.append(f"    command: {json.dumps(s['command'])}")
            if s.get("args"):
                lines.append("    args: " + json.dumps(s["args"], ensure_ascii=False))
            if s.get("env"):
                lines.append("    env: " + json.dumps(s["env"], ensure_ascii=False))
        else:
            lines.append(f"    url: {json.dumps(s['url'])}")
            if s.get("headers"):
                lines.append("    headers: " + json.dumps(s["headers"], ensure_ascii=False))
    return "\n".join(lines) + "\n"


EXPORTERS = {"claude": export_claude, "generic": export_claude, "codex": export_codex, "hermes": export_hermes}


def export(target: str, only_readonly: bool = False) -> str:
    if target not in EXPORTERS:
        raise SystemExit(f"okcron: unknown target {target!r} (claude|generic|codex|hermes)")
    servers = [s for s in load_all(only_enabled=True) if not only_readonly or s.get("read_only", True)]
    for spec in servers:
        check_transport(spec)  # 导出产物必须是客户端真能读的配置
    return EXPORTERS[target](servers)


def write_generated(target: str, only_readonly: bool = False) -> Path:
    """把导出结果落盘，返回路径（供 {{mcp_config}} 展开）。"""
    core.ensure_dirs()
    text = export(target, only_readonly=only_readonly)
    suffix = {"claude": "json", "generic": "json", "codex": "toml", "hermes": "yaml"}[target]
    path = core.home() / "generated" / f"mcp.{target}.{suffix}"
    # tick 并发时多个任务会写同一份文件；原子替换避免 Agent 读到半截配置。
    core.write_text_atomic(path, text, mode=0o600)  # 可能含用户声明的 env/header
    return path