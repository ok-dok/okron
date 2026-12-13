"""本机 Webhook 服务。HTTP 请求只负责入队，调度线程按任务独占执行。"""

from __future__ import annotations

import fcntl
import os
import secrets
import signal
import stat
import threading
import time
from concurrent.futures import Future, ThreadPoolExecutor
from pathlib import Path

from . import agents, core, jobs
from .runtime import AcpRunner
from .webhook_http import TargetAuth, make_server
from .webhook_queue import WebhookQueue


def open_queue() -> WebhookQueue:
    return WebhookQueue(core.home() / "webhook.sqlite3")


def _key_path(job: str | None = None) -> Path:
    if job is not None:
        if not jobs.NAME_RE.fullmatch(job):
            raise ValueError(f"bad job name {job!r}")
        return core.home() / "secrets" / f"webhook-{job}.key"
    return core.home() / "secrets" / "webhook.key"


def _read_key(path: Path) -> bytes:
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError as exc:
        raise ValueError(f"missing webhook key {path}, run okron webhook init") from exc
    except OSError as exc:
        raise ValueError(f"cannot read webhook key {path}: {exc}") from exc
    with os.fdopen(fd, "rb") as f:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_mode & 0o077 or info.st_uid != os.getuid():
            raise ValueError("webhook key must be a private file owned by the current user (chmod 600)")
        key = f.read(4097).strip()
        if info.st_size > 4096 or len(key) < 32:
            raise ValueError("webhook key needs 32–4096 bytes")
        return key


def init_key(job: str | None = None) -> Path:
    core.ensure_dirs()
    path = _key_path(job)
    with core.file_lock("webhook-init"):
        if not path.exists():
            core.write_text_atomic(path, secrets.token_hex(32) + "\n")
        _read_key(path)
    return path


def is_service_running() -> bool:
    lock_path = core.home() / "locks" / "webhook.serve"
    if not lock_path.exists():
        return False
    try:
        with lock_path.open("a") as lock:
            try:
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                return True
            fcntl.flock(lock, fcntl.LOCK_UN)
            return False
    except OSError:
        return False


def doctor_summary() -> str:
    secrets_dir = core.home() / "secrets"
    key_files = []
    if secrets_dir.is_dir():
        for path in sorted(secrets_dir.glob("webhook*.key")):
            if path.name == "webhook.key" or path.name.startswith("webhook-"):
                key_files.append(path)
    running = is_service_running()
    db_path = core.home() / "webhook.sqlite3"
    if not key_files and not running and not db_path.exists():
        return "not configured"
    bad_keys = []
    for path in key_files:
        try:
            _read_key(path)
        except ValueError:
            bad_keys.append(path.name)
    key_part = (
        f"⚠ invalid key ({', '.join(bad_keys)})"
        if bad_keys
        else (f"{len(key_files)} key(s) ok" if key_files else "no key")
    )
    svc_part = "running" if running else "stopped"
    if db_path.exists():
        counts = open_queue().counts()
        q_part = f"queued={counts['queued']} running={counts['running']} history={counts['terminal']}"
    else:
        q_part = "no queue db"
    return f"{svc_part}, {key_part}, {q_part}"


def _job(name: str) -> dict | None:
    try:
        job = jobs.load(name)
    except SystemExit:
        return None
    if job["name"] != name or job["schedule"]["kind"] != "webhook":
        return None
    return job


def accepts(name: str) -> bool:
    job = _job(name)
    return job is not None and job.get("enabled", True) is True


class Dispatcher:
    """单一调度线程分配任务，工作线程独占本次领取的事件和对应会话。"""

    def __init__(self, queue: WebhookQueue, workers: int, stopping: threading.Event) -> None:
        self.queue = queue
        self.workers = workers
        self.stopping = stopping
        self.pool = ThreadPoolExecutor(max_workers=workers)
        self.active: dict[str, Future] = {}
        self.runners: dict[str, AcpRunner] = {}
        self.idle: dict[str, float] = {}

    def dispatch(self) -> None:
        for name, future in list(self.active.items()):
            if future.done():
                del self.active[name]
                future.result()
                self.idle[name] = time.monotonic()
        for name, since in list(self.idle.items()):
            if time.monotonic() - since > 300:
                self._evict(name)
        for name in self.queue.pending_jobs():
            if len(self.active) >= self.workers or self.stopping.is_set():
                break
            if name in self.active:
                continue
            job = _job(name)
            if job is not None:
                if not job.get("enabled", True):
                    continue
                if core.is_locked(f"job-{name}", stale_s=(job.get("timeout_s") or 3600) + 300):
                    continue
            if name not in self.runners:
                if len(self.runners) >= self.workers:
                    self._evict(next(iter(self.idle)))
                state = core.home() / "state" / "webhook" / f"{name}.json"
                self.runners[name] = AcpRunner(state)
            self.idle.pop(name, None)
            self.active[name] = self.pool.submit(self._deliver, name, self.runners[name])

    def _evict(self, name: str) -> None:
        self.idle.pop(name)
        self.runners.pop(name).close()

    def _deliver(self, name: str, runner: AcpRunner) -> None:
        job = _job(name)
        if job is not None and not job.get("enabled", True):
            return
        policy = (job or {}).get("after_agent", "queue")
        watermark = self.queue.latest_pending(name) if policy == "replace" else 0
        events = self.queue.claim(name, merge=policy != "queue")
        if not events:
            return
        ids = [event["id"] for event in events]
        if job is None:
            self.queue.finish(name, ids, "invalid", None)
            return

        def interrupt() -> str | None:
            if self.stopping.is_set():
                return "interrupted"
            if policy == "replace" and self.queue.latest_pending(name) > watermark:
                return "replaced"
            return None

        def execute(agent: dict, prompt: str, **kwargs) -> dict:
            if agent.get("protocol") == "acp":
                return runner(agent, prompt, interrupt=interrupt, **kwargs)
            if policy == "replace":
                raise ValueError("replace requires an ACP agent")
            return agents.spawn(agent, prompt, **kwargs)

        try:
            record = jobs.run_job_locked(job, events=events, runner=execute)
        except (Exception, SystemExit) as exc:
            self.queue.finish(name, ids, "error", None)
            core.append_log({"kind": "alert", "code": "webhook_failed", "job": name,
                             "error": type(exc).__name__})
            return
        if record is None:
            self.queue.release(name, ids)
        else:
            self.queue.finish(name, ids, record["status"], record["run_id"])

    def close(self) -> None:
        self.stopping.set()
        self.pool.shutdown(wait=True)
        for runner in self.runners.values():
            runner.close()
        for future in self.active.values():
            future.result()


def _load_startup_secret(secret_file: str | None) -> bytes | None:
    if secret_file:
        return _read_key(Path(secret_file))
    global_path = _key_path()
    if os.path.lexists(global_path):
        return _read_key(global_path)
    per_job = sorted((core.home() / "secrets").glob("webhook-*.key"))
    if not per_job:
        return _read_key(global_path)
    for path in per_job:
        _read_key(path)
    return None


def serve(port: int, workers: int, secret_file: str | None = None) -> None:
    if not 0 <= port <= 65535 or not 1 <= workers <= 32:
        raise ValueError("expected --port 0..65535 and --workers 1..32")
    core.ensure_dirs()
    default_secret = _load_startup_secret(secret_file)

    def resolve_auth(name: str) -> TargetAuth:
        job = _job(name)
        if job is None:
            return "okron", default_secret, False
        source = str(job.get("webhook_source") or "okron")
        enabled = job.get("enabled", True) is True
        if secret_file:
            return source, default_secret, enabled
        per_job_path = _key_path(name)
        if os.path.lexists(per_job_path):
            try:
                return source, _read_key(per_job_path), enabled
            except ValueError as exc:
                core.append_log({"kind": "alert", "code": "webhook_key_invalid",
                                 "job": name, "error": str(exc)})
                return source, None, False
        return source, default_secret, enabled

    with (core.home() / "locks" / "webhook.serve").open("a") as lock:
        try:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError as exc:
            raise ValueError("webhook service already running for this home") from exc
        queue = open_queue()
        with make_server(("127.0.0.1", port), queue, default_secret, accepts,
                         resolve_auth=resolve_auth) as server:
            queue.recover()
            stopping = threading.Event()
            dispatcher = Dispatcher(queue, workers, stopping)
            server.timeout = 0.1
            previous = {sig: signal.signal(sig, lambda *_: stopping.set())
                        for sig in (signal.SIGINT, signal.SIGTERM)}
            try:
                print(f"okron webhook listening on http://127.0.0.1:{server.server_port}", flush=True)
                while not stopping.is_set():
                    dispatcher.dispatch()
                    server.handle_request()
            finally:
                try:
                    dispatcher.close()
                finally:
                    for sig, handler in previous.items():
                        signal.signal(sig, handler)
