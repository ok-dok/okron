"""ACP 会话与权限策略。

这一层把协议细节收敛为 ``AcpProvider`` / ``AcpSession`` / ``Turn``：

    provider = AcpProvider(agent, cwd=...).start()
    session = provider.open_session()
    turn = session.prompt("...")
    stop_reason = turn.wait(timeout_s=...)
    turn.cancel()          # session/cancel；之后同一 session 可再次 prompt
    provider.stop()

权限策略是**客户端策略边界**，不是沙箱。默认 ``read`` 只批准只读工具；
``auto`` 自动批准读类与白名单命中的工具/命令；``write`` 可配置白名单收窄
写操作；``bypass`` 放行全部 allow 选项。
"""

from __future__ import annotations

import threading
from concurrent.futures import Future
from typing import Any

from .client import AcpClient
from .errors import AcpError
from ..permissions import (
    PERMISSION_POLICIES as PERMISSION_POLICIES,
    READ_KINDS as READ_KINDS,
    WRITE_KINDS as WRITE_KINDS,
    decide_permission,
    extract_tool_facts,
    normalize_allow,
    normalize_policy,
    policy_allows as policy_allows,
    validate_allow_for_policy,
)


class Turn:
    """一次 ``session/prompt`` 调用。

    ``session/update`` 通知按 ``sessionId`` 路由到对应 Turn；结果由 Future 收尾。
    文本缓存供 run record 使用，不在这里做日志输出。
    """

    def __init__(self, session: "AcpSession", future: Future[Any] | None = None) -> None:
        self.session = session
        self._lock = threading.Lock()
        self._done = threading.Event()
        self._message: list[str] = []
        self._thought: list[str] = []
        self._tools: dict[str, dict[str, Any]] = {}
        self._tool_order: list[str] = []
        self._plans: list[Any] = []
        self._permissions: list[dict[str, Any]] = []
        self.stop_reason: str | None = None
        self.error: BaseException | None = None
        self.cancel_requested = False
        if future is not None:
            future.add_done_callback(self._finish)

    @property
    def completed(self) -> bool:
        return self._done.is_set()

    @property
    def events(self) -> list[dict[str, Any]]:
        with self._lock:
            return list(self._tools.values())

    @property
    def permissions(self) -> list[dict[str, Any]]:
        with self._lock:
            return list(self._permissions)

    def wait(self, timeout_s: float | None = None) -> str:
        if not self._done.wait(timeout_s):
            raise AcpError("ACP prompt timed out", "timeout")
        if self.error is not None:
            if isinstance(self.error, AcpError):
                raise self.error
            raise AcpError(str(self.error), "turn_failed")
        if not self.stop_reason:
            raise AcpError("ACP prompt returned no stopReason", "protocol_error")
        return self.stop_reason

    def wait_done(self, timeout_s: float) -> bool:
        return self._done.wait(timeout_s)

    def cancel(self) -> None:
        if self.completed:
            return
        self.cancel_requested = True
        self.session.cancel()

    def output(self, max_chars: int = 8000) -> str:
        text = self.full_output()
        return text[-max_chars:]

    def full_output(self) -> str:
        with self._lock:
            text = "".join(self._message).strip()
            if not text:
                text = "".join(self._thought).strip()
            lines: list[str] = []
            for tool_id in self._tool_order:
                tool = self._tools.get(tool_id) or {}
                title = tool.get("title") or tool.get("kind") or "tool"
                status = tool.get("status") or ""
                kind = tool.get("kind") or ""
                suffix = "/".join(part for part in (kind, status) if part)
                lines.append(f"[tool] {title}" + (f" ({suffix})" if suffix else ""))
            for item in self._permissions:
                decision = "allowed" if item.get("allowed") else "denied"
                rule = item.get("rule")
                suffix = f" via {rule}" if rule else ""
                lines.append(f"[permission] {item.get('kind') or 'unknown'} {decision}{suffix}")
            if lines:
                text = (text + "\n" + "\n".join(lines)).strip()
            return text

    # ------------------------------------------------------------ 通知处理

    def on_update(self, update: dict[str, Any]) -> None:
        kind = update.get("sessionUpdate")
        if kind == "agent_message_chunk":
            text = _content_text(update.get("content"))
            if text:
                with self._lock:
                    self._message.append(text)
        elif kind == "agent_thought_chunk":
            text = _content_text(update.get("content"))
            if text:
                with self._lock:
                    self._thought.append(text)
        elif kind == "tool_call":
            self._record_tool(update)
        elif kind == "tool_call_update":
            self._update_tool(update)
        elif kind == "plan":
            with self._lock:
                self._plans.append(update.get("entries") or update.get("plan") or [])

    def record_permission(self, *, kind: str | None, title: str | None, allowed: bool,
                          rule: str | None = None) -> None:
        with self._lock:
            self._permissions.append({
                "kind": str(kind or ""), "title": str(title or ""),
                "allowed": bool(allowed), "rule": rule or "",
            })

    def _record_tool(self, update: dict[str, Any]) -> None:
        tool_id = str(update.get("toolCallId") or update.get("id") or "")
        if not tool_id:
            tool_id = f"tool-{len(self._tool_order) + 1}"
        item = {
            "id": tool_id,
            "title": update.get("title"),
            "kind": update.get("kind"),
            "status": update.get("status"),
        }
        with self._lock:
            if tool_id not in self._tools:
                self._tool_order.append(tool_id)
            self._tools[tool_id] = item

    def _update_tool(self, update: dict[str, Any]) -> None:
        tool_id = str(update.get("toolCallId") or update.get("id") or "")
        if not tool_id:
            return
        with self._lock:
            item = self._tools.get(tool_id)
            if item is None:
                item = {"id": tool_id}
                self._tool_order.append(tool_id)
                self._tools[tool_id] = item
            for key in ("title", "kind", "status"):
                if key in update and update[key] is not None:
                    item[key] = update[key]

    def _finish(self, future: Future[Any]) -> None:
        try:
            result = future.result()
            reason = result.get("stopReason") if isinstance(result, dict) else None
            if isinstance(reason, str) and reason:
                self.stop_reason = reason
        except BaseException as exc:  # Future 的异常在 wait 中重放
            self.error = exc
        finally:
            self._done.set()


class AcpSession:
    """一个 ACP session；同一时刻只允许一个 turn。"""

    def __init__(self, provider: "AcpProvider", session_id: str) -> None:
        self.provider = provider
        self.session_id = session_id
        self._turn: Turn | None = None

    def prompt(self, text: str) -> Turn:
        current = self._turn
        if current is not None and not current.completed:
            raise AcpError("ACP session already has an active prompt", "busy")
        client = self.provider.client
        if client is None:
            raise AcpError("ACP provider is not started", "not_started")
        # 在写入管道之前安装路由，避免快速 Provider 的首条通知落到上个 turn。
        turn = Turn(self)
        self._turn = turn
        self.provider.register_turn(turn)
        client.prompt_async(self.session_id, text).add_done_callback(turn._finish)
        return turn

    def cancel(self) -> None:
        turn = self._turn
        if turn is not None:
            turn.cancel_requested = True
        client = self.provider.client
        if client is not None:
            client.cancel(self.session_id)

    def close(self) -> None:
        self.provider.close_session(self)


class AcpProvider:
    """一个 ACP Provider 进程；可承载多个 session。"""

    def __init__(self, agent: dict[str, Any], cwd: str | None = None,
                 env: dict[str, str] | None = None) -> None:
        self.agent = agent
        self.cwd = cwd
        self.env = env
        try:
            self.permission_policy = normalize_policy(agent.get("permission_policy"))
            self.permission_allow = normalize_allow(agent.get("permission_allow"))
            validate_allow_for_policy(self.permission_policy, self.permission_allow)
        except ValueError as exc:
            raise AcpError(str(exc), "bad_agent") from exc
        self.client: AcpClient | None = None
        self._sessions: dict[str, AcpSession] = {}
        self._turns: dict[str, Turn] = {}

    def start(self) -> "AcpProvider":
        command = str(self.agent.get("command") or "").strip()
        if not command:
            raise AcpError("ACP agent has no command", "bad_agent")
        argv = [command] + [str(arg) for arg in (self.agent.get("args") or [])]
        client = AcpClient(argv, cwd=self.cwd, env=self.env)
        client.set_message_handler(self._handle_message)
        client.start()
        self.client = client
        try:
            client.initialize()
        except BaseException:
            client.close()
            self.client = None
            raise
        return self

    def open_session(self, cwd: str | None = None,
                     mcp_servers: list[dict[str, Any]] | None = None,
                     *, load_id: str | None = None) -> AcpSession:
        if self.client is None:
            raise AcpError("ACP provider is not started", "not_started")
        directory = cwd or self.cwd or ""
        if load_id:
            if not self.client.can_load:
                raise AcpError("Provider does not support session/load", "unsupported")
            self.client.load_session(load_id, directory, mcp_servers)
            session_id = load_id
        else:
            session_id = self.client.new_session(directory, mcp_servers)
        mode = self.agent.get("permission_mode")
        if isinstance(mode, str) and mode:
            try:
                self.client.set_mode(session_id, mode)
            except AcpError:
                # Provider 不支持该模式时继续用默认模式；权限仍由
                # permission_policy 在客户端兜底，不能因为 set_mode 失败就绕过策略。
                pass
        session = AcpSession(self, session_id)
        self._sessions[session_id] = session
        return session

    def close_session(self, session: AcpSession) -> None:
        if self.client is not None:
            self.client.close_session(session.session_id)
        self._sessions.pop(session.session_id, None)
        self._turns.pop(session.session_id, None)

    def register_turn(self, turn: Turn) -> None:
        self._turns[turn.session.session_id] = turn

    def stop(self) -> None:
        self._sessions.clear()
        self._turns.clear()
        if self.client is not None:
            self.client.close()
            self.client = None

    # ------------------------------------------------------------ 通知 / 权限

    def _handle_message(self, method: str, params: dict[str, Any],
                        request_id: int | str | None) -> None:
        if method == "session/update":
            session_id = params.get("sessionId")
            update = params.get("update")
            if isinstance(session_id, str) and isinstance(update, dict):
                turn = self._turns.get(session_id)
                if turn is not None and not turn.completed:
                    turn.on_update(update)
            return
        if method == "session/request_permission":
            self._handle_permission(params, request_id)
            return
        if request_id is not None and self.client is not None:
            self.client.respond_error(request_id, -32601, f"unsupported request: {method}")

    def _handle_permission(self, params: dict[str, Any],
                           request_id: int | str | None) -> None:
        client = self.client
        if client is None:
            return
        if request_id is None:
            # 权限请求必须是带 id 的 JSON-RPC request；没有 id 无法应答。
            return
        session_id = params.get("sessionId")
        turn = self._turns.get(session_id) if isinstance(session_id, str) else None
        if turn is None or turn.completed or turn.cancel_requested:
            client.deny_permission(request_id)
            return

        tool = params.get("toolCall")
        if not isinstance(tool, dict):
            tool = {}
        kind, title, tool_name, command = extract_tool_facts(tool)
        allowed, rule = decide_permission(
            self.permission_policy, kind, title,
            allow=self.permission_allow, command=command, tool=tool_name,
        )
        options = params.get("options")
        option_id = choose_allow_option(options) if allowed else None
        if option_id is None:
            reject = next((item.get("optionId") for item in options or []
                           if isinstance(item, dict) and item.get("kind") == "reject_once"), None)
            if reject:
                client.respond_permission(request_id, str(reject))
            else:
                client.deny_permission(request_id)
            turn.record_permission(kind=kind, title=title, allowed=False, rule=rule)
        else:
            client.respond_permission(request_id, option_id)
            turn.record_permission(kind=kind, title=title, allowed=True, rule=rule)


def choose_allow_option(options: Any) -> str | None:
    if not isinstance(options, list):
        return None
    allows = [item for item in options if isinstance(item, dict)
              and str(item.get("kind") or "").startswith("allow")]
    if not allows:
        return None
    # 优先 allow_once，避免客户端替用户做长期授权。
    allows.sort(key=lambda item: 0 if item.get("kind") == "allow_once" else 1)
    option_id = allows[0].get("optionId")
    return str(option_id) if option_id else None


def _content_text(content: Any) -> str:
    if isinstance(content, str):
        return content
    if isinstance(content, dict):
        if content.get("type") == "text":
            text = content.get("text")
            return str(text) if text is not None else ""
        text = content.get("text")
        return str(text) if text is not None else ""
    return ""
