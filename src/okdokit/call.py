"""okdokit.call — 门控侧的一次性 MCP 调用（不经过常驻进程）。

约定：
- 默认只读；写调用必须同时满足「任务声明 ``allow_write=true``」＋「本次带 ``--allow-write``」
- 写不写由**工具级**判定：``annotations.readOnlyHint`` 优先，没标注时按动词猜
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


class _Refused(Exception):
    def __init__(self, code: str, message: str):
        super().__init__(message)
        self.code = code
        self.message = message


class _UnknownTool(Exception):
    pass


def _task_grant() -> bool | None:
    """True=任务已声明 allow_write；False=任务没声明；None=不在任务里（人工调用）。"""
    job = os.environ.get("OKDO_JOB")
    if not job:
        return None
    from . import jobs as jobs_mod
    try:
        spec = jobs_mod.load(job)
    except SystemExit:
        return False  # 找不到任务定义就当作没授权
    return bool(spec.get("allow_write"))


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


def _minimal(payload: dict, limit: int) -> str:
    return json.dumps({
        "ok": payload.get("ok", False),
        "truncated": True,
        "error": {"code": "output_too_large", "message": f"output exceeded {limit} chars"},
    }, ensure_ascii=False)


def _shrink(payload: dict, limit: int) -> str:
    """超限时保留能装下的结果块，而不是把整个 result 丢掉。

    门控脚本读的是 ``result.content``，直接换成 error 会让它以为调用失败或拿不到数据。
    结构化字段通常只是 content 的副本，超限时先丢它，再截文本块。
    """
    marked = {**payload, "truncated": True}
    result = marked.get("result")
    if not isinstance(result, dict):
        return _minimal(marked, limit)

    result = dict(result)
    structured = result.get("structured")
    if structured is not None:
        size = len(json.dumps(structured, ensure_ascii=False, default=str))
        if size > limit // 2:
            result["structured"] = None
            result["structured_dropped"] = True

    shell = {**marked, "result": {**result, "content": []}}
    budget = max(256, limit - len(json.dumps(shell, ensure_ascii=False, default=str)) - 64)
    kept: list = []
    dropped = 0
    for block in result.get("content") or []:
        chunk = json.dumps(block, ensure_ascii=False, default=str)
        if len(chunk) <= budget:
            kept.append(block)
            budget -= len(chunk)
            continue
        if not kept and isinstance(block, dict) and block.get("type") == "text":
            room = max(64, budget - 40)
            kept.append({**block, "text": str(block.get("text", ""))[:room] + "…"})
            budget = 0
            continue
        dropped += 1

    out = {**marked, "result": {**result, "content": kept, "dropped_blocks": dropped}}
    for _ in range(3):
        text = json.dumps(out, ensure_ascii=False, default=str)
        if len(text) <= limit:
            return text
        if not kept or not isinstance(kept[0], dict) or kept[0].get("type") != "text":
            break
        current = str(kept[0].get("text", ""))
        if len(current) <= 64:
            break
        over = len(text) - limit
        kept[0] = {**kept[0], "text": current[: max(64, len(current) - over - 32)] + "…"}
        out["result"]["content"] = kept
    return _minimal(marked, limit)


def _emit(payload: dict) -> None:
    text = json.dumps(payload, ensure_ascii=False, default=str)
    print(text if len(text) <= MAX_OUTPUT else _shrink(payload, MAX_OUTPUT))


def _first(exc: BaseException, cls):
    """在 ExceptionGroup 里找第一个指定类型的异常（anyio 会把 body 异常包起来）。"""
    if isinstance(exc, cls):
        return exc
    if isinstance(exc, BaseExceptionGroup):
        for sub in exc.exceptions:
            found = _first(sub, cls)
            if found is not None:
                return found
    return None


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

    def refuse(code: str, message: str) -> int:
        _emit({"ok": False, "error": {"code": code, "message": message}})
        audit(False, {"error": code})
        return EXIT_REFUSED

    def timeout_error() -> int:
        _emit({"ok": False, "error": {"code": "timeout", "message": f"no answer in {timeout:.0f}s"}})
        audit(False, {"error": "timeout"})
        return EXIT_TIMEOUT

    try:
        spec = registry.load(server)
    except SystemExit as exc:
        _emit({"ok": False, "error": {"code": "unknown_server", "message": str(exc)}})
        audit(False, {"error": "unknown_server"})
        return EXIT_ERROR

    server_rw = not spec.get("read_only", True)
    grant = _task_grant()
    grant_message = f"job {job!r} does not declare allow_write=true"
    if server_rw and not allow_write:
        return refuse("write_not_allowed", f"server {server} is read-write; pass --allow-write")
    if server_rw and grant is False:
        return refuse("task_not_allowed", grant_message)

    timeout = float(timeout_s or DEFAULT_TIMEOUT)
    write_call = server_rw
    try:
        async with asyncio.timeout(timeout):
            async with hub.connect(spec) as session:
                listed = await session.list_tools()
                found = next((t for t in listed.tools if t.name == tool), None)
                if found is None:
                    raise _UnknownTool(
                        f"unknown tool {tool!r} on {server} (have: "
                        f"{', '.join(sorted(t.name for t in listed.tools)[:8])})")
                write_call = server_rw or not registry.tool_is_read_only(found.name, found.annotations)
                if write_call:
                    if not allow_write:
                        raise _Refused("write_not_allowed",
                                       f"tool {tool!r} is a write; pass --allow-write")
                    if grant is False:
                        raise _Refused("task_not_allowed", grant_message)
                result = await session.call_tool(tool, arguments or {})
    except _Refused as exc:
        return refuse(exc.code, exc.message)
    except _UnknownTool as exc:
        _emit({"ok": False, "error": {"code": "unknown_tool", "message": str(exc)}})
        audit(False, {"error": "unknown_tool"})
        return EXIT_ERROR
    except (asyncio.TimeoutError, TimeoutError):
        return timeout_error()
    except BaseExceptionGroup as exc:
        # anyio 的 TaskGroup 会把 body 异常包成 ExceptionGroup；超时常常只剩 CancelledError
        refused = _first(exc, _Refused)
        if refused is not None:
            return refuse(refused.code, refused.message)
        unknown = _first(exc, _UnknownTool)
        if unknown is not None:
            _emit({"ok": False, "error": {"code": "unknown_tool", "message": str(unknown)}})
            audit(False, {"error": "unknown_tool"})
            return EXIT_ERROR
        failed = _first(exc, hub._UpstreamFailed)
        if failed is not None:
            _emit({"ok": False, "error": {"code": "transport", "message": str(failed)}})
            audit(False, {"error": "transport"})
            return EXIT_ERROR
        # 到点即超时：取消后的清理路径会把 CancelledError 换成传输异常组，
        # 但“超过预算还没答案”这个事实不受异常类型影响。
        if _is_timeout(exc) or time.monotonic() - started >= timeout:
            return timeout_error()
        _emit({"ok": False, "error": {"code": "transport", "message": str(exc)}})
        audit(False, {"error": "transport"})
        return EXIT_ERROR
    except Exception as exc:
        if time.monotonic() - started >= timeout:
            return timeout_error()
        _emit({"ok": False, "error": {"code": "transport", "message": f"{type(exc).__name__}: {exc}"}})
        audit(False, {"error": type(exc).__name__})
        return EXIT_ERROR

    if write_call:
        core.mark_write(run_id, tool)
    payload = _serialize(result)
    ok = not payload["is_error"]
    _emit({"ok": ok, "result": payload} if ok else {"ok": False, "error": payload})
    audit(ok, {"error": "" if ok else "tool_error", "write": write_call})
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