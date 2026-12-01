"""okdokit.call — 门控侧的一次性 MCP 调用（不经过常驻进程）。

约定：
- 默认只读；写工具需要注册时 `read_only=false` **且** 调用时 `--allow-write`
- 凭据由本进程从 `secrets/*.json` 读取，不进入门控脚本的环境与参数
- 输出是一个 JSON 对象，退出码 0 成功 / 2 策略拒绝 / 3 超时 / 1 其它失败
"""

from __future__ import annotations

import asyncio
import json
import os
import time

from . import core
from . import hub
from . import mcp as registry

MAX_OUTPUT = core.env_int("OKDO_CALL_MAX_OUTPUT", 8192)
DEFAULT_TIMEOUT = core.env_float("OKDO_CALL_TIMEOUT", 20.0)

EXIT_OK, EXIT_ERROR, EXIT_REFUSED, EXIT_TIMEOUT = 0, 1, 2, 3


def _serialize(result) -> dict:
    content = []
    for block in result.content or []:
        if getattr(block, "type", None) == "text":
            content.append({"type": "text", "text": block.text})
        else:
            content.append({"type": getattr(block, "type", "unknown")})
    return {
        "content": content,
        "structured": getattr(result, "structuredContent", None),
        "is_error": bool(getattr(result, "isError", False)),
    }


def _emit(payload: dict) -> None:
    text = json.dumps(payload, ensure_ascii=False, default=str)
    if len(text) > MAX_OUTPUT:
        payload = {"ok": payload.get("ok", False), "truncated": True,
                   "error": {"message": f"output exceeded {MAX_OUTPUT} chars"}}
        text = json.dumps(payload, ensure_ascii=False)
    print(text)


def _is_timeout(exc: BaseException) -> bool:
    if isinstance(exc, (asyncio.TimeoutError, TimeoutError)):
        return True
    if isinstance(exc, BaseExceptionGroup):
        return any(_is_timeout(e) for e in exc.exceptions)
    return False


async def run(server: str, tool: str, arguments: dict | None = None,
              allow_write: bool = False, timeout_s: float | None = None) -> int:
    started = time.monotonic()
    job = os.environ.get("OKDO_JOB") or None
    run_id = os.environ.get("OKDO_RUN_ID") or None

    def audit(ok: bool, extra: dict) -> None:
        core.append_log({"kind": "call", "server": server, "tool": tool, "ok": ok,
                         "ms": int((time.monotonic() - started) * 1000),
                         "job": job, "run_id": run_id, **extra})

    try:
        spec = registry.load(server)
    except SystemExit as exc:
        _emit({"ok": False, "error": {"code": "unknown_server", "message": str(exc)}})
        audit(False, {"error": "unknown_server"})
        return EXIT_ERROR

    if not spec.get("read_only", True) and not allow_write:
        _emit({"ok": False, "error": {"code": "write_not_allowed",
                                      "message": f"server {server} is read-write; pass --allow-write"}})
        audit(False, {"error": "refused_read_only"})
        return EXIT_REFUSED

    timeout = float(timeout_s or DEFAULT_TIMEOUT)
    try:
        async with asyncio.timeout(timeout):
            async with hub.connect(spec) as session:
                result = await session.call_tool(tool, arguments or {})
    except (asyncio.TimeoutError, TimeoutError):
        _emit({"ok": False, "error": {"code": "timeout", "message": f"no answer in {timeout:.0f}s"}})
        audit(False, {"error": "timeout"})
        return EXIT_TIMEOUT
    except BaseExceptionGroup as exc:
        # anyio 的 TaskGroup 会把超时包成 ExceptionGroup
        if _is_timeout(exc):
            _emit({"ok": False, "error": {"code": "timeout",
                                          "message": f"no answer in {timeout:.0f}s"}})
            audit(False, {"error": "timeout"})
            return EXIT_TIMEOUT
        _emit({"ok": False, "error": {"code": "transport", "message": str(exc)}})
        audit(False, {"error": "transport"})
        return EXIT_ERROR
    except Exception as exc:
        _emit({"ok": False, "error": {"code": "transport", "message": f"{type(exc).__name__}: {exc}"}})
        audit(False, {"error": type(exc).__name__})
        return EXIT_ERROR

    payload = _serialize(result)
    ok = not payload["is_error"]
    _emit({"ok": ok, "result": payload} if ok else {"ok": False, "error": payload})
    audit(ok, {"error": "" if ok else "tool_error"})
    return EXIT_OK if ok else EXIT_ERROR


def main(server: str, tool: str, args_json: str | None, allow_write: bool,
         timeout_s: float | None) -> int:
    arguments = {}
    if args_json:
        try:
            arguments = json.loads(args_json)
        except ValueError as exc:
            print(json.dumps({"ok": False, "error": {"code": "bad_args", "message": str(exc)}}))
            return EXIT_ERROR
        if not isinstance(arguments, dict):
            print(json.dumps({"ok": False, "error": {"code": "bad_args",
                                                     "message": "--args must be a JSON object"}}))
            return EXIT_ERROR
    return asyncio.run(run(server, tool, arguments, allow_write, timeout_s))