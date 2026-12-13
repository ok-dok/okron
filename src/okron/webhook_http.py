"""接收经过签名或令牌校验的本机 Webhook，并将事件交给持久队列。"""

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

TargetAuth = tuple[str, bytes | None, bool]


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


def _clean_event_type(raw: str) -> tuple[bool, str | None]:
    text = raw.strip()
    if not text:
        return True, None
    if len(text) > 128 or any(ord(ch) < 32 or ord(ch) == 127 for ch in text):
        return False, None
    return True, text


def make_server(address: tuple[str, int], queue: WebhookQueue, secret: bytes | None,
                accepts: Callable[[str], bool], *,
                resolve_auth: Callable[[str], TargetAuth] | None = None) -> ThreadingHTTPServer:
    if resolve_auth is None and not secret:
        raise ValueError("webhook secret must be nonempty")

    def target_for(job: str) -> TargetAuth:
        if resolve_auth is not None:
            return resolve_auth(job)
        return "okron", secret, bool(accepts(job))

    class Handler(BaseHTTPRequestHandler):
        timeout = _REQUEST_TIMEOUT

        def do_POST(self) -> None:
            prefix = "/webhook/"
            job = self.path.removeprefix(prefix)
            if not self.path.startswith(prefix) or not NAME_RE.fullmatch(job):
                self._respond(404, "not_found")
                return

            source, job_secret, enabled = target_for(job)
            pre = self._precheck(source, job_secret)
            if pre is None:
                return
            event_id, event_type, timestamp, signature = pre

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

            if not self._verify_body(source, job, event_id, timestamp, signature, body, job_secret):
                self._respond(401, "unauthorized")
                return
            if not enabled:
                self._respond(404, "not_found")
                return
            try:
                payload = json.loads(body.decode("utf-8"))
                queued = queue.enqueue(job, event_id, payload, event_type=event_type)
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

        def _precheck(self, source: str, job_secret: bytes | None) -> tuple[str, str | None, str, str] | None:
            if source == "github":
                event_id = self._header("X-GitHub-Delivery")
                if not EVENT_ID.fullmatch(event_id):
                    self._respond(400, "invalid_event_id")
                    return None
                ok, event_type = _clean_event_type(self._header("X-GitHub-Event"))
                if not ok:
                    self._respond(400, "invalid_event_type")
                    return None
                signature = self._header("X-Hub-Signature-256").lower()
                if not job_secret or not _SIGNATURE.fullmatch(signature):
                    self._respond(401, "unauthorized")
                    return None
                return event_id, event_type, "", signature

            if source in ("gitlab", "codeup"):
                id_headers = (
                    ("X-Codeup-Delivery", "X-Gitlab-Event-UUID", "X-Request-Id",
                     "X-EagleEye-TraceId", "X-Okron-Id")
                    if source == "codeup"
                    else ("X-Gitlab-Event-UUID", "X-Request-Id", "X-Okron-Id")
                )
                event_id = self._first_header(id_headers)
                if not EVENT_ID.fullmatch(event_id):
                    self._respond(400, "invalid_event_id")
                    return None
                raw_event = (
                    self._first_header(("X-Codeup-Event", "X-Gitlab-Event"))
                    if source == "codeup"
                    else self._header("X-Gitlab-Event")
                )
                ok, event_type = _clean_event_type(raw_event)
                if not ok:
                    self._respond(400, "invalid_event_type")
                    return None
                token = self._token_header(source)
                if not job_secret or not token or not hmac.compare_digest(job_secret, token.encode("utf-8")):
                    self._respond(401, "unauthorized")
                    return None
                return event_id, event_type, "", ""

            # 默认 okron 协议：严格要求时间戳与带任务名的 HMAC。
            event_id = self._header("X-Okron-Id")
            if not EVENT_ID.fullmatch(event_id):
                self._respond(400, "invalid_event_id")
                return None
            ok, event_type = _clean_event_type(self._header("X-Okron-Event"))
            if not ok:
                self._respond(400, "invalid_event_type")
                return None
            timestamp = self._header("X-Okron-Timestamp")
            signature = self._header("X-Okron-Signature")
            if (not job_secret or not _TIMESTAMP.fullmatch(timestamp) or not _SIGNATURE.fullmatch(signature)
                    or abs(int(time.time()) - int(timestamp)) > _DELIVERY_WINDOW):
                self._respond(401, "unauthorized")
                return None
            return event_id, event_type, timestamp, signature

        def _token_header(self, source: str) -> str:
            if source == "codeup":
                codeup_vals = self.headers.get_all("X-Codeup-Token", [])
                if codeup_vals:
                    return codeup_vals[0] if len(codeup_vals) == 1 else ""
            return self._header("X-Gitlab-Token")

        def _first_header(self, names: tuple[str, ...]) -> str:
            for name in names:
                values = self.headers.get_all(name, [])
                if len(values) > 1:
                    return ""
                if len(values) == 1 and values[0]:
                    return values[0]
            return ""

        def _verify_body(self, source: str, job: str, event_id: str, timestamp: str,
                         signature: str, body: bytes, job_secret: bytes | None) -> bool:
            if not job_secret:
                return False
            if source in ("gitlab", "codeup"):
                return True
            if source == "github":
                expected = "sha256=" + hmac.digest(job_secret, body, "sha256").hex()
                return hmac.compare_digest(expected, signature)
            signed = f"{timestamp}.{job}.{event_id}.".encode("ascii") + body
            expected = "sha256=" + hmac.digest(job_secret, signed, "sha256").hex()
            return hmac.compare_digest(expected, signature)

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
