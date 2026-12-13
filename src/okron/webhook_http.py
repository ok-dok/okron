"""接收经过 HMAC 校验的 webhook，并将事件交给本地队列。"""

from __future__ import annotations

import hmac
import json
import re
import sqlite3
import time
from collections.abc import Callable
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import BoundedSemaphore

from .jobs import NAME_RE
from .webhook_queue import EVENT_ID, MAX_EVENT_BYTES, QueueFull, WebhookQueue


_DELIVERY_WINDOW = 300
_REQUEST_TIMEOUT = 5.0
_MAX_CONNECTIONS = 32
_TIMESTAMP = re.compile(r"[0-9]{1,12}")
_SIGNATURE = re.compile(r"sha256=[a-f0-9]{64}")


class _WebhookServer(ThreadingHTTPServer):
    request_queue_size = _MAX_CONNECTIONS

    def __init__(self, address, handler) -> None:
        self._slots = BoundedSemaphore(_MAX_CONNECTIONS)
        super().__init__(address, handler)

    def process_request(self, request, client_address) -> None:
        if not self._slots.acquire(blocking=False):
            try:
                request.settimeout(0.1)
                request.sendall(b"HTTP/1.0 503 Service Unavailable\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            except OSError:
                pass
            finally:
                self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except BaseException:
            self._slots.release()
            raise

    def process_request_thread(self, request, client_address) -> None:
        try:
            super().process_request_thread(request, client_address)
        finally:
            self._slots.release()

    def handle_error(self, request, client_address) -> None:
        # 服务端异常不得把请求头、鉴权信息或签名内容写到日志。
        pass


def make_server(address: tuple[str, int], queue: WebhookQueue, secret: bytes,
                accepts: Callable[[str], bool]) -> ThreadingHTTPServer:
    if not secret:
        raise ValueError("webhook secret must be nonempty")

    class Handler(BaseHTTPRequestHandler):
        timeout = _REQUEST_TIMEOUT

        def do_POST(self) -> None:
            prefix = "/webhook/"
            job = self.path.removeprefix(prefix)
            if not self.path.startswith(prefix) or not NAME_RE.fullmatch(job):
                self._respond(404, "not_found")
                return

            event_id = self._header("X-Okron-Id")
            if not EVENT_ID.fullmatch(event_id):
                self._respond(400, "invalid_event_id")
                return
            timestamp = self._header("X-Okron-Timestamp")
            signature = self._header("X-Okron-Signature")
            if (not _TIMESTAMP.fullmatch(timestamp) or not _SIGNATURE.fullmatch(signature)
                    or abs(int(time.time()) - int(timestamp)) > _DELIVERY_WINDOW):
                self._respond(401, "unauthorized")
                return

            length = self._header("Content-Length")
            if self.headers.get_all("Transfer-Encoding") or not re.fullmatch(r"[0-9]{1,12}", length):
                self._respond(400, "invalid_length")
                return
            size = int(length)
            if size > MAX_EVENT_BYTES:
                self._respond(413, "body_too_large")
                return
            try:
                body = self._read_body(size)
            except TimeoutError:
                self._respond(408, "request_timeout")
                return
            if body is None:
                self._respond(400, "invalid_length")
                return
            signed = f"{timestamp}.{job}.{event_id}.".encode("ascii") + body
            expected = "sha256=" + hmac.digest(secret, signed, "sha256").hex()
            if not hmac.compare_digest(expected, signature):
                self._respond(401, "unauthorized")
                return
            if not accepts(job):
                self._respond(404, "not_found")
                return
            try:
                payload = json.loads(body.decode("utf-8"))
                queued = queue.enqueue(job, event_id, payload)
            except (ValueError, RecursionError):
                self._respond(400, "invalid_payload")
                return
            except (QueueFull, sqlite3.OperationalError):
                self._respond(503, "queue_unavailable")
                return
            if queued:
                self._respond(202, "queued")
            else:
                self._respond(200, "duplicate")

        def _header(self, key: str) -> str:
            values = self.headers.get_all(key, [])
            return values[0] if len(values) == 1 else ""

        def _read_body(self, size: int) -> bytes | None:
            body = bytearray()
            deadline = time.monotonic() + _REQUEST_TIMEOUT
            while len(body) < size:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError
                self.connection.settimeout(remaining)
                chunk = self.rfile.read1(size - len(body))
                if not chunk:
                    return None
                body.extend(chunk)
            return bytes(body)

        def _respond(self, code: int, status: str) -> None:
            body = json.dumps({"status": status}, separators=(",", ":")).encode("ascii")
            self.close_connection = True
            self.send_response(code)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Connection", "close")
            try:
                self.end_headers()
                self.wfile.write(body)
            except OSError:
                pass

        def send_error(self, code: int, message: str | None = None, explain: str | None = None) -> None:
            self._respond(code, "invalid_request")

        def log_message(self, format: str, *args: object) -> None:
            pass

    return _WebhookServer(address, Handler)
