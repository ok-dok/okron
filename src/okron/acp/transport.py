"""行分隔 JSON-RPC 2.0 over 子进程 stdio。

协议约束（来自 ACP 实现经验）：

- 每条消息一行 JSON；stdout 不允许混入日志，日志走 stderr；
- 单行上限 1 MiB，超限直接判协议错误，避免无界缓冲；
- 带 ``method`` 的消息先于 ``id`` 匹配处理，否则 server 发来的
  ``session/request_permission`` 可能和客户端 pending id 撞车；
- 进程退出时 reject 所有在途请求，不能让调用方永久等待。
"""

from __future__ import annotations

import json
import os
import signal
import subprocess
import threading
import time
from concurrent.futures import Future, TimeoutError as FutureTimeout
from dataclasses import dataclass
from typing import Any, Callable

from .errors import AcpError

MAX_LINE_BYTES = 1024 * 1024
STDERR_TAIL_BYTES = 4000

MessageHandler = Callable[[str, dict[str, Any], int | str | None], None]


@dataclass
class _Pending:
    future: Future[Any]
    method: str


class JsonRpcTransport:
    """在一个已启动的子进程上做 JSON-RPC 请求 / 通知 / 反向请求。"""

    def __init__(self, proc: subprocess.Popen[bytes], on_message: MessageHandler | None = None) -> None:
        self.proc = proc
        self._on_message = on_message
        self._lock = threading.Lock()
        self._write_lock = threading.Lock()
        self._pending: dict[int, _Pending] = {}
        self._next_id = 1
        self._closed = False
        self._stderr = b""

        self._reader = threading.Thread(target=self._read_loop, name="okron-acp-rpc", daemon=True)
        self._stderr_reader = threading.Thread(
            target=self._read_stderr, name="okron-acp-stderr", daemon=True
        )
        self._reader.start()
        self._stderr_reader.start()

    # ------------------------------------------------------------ 公共 API

    @property
    def stderr_tail(self) -> str:
        with self._lock:
            return self._stderr[-STDERR_TAIL_BYTES:].decode("utf-8", "replace")

    def set_message_handler(self, handler: MessageHandler | None) -> None:
        self._on_message = handler

    def request_async(self, method: str, params: dict[str, Any]) -> Future[Any]:
        """发送请求并立即返回 Future；响应由读线程填充。"""
        future: Future[Any] = Future()
        if self._closed:
            future.set_exception(AcpError("transport closed", "closed"))
            return future

        with self._lock:
            if self._closed:
                future.set_exception(AcpError("transport closed", "closed"))
                return future
            request_id = self._next_id
            self._next_id += 1
            self._pending[request_id] = _Pending(future, method)

        payload = {
            "jsonrpc": "2.0",
            "id": request_id,
            "method": method,
            "params": params,
        }
        try:
            self._write(payload)
        except Exception as exc:
            with self._lock:
                self._pending.pop(request_id, None)
            future.set_exception(AcpError(f"failed to write {method}: {exc}", "write_failed"))
        return future

    def request(self, method: str, params: dict[str, Any], timeout_s: float | None = None) -> Any:
        future = self.request_async(method, params)
        try:
            return future.result(timeout_s)
        except FutureTimeout as exc:
            raise AcpError(f"ACP request {method} timed out", "timeout") from exc
        except AcpError:
            raise
        except Exception as exc:
            raise AcpError(f"ACP request {method} failed: {exc}", "request_failed") from exc

    def notify(self, method: str, params: dict[str, Any]) -> None:
        self._write({"jsonrpc": "2.0", "method": method, "params": params})

    def respond(self, request_id: int | str, result: Any) -> None:
        self._write({"jsonrpc": "2.0", "id": request_id, "result": result})

    def respond_error(self, request_id: int | str, code: int, message: str) -> None:
        self._write({
            "jsonrpc": "2.0", "id": request_id,
            "error": {"code": code, "message": message},
        })

    def close(self) -> None:
        """停止接收并 reject 在途请求；子进程由调用方回收。"""
        with self._lock:
            if self._closed:
                return
            self._closed = True
            pending = list(self._pending.values())
            self._pending.clear()
        for item in pending:
            item.future.set_exception(AcpError("transport closed", "closed"))

    # ------------------------------------------------------------ 写与读

    def _write(self, message: dict[str, Any]) -> None:
        data = (json.dumps(message, ensure_ascii=False, separators=(",", ":")) + "\n").encode("utf-8")
        with self._write_lock:
            if self._closed:
                raise AcpError("transport closed", "closed")
            stdin = self.proc.stdin
            if stdin is None:
                raise AcpError("ACP stdin is closed", "write_failed")
            try:
                stdin.write(data)
                stdin.flush()
            except (BrokenPipeError, OSError, ValueError) as exc:
                raise AcpError(f"ACP process stdin is closed: {exc}", "write_failed") from exc

    def _read_loop(self) -> None:
        stdout = self.proc.stdout
        if stdout is None:
            self._fail_pending(AcpError("ACP stdout is unavailable", "process_exit"))
            return
        try:
            while True:
                raw = stdout.readline(MAX_LINE_BYTES + 1)
                if not raw:
                    break
                if len(raw) > MAX_LINE_BYTES:
                    self._fail_pending(AcpError("ACP message exceeds 1 MiB", "line_too_large"))
                    break
                line = raw.decode("utf-8", "replace").strip()
                if not line:
                    continue
                try:
                    message = json.loads(line)
                except json.JSONDecodeError:
                    # stdout 上出现非 JSON 行时忽略，不把整条会话判死；
                    # Provider 的协议错误会由请求超时/进程退出暴露。
                    continue
                if isinstance(message, dict):
                    self._handle_message(message)
        finally:
            self._fail_pending(AcpError("ACP process exited", "process_exit"))

    def _handle_message(self, message: dict[str, Any]) -> None:
        method = message.get("method")
        if isinstance(method, str):
            params = message.get("params")
            if not isinstance(params, dict):
                params = {}
            request_id = message.get("id")
            if request_id is not None and not isinstance(request_id, (int, str)):
                request_id = None
            handler = self._on_message
            if handler is None:
                if request_id is not None:
                    self.respond_error(request_id, -32601, f"unsupported request: {method}")
                return
            try:
                handler(method, params, request_id)
            except Exception:
                if request_id is not None:
                    try:
                        self.respond_error(request_id, -32603, "client handler failed")
                    except AcpError:
                        pass
            return

        if "id" not in message:
            return
        request_id = message.get("id")
        if type(request_id) is not int:
            return
        with self._lock:
            pending = self._pending.pop(request_id, None)
        if pending is None:
            return
        error = message.get("error")
        if isinstance(error, dict):
            code = error.get("code")
            text = error.get("message") or "ACP error"
            pending.future.set_exception(
                AcpError(f"ACP {pending.method} failed: {text} (code={code})", "protocol_error")
            )
        elif "result" in message:
            pending.future.set_result(message.get("result"))
        else:
            pending.future.set_exception(
                AcpError(f"ACP {pending.method} returned neither result nor error", "protocol_error")
            )

    def _fail_pending(self, error: AcpError) -> None:
        with self._lock:
            pending = list(self._pending.values())
            self._pending.clear()
        for item in pending:
            if not item.future.done():
                item.future.set_exception(error)

    def _read_stderr(self) -> None:
        stderr = self.proc.stderr
        if stderr is None:
            return
        try:
            while True:
                chunk = stderr.read(4096)
                if not chunk:
                    break
                with self._lock:
                    self._stderr = (self._stderr + chunk)[-STDERR_TAIL_BYTES:]
        except (OSError, ValueError):
            return


def start_process(argv: list[str], cwd: str | None = None,
                  env: dict[str, str] | None = None) -> subprocess.Popen[bytes]:
    """启动 ACP Provider 子进程；进程组用于超时/关闭时整棵回收。"""
    try:
        return subprocess.Popen(
            argv,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            cwd=cwd or None,
            env=env,
            start_new_session=True,
        )
    except OSError as exc:
        raise AcpError(f"failed to start ACP provider: {exc}", "spawn_failed") from exc


def _signal_group(group_id: int, sig: int) -> bool:
    try:
        os.killpg(group_id, sig)
    except ProcessLookupError:
        return False
    return True


def _wait_for_group(proc: subprocess.Popen[bytes], grace_s: float) -> bool:
    deadline = time.monotonic() + grace_s
    while True:
        proc.poll()  # 回收已退出的组长，再检查是否还有存活成员。
        if not _signal_group(proc.pid, 0):
            return True
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False
        time.sleep(min(0.05, remaining))


def stop_process(proc: subprocess.Popen[bytes], grace_s: float = 2.0) -> None:
    """关闭 stdin → 等 grace → SIGTERM 进程组 → 再等 → SIGKILL。"""
    stdin = proc.stdin
    if stdin is not None:
        try:
            stdin.close()
        except (OSError, ValueError):
            pass
    # start_new_session 让初始 PID 同时成为 PGID，组长退出后仍可用它回收子进程。
    if not _wait_for_group(proc, grace_s):
        _signal_group(proc.pid, signal.SIGTERM)
        if not _wait_for_group(proc, grace_s):
            _signal_group(proc.pid, signal.SIGKILL)
    try:
        proc.wait(timeout=grace_s)
    except subprocess.TimeoutExpired:
        pass
