"""ACP 客户端：一个 Provider 子进程上的 initialize / session / prompt。"""

from __future__ import annotations

import os
import subprocess
from concurrent.futures import Future
from typing import Any, Callable

from .errors import AcpError
from .transport import JsonRpcTransport, start_process, stop_process

MessageHandler = Callable[[str, dict[str, Any], int | str | None], None]
# 冷启动时 Provider 可能需要启动网关和 MCP 进程。提示词另计执行超时。
STARTUP_TIMEOUT_S = 60.0


class AcpClient:
    """一个 ACP Provider 进程的客户端。

    一个进程可以承载多个 session；客户端只负责协议，不负责权限策略
    （权限策略在 ``okron.acp.runtime`` 中）。
    """

    def __init__(self, argv: list[str], cwd: str | None = None,
                 env: dict[str, str] | None = None) -> None:
        self.argv = list(argv)
        self.cwd = cwd
        self.env = env
        self.proc: subprocess.Popen[bytes] | None = None
        self.transport: JsonRpcTransport | None = None
        self._handler: MessageHandler | None = None
        self._closed = False
        self.stderr_tail = ""
        self.can_load = False

    # ------------------------------------------------------------ 生命周期

    def start(self) -> "AcpClient":
        if self.proc is not None:
            raise AcpError("ACP client already started", "already_started")
        if not self.argv:
            raise AcpError("ACP command is empty", "bad_agent")
        env = self.env if self.env is not None else os.environ.copy()
        self.proc = start_process(self.argv, cwd=self.cwd, env=env)
        self.transport = JsonRpcTransport(self.proc, self._dispatch)
        return self

    def initialize(self, timeout_s: float = STARTUP_TIMEOUT_S) -> dict[str, Any]:
        result = self._rpc().request(
            "initialize",
            {
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": False, "writeTextFile": False},
                    "terminal": False,
                },
            },
            timeout_s=timeout_s,
        )
        if not isinstance(result, dict):
            raise AcpError("initialize returned a non-object result", "protocol_error")
        capabilities = result.get("agentCapabilities")
        self.can_load = isinstance(capabilities, dict) and capabilities.get("loadSession") is True
        return result

    def load_session(self, session_id: str, cwd: str, mcp_servers: list[dict[str, Any]] | None) -> None:
        result = self._rpc().request(
            "session/load", {"sessionId": session_id, "cwd": cwd, "mcpServers": mcp_servers or []},
            timeout_s=STARTUP_TIMEOUT_S,
        )
        if not isinstance(result, dict):
            raise AcpError("invalid session/load response", "protocol_error")

    def new_session(self, cwd: str, mcp_servers: list[dict[str, Any]] | None = None,
                    timeout_s: float = STARTUP_TIMEOUT_S) -> str:
        result = self._rpc().request(
            "session/new",
            {"cwd": cwd, "mcpServers": list(mcp_servers or [])},
            timeout_s=timeout_s,
        )
        if not isinstance(result, dict):
            raise AcpError("session/new returned a non-object result", "protocol_error")
        session_id = result.get("sessionId")
        if not isinstance(session_id, str) or not session_id:
            raise AcpError("session/new returned no sessionId", "protocol_error")
        return session_id

    def set_mode(self, session_id: str, mode_id: str, timeout_s: float = 10.0) -> None:
        self._rpc().request(
            "session/set_mode",
            {"sessionId": session_id, "modeId": mode_id},
            timeout_s=timeout_s,
        )

    def close_session(self, session_id: str, timeout_s: float = 2.0) -> None:
        """礼貌关闭 session；Provider 不支持时由调用方回收进程兜底。"""
        try:
            self._rpc().request("session/close", {"sessionId": session_id}, timeout_s=timeout_s)
        except AcpError:
            return

    def prompt_async(self, session_id: str, text: str) -> Future[Any]:
        return self._rpc().request_async(
            "session/prompt",
            {"sessionId": session_id, "prompt": [{"type": "text", "text": text}]},
        )

    def cancel(self, session_id: str) -> None:
        if self._closed:
            return
        try:
            self._rpc().notify("session/cancel", {"sessionId": session_id})
        except AcpError:
            # Provider 已经退出时取消没有意义；由在途 prompt 的失败来收尾。
            return

    def respond_permission(self, request_id: int | str, option_id: str) -> None:
        self._rpc().respond(request_id, {
            "outcome": {"outcome": "selected", "optionId": option_id},
        })

    def deny_permission(self, request_id: int | str) -> None:
        self._rpc().respond(request_id, {"outcome": {"outcome": "cancelled"}})

    def respond_error(self, request_id: int | str, code: int, message: str) -> None:
        self._rpc().respond_error(request_id, code, message)

    def set_message_handler(self, handler: MessageHandler | None) -> None:
        self._handler = handler
        if self.transport is not None:
            self.transport.set_message_handler(self._dispatch)

    def close(self) -> None:
        if self._closed:
            return
        self._closed = True
        transport = self.transport
        if transport is not None:
            self.stderr_tail = transport.stderr_tail
            transport.close()
        if self.proc is not None:
            stop_process(self.proc)
            self.proc = None
        if transport is not None:
            # stop_process 之后 stderr 读线程可能刚收完最后一段输出。
            self.stderr_tail = transport.stderr_tail

    # ------------------------------------------------------------ 内部

    def _dispatch(self, method: str, params: dict[str, Any], request_id: int | str | None) -> None:
        handler = self._handler
        if handler is None:
            if request_id is not None:
                self.respond_error(request_id, -32601, f"unsupported request: {method}")
            return
        handler(method, params, request_id)

    def _rpc(self) -> JsonRpcTransport:
        if self.transport is None:
            raise AcpError("ACP client is not started", "not_started")
        if self._closed:
            raise AcpError("ACP client is closed", "closed")
        return self.transport
