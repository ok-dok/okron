"""okdokit.hub — 用一个 stdio MCP 条目聚合所有上游 server。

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

CONNECT_TIMEOUT_S = core.env_float("OKDO_HUB_CONNECT_TIMEOUT", 10.0)
CALL_TIMEOUT_S = core.env_float("OKDO_HUB_CALL_TIMEOUT", 120.0)
CLOSE_TIMEOUT_S = core.env_float("OKDO_HUB_CLOSE_TIMEOUT", 2.0)
MAX_PARALLEL_CONNECTS = core.env_int("OKDO_HUB_PARALLEL", 8)


class _UpstreamFailed(Exception):
    def __init__(self, name: str, exc: BaseException):
        super().__init__(f"{type(exc).__name__}: {exc}")
        self.name = name
        self.original = exc


@dataclass
class Upstream:
    name: str
    session: ClientSession
    tools: list[types.Tool] = field(default_factory=list)
    read_only: bool = True


def _merge_secrets(spec: dict) -> dict:
    """把 secrets/<name>.json 合并进 env（stdio）或 headers（http）。"""
    data = core.read_json(core.home() / "secrets" / f"{spec['name']}.json", {}) or {}
    if not isinstance(data, dict):
        return {"env": spec.get("env") or {}, "headers": spec.get("headers") or {}}
    if spec["transport"] == "stdio":
        env = dict(spec.get("env") or {})
        env.update({str(k): str(v) for k, v in data.items() if k not in ("headers",)})
        return {"env": env, "headers": {}}
    headers = dict(spec.get("headers") or {})
    headers.update({str(k): str(v) for k, v in (data.get("headers") or data).items()})
    return {"env": {}, "headers": headers}


@asynccontextmanager
async def connect(spec: dict):
    """打开一个上游会话；退出时按相反顺序关闭。"""
    merged = _merge_secrets(spec)
    if spec["transport"] == "stdio":
        env = dict(os.environ)
        env.update(merged["env"])
        params = StdioServerParameters(command=spec["command"], args=spec.get("args") or [], env=env)
        transport_cm = stdio_client(params)
    else:
        from mcp.client.streamable_http import streamablehttp_client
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
    server = Server("okdokit-hub")
    index: dict[str, tuple[Upstream, str]] = {}
    blocked: dict[str, str] = {}
    tools: list[types.Tool] = []

    for up in upstreams:
        for tool in up.tools:
            qualified = f"{up.name}__{tool.name}"
            if qualified in index:
                continue
            if not registry.tool_is_read_only(tool.name, tool.annotations):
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