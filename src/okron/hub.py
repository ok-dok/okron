"""okron.hub — 用一个 stdio MCP 条目聚合所有上游 server。

对 Agent 是一个 server，对每个上游是 client。工具名以 ``server__tool``
命名空间化；`profile=gate` 只暴露只读 server 的工具。单个上游起不来时，
其余上游照常可用。

只有这里 import MCP SDK；其余模块只调用 :func:`serve` 与 :func:`load_upstreams`。
"""

from __future__ import annotations

import asyncio
import os
from contextlib import AsyncExitStack, asynccontextmanager
from dataclasses import dataclass, field

import mcp.types as types
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.server.lowlevel import Server
from mcp.server.stdio import stdio_server

from . import core
from . import mcp as registry

CONNECT_TIMEOUT_S = core.env_float("OKRON_HUB_CONNECT_TIMEOUT", 10.0)
CALL_TIMEOUT_S = core.env_float("OKRON_HUB_CALL_TIMEOUT", 120.0)
CLOSE_TIMEOUT_S = core.env_float("OKRON_HUB_CLOSE_TIMEOUT", 2.0)
MAX_PARALLEL_CONNECTS = core.env_int("OKRON_HUB_PARALLEL", 8)


class _UpstreamFailed(Exception):
    def __init__(self, name: str, exc):
        detail = exc if isinstance(exc, str) else f"{type(exc).__name__}: {exc}"
        super().__init__(detail)
        self.name = name
        self.original = exc


@dataclass
class Upstream:
    name: str
    session: ClientSession
    tools: list[types.Tool] = field(default_factory=list)
    read_only: bool = True


def _scalar_map(server: str, section: str, data: dict) -> dict[str, str]:
    out: dict[str, str] = {}
    for key, value in data.items():
        if isinstance(value, (dict, list)):
            core.append_log({"kind": "hub", "action": "secret_skipped", "server": server,
                             "section": section, "key": str(key),
                             "error": f"non-scalar {type(value).__name__}"})
            continue
        out[str(key)] = str(value)
    return out


def _warn_permissions(path, server: str) -> None:
    try:
        mode = path.stat().st_mode & 0o777
    except OSError:
        return
    if mode & 0o077:
        core.append_log({"kind": "alert", "code": "secrets_permissions", "server": server,
                         "message": f"{path} is {oct(mode)}, should be 0o600"})


def _section(name: str, label: str, value) -> dict:
    """secrets 的 `env` / `headers` 必须是对象；写错形状只跳过并告警，不让整个连接炸掉。"""
    if value is None:
        return {}
    if not isinstance(value, dict):
        core.append_log({"kind": "alert", "code": "secrets_bad_shape", "server": name,
                         "error": f"{label} is {type(value).__name__}"})
        return {}
    return value


def _merge_secrets(spec: dict) -> dict:
    """secrets/<name>.json → 连接参数。

    推荐结构 ``{"env": {...}, "headers": {...}}``，两种 transport 都读得懂；
    扁平结构按 transport 解释（stdio→env，http→headers），兼容早期写法。
    嵌套值一律跳过，不把 ``str(dict)`` 塞进环境变量或请求头。
    """
    name = spec["name"]
    path = core.home() / "secrets" / f"{name}.json"
    env = dict(spec.get("env") or {})
    headers = dict(spec.get("headers") or {})
    if not path.exists():
        return {"env": env, "headers": headers}

    _warn_permissions(path, name)
    data = core.read_json(path, None)
    if data is None:
        core.append_log({"kind": "alert", "code": "secrets_unreadable", "server": name})
        return {"env": env, "headers": headers}
    if not isinstance(data, dict):
        core.append_log({"kind": "alert", "code": "secrets_bad_shape", "server": name,
                         "error": type(data).__name__})
        return {"env": env, "headers": headers}

    if "env" in data or "headers" in data:
        extra = sorted(set(data) - {"env", "headers"})
        if extra:
            core.append_log({"kind": "hub", "action": "secret_ignored_keys",
                             "server": name, "keys": extra})
        env.update(_scalar_map(name, "env", _section(name, "env", data.get("env"))))
        headers.update(_scalar_map(name, "headers", _section(name, "headers", data.get("headers"))))
    elif spec.get("transport") == "stdio":
        env.update(_scalar_map(name, "env", data))
    else:
        headers.update(_scalar_map(name, "headers", data))
    return {"env": env, "headers": headers}


@asynccontextmanager
async def connect(spec: dict):
    """打开一个上游会话；退出时按相反顺序关闭。"""
    transport = spec.get("transport")
    if transport not in ("stdio", "http"):
        # 历史定义里可能存着已删除的 sse：明确拒绝并给出迁移提示，
        # 不能默默按 http 处理（那会变成"连不上"的网络问题假象）。
        core.append_log({"kind": "alert", "code": "mcp_transport_removed",
                         "server": spec.get("name"), "transport": str(transport)})
        raise _UpstreamFailed(str(spec.get("name") or "?"),
                              f"transport {transport!r} was removed (HTTP+SSE deprecated 2025-03-26); "
                              "re-add this server with --transport http")
    merged = _merge_secrets(spec)
    if transport == "stdio":
        env = dict(os.environ)
        env.update(merged["env"])
        params = StdioServerParameters(command=spec["command"], args=spec.get("args") or [], env=env)
        transport_cm = stdio_client(params)
    else:
        try:
            from mcp.client.streamable_http import streamablehttp_client
        except ImportError as exc:
            raise _UpstreamFailed(
                str(spec.get("name") or "?"),
                "http upstream needs mcp>=1.10 (streamable_http); pip install -U 'mcp>=1.10'",
            ) from exc
        transport_cm = streamablehttp_client(spec["url"], headers=merged["headers"] or None)

    async with AsyncExitStack() as stack:
        streams = await stack.enter_async_context(transport_cm)
        read, write = streams[0], streams[1]
        session = await stack.enter_async_context(ClientSession(read, write))
        await session.initialize()
        yield session


async def _close_quietly(stack: AsyncExitStack, name: str) -> None:
    """关不掉的子进程不值得卡住启动路径。"""
    try:
        async with asyncio.timeout(CLOSE_TIMEOUT_S):
            await stack.aclose()
    except (asyncio.TimeoutError, TimeoutError):
        core.append_log({"kind": "hub", "action": "upstream_close_timeout", "server": name})
    except Exception:
        pass


async def _connect_one(spec: dict, slots: asyncio.Semaphore) -> tuple[Upstream, AsyncExitStack]:
    async with slots:
        stack = AsyncExitStack()
        await stack.__aenter__()
        try:
            async with asyncio.timeout(CONNECT_TIMEOUT_S):
                session = await stack.enter_async_context(connect(spec))
                listed = await session.list_tools()
        except Exception as exc:
            await _close_quietly(stack, spec["name"])
            raise _UpstreamFailed(spec["name"], exc) from exc
    return (Upstream(name=spec["name"], session=session, tools=list(listed.tools),
                     read_only=bool(spec.get("read_only", True))), stack)


async def load_upstreams(profile: str = "agent") -> tuple[list[Upstream], list[AsyncExitStack], list[dict]]:
    """并发连接所有已启用上游；返回 (成功的上游, 需要关闭的栈, 失败清单)。

    并发是硬要求：一个卡死的上游不该拖慢其他上游的握手，N 个坏上游更不该把
    Agent 侧的 MCP 握手拖到超时。
    """
    specs = [s for s in registry.load_all(only_enabled=True)
             if profile != "gate" or s.get("read_only", True)]
    slots = asyncio.Semaphore(max(1, MAX_PARALLEL_CONNECTS))
    results = await asyncio.gather(*(_connect_one(spec, slots) for spec in specs),
                                   return_exceptions=True)

    upstreams: list[Upstream] = []
    stacks: list[AsyncExitStack] = []
    failures: list[dict] = []
    for spec, result in zip(specs, results):
        if isinstance(result, BaseException):
            name = result.name if isinstance(result, _UpstreamFailed) else spec["name"]
            detail = str(result)
            failures.append({"server": name, "error": detail})
            core.append_log({"kind": "hub", "action": "upstream_failed",
                             "server": name, "error": detail[:200]})
            continue
        upstream, stack = result
        upstreams.append(upstream)
        stacks.append(stack)
    return upstreams, stacks, failures


def build_server(upstreams: list[Upstream], profile: str = "agent") -> Server:
    server = Server("okron-hub")
    index: dict[str, tuple[Upstream, str]] = {}
    blocked: dict[str, str] = {}
    tools: list[types.Tool] = []

    for up in upstreams:
        write_tools_on_readonly = []
        for tool in up.tools:
            qualified = f"{up.name}__{tool.name}"
            if qualified in index:
                core.append_log({"kind": "alert", "code": "hub_duplicate_tool",
                                 "server": up.name, "tool": qualified})
                continue
            is_read_only = registry.tool_is_read_only(tool.name, tool.annotations)
            if not is_read_only:
                if up.read_only:
                    write_tools_on_readonly.append(tool.name)
                if profile == "gate":
                    blocked[qualified] = f"write tool {tool.name!r} is not exposed to gate sessions"
                    continue
            index[qualified] = (up, tool.name)
            tools.append(types.Tool(
                name=qualified,
                description=(f"[{up.name}] {tool.description}".strip() if tool.description else f"[{up.name}]"),
                inputSchema=tool.inputSchema,
                annotations=tool.annotations,
            ))
        if write_tools_on_readonly:
            # 声明 read_only 的 server 实际暴露写工具：不按声明放行，明确告警，
            # 否则用户以为"这个 server 只读"，任务却能改数据。
            core.append_log({"kind": "alert", "code": "read_only_server_has_write_tools",
                             "server": up.name, "tools": write_tools_on_readonly[:10]})

    @server.list_tools()
    async def _list_tools() -> list[types.Tool]:
        return tools

    @server.call_tool()
    async def _call_tool(name: str, arguments: dict | None) -> types.CallToolResult:
        if name in blocked:
            return types.CallToolResult(
                content=[types.TextContent(type="text", text=f"refused: {blocked[name]}")],
                isError=True)
        entry = index.get(name)
        if entry is None:
            raise ValueError(f"unknown tool {name!r} (available: {', '.join(sorted(index)[:5])}...)")
        up, real = entry
        try:
            return await asyncio.wait_for(up.session.call_tool(real, arguments or {}),
                                          timeout=CALL_TIMEOUT_S)
        except asyncio.TimeoutError:
            return types.CallToolResult(
                content=[types.TextContent(type="text", text=f"upstream {up.name} timed out")],
                isError=True)

    return server


async def serve(profile: str = "agent") -> None:
    upstreams, stacks, failures = await load_upstreams(profile)
    server = build_server(upstreams, profile)
    core.append_log({"kind": "hub", "action": "serve_start", "profile": profile,
                     "upstreams": [u.name for u in upstreams],
                     "tools": sum(len(u.tools) for u in upstreams),
                     "failed": [f["server"] for f in failures]})
    try:
        async with stdio_server() as (read, write):
            await server.run(read, write, server.create_initialization_options())
    finally:
        for stack in reversed(stacks):
            await stack.aclose()