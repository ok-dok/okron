"""Webhook 事件的 SQLite 队列。"""

from __future__ import annotations

import json
import os
import re
import sqlite3
import time
from collections.abc import Iterator
from contextlib import closing, contextmanager
from pathlib import Path


MAX_EVENT_BYTES = 32 * 1024
MAX_ACTIVE_EVENTS = 1024
MAX_BATCH_EVENTS = 16
MAX_BATCH_BYTES = 64 * 1024
MAX_TERMINAL_PER_JOB = 1000
EVENT_ID = re.compile(r"[a-zA-Z0-9_-]{1,128}")


class QueueFull(Exception):
    """等待中和执行中的事件已达到容量上限。"""


def _encode(value: object) -> bytes:
    return json.dumps(value, ensure_ascii=False, separators=(",", ":"), allow_nan=False).encode("utf-8")


class WebhookQueue:
    def __init__(self, path: Path) -> None:
        self.path = path
        path.parent.mkdir(parents=True, exist_ok=True)
        fd = os.open(path, os.O_CREAT | os.O_RDWR | os.O_NOFOLLOW, 0o600)
        try:
            os.fchmod(fd, 0o600)
        finally:
            os.close(fd)
        # SQLite 从数据库文件继承回滚日志的权限。
        with self._connect() as db:
            db.executescript("""
                CREATE TABLE IF NOT EXISTS events (
                    seq INTEGER PRIMARY KEY,
                    job TEXT NOT NULL,
                    id TEXT NOT NULL,
                    event_type TEXT,
                    payload TEXT,
                    status TEXT NOT NULL,
                    run_id TEXT,
                    received_at REAL NOT NULL,
                    updated_at REAL NOT NULL,
                    UNIQUE(job, id)
                );
                CREATE INDEX IF NOT EXISTS events_active ON events(status, job, seq);
            """)
            cols = {row["name"] for row in db.execute("PRAGMA table_info(events)")}
            if "event_type" not in cols:
                db.execute("ALTER TABLE events ADD COLUMN event_type TEXT")

    @contextmanager
    def _connect(self) -> Iterator[sqlite3.Connection]:
        with closing(sqlite3.connect(self.path, timeout=5.0)) as db, db:
            db.row_factory = sqlite3.Row
            yield db

    def enqueue(self, job: str, event_id: str, payload: dict, *,
                event_type: str | None = None) -> bool:
        if not EVENT_ID.fullmatch(event_id):
            raise ValueError("invalid event id")
        if not isinstance(payload, dict):
            raise ValueError("event payload must be an object")
        encoded = _encode(payload)
        if len(encoded) > MAX_EVENT_BYTES:
            raise ValueError("event payload exceeds queue limit")
        with self._connect() as db:
            db.execute("BEGIN IMMEDIATE")
            if db.execute("SELECT 1 FROM events WHERE job = ? AND id = ?", (job, event_id)).fetchone():
                return False
            active = db.execute("SELECT COUNT(*) FROM events WHERE status IN ('queued', 'running')").fetchone()[0]
            if active >= MAX_ACTIVE_EVENTS:
                raise QueueFull
            now = time.time()
            db.execute(
                """INSERT INTO events(job, id, event_type, payload, status, received_at, updated_at)
                   VALUES (?, ?, ?, ?, 'queued', ?, ?)""",
                (job, event_id, event_type or None, encoded.decode("utf-8"), now, now),
            )
        return True

    def pending_jobs(self) -> list[str]:
        with self._connect() as db:
            return [row["job"] for row in db.execute(
                "SELECT job FROM events WHERE status = 'queued' GROUP BY job ORDER BY MIN(seq)"
            )]

    def has_pending(self, job: str) -> bool:
        with self._connect() as db:
            return db.execute(
                "SELECT 1 FROM events WHERE job = ? AND status = 'queued' LIMIT 1", (job,)
            ).fetchone() is not None

    def latest_pending(self, job: str) -> int:
        """替换只响应新到达的事件，不能因已分批的积压取消当前轮次。"""
        with self._connect() as db:
            row = db.execute(
                "SELECT MAX(seq) FROM events WHERE job = ? AND status = 'queued'", (job,)
            ).fetchone()
            return row[0] or 0

    def claim(self, job: str, *, merge: bool) -> list[dict]:
        with self._connect() as db:
            db.execute("BEGIN IMMEDIATE")
            if db.execute(
                "SELECT 1 FROM events WHERE job = ? AND status = 'running' LIMIT 1", (job,)
            ).fetchone():
                return []
            rows = db.execute(
                """SELECT seq, id, event_type, payload FROM events
                   WHERE job = ? AND status = 'queued' ORDER BY seq LIMIT ?""",
                (job, MAX_BATCH_EVENTS if merge else 1),
            ).fetchall()
            events: list[dict] = []
            sequences = []
            bytes_used = len(b'{"events":[]}')
            for row in rows:
                event: dict = {"id": row["id"], "payload": json.loads(row["payload"])}
                if row["event_type"]:
                    event["event"] = row["event_type"]
                bytes_used += len(_encode(event)) + bool(events)
                if bytes_used > MAX_BATCH_BYTES:
                    break
                events.append(event)
                sequences.append(row["seq"])
            now = time.time()
            db.executemany(
                "UPDATE events SET status = 'running', updated_at = ? WHERE seq = ?",
                ((now, seq) for seq in sequences),
            )
            return events

    def finish(self, job: str, ids: list[str], status: str, run_id: str | None) -> None:
        if not status or status in ("queued", "running"):
            raise ValueError("final event status must be terminal")
        now = time.time()
        with self._connect() as db:
            db.executemany(
                """UPDATE events SET status = ?, run_id = ?, updated_at = ?, payload = NULL
                   WHERE job = ? AND id = ? AND status = 'running'""",
                ((status, run_id, now, job, event_id) for event_id in ids),
            )
            if MAX_TERMINAL_PER_JOB >= 0:
                db.execute(
                    """DELETE FROM events
                       WHERE job = ? AND status NOT IN ('queued', 'running')
                         AND seq NOT IN (
                             SELECT seq FROM events
                             WHERE job = ? AND status NOT IN ('queued', 'running')
                             ORDER BY seq DESC LIMIT ?
                         )""",
                    (job, job, MAX_TERMINAL_PER_JOB),
                )

    def prune(self, keep: int = 500, job: str | None = None, *, dry_run: bool = False) -> dict:
        """按任务裁剪终态事件记录；queued 与 running 记录永不清理。"""
        if keep < 0:
            raise ValueError("keep must be >= 0")
        kept = removed = 0
        with self._connect() as db:
            db.execute("BEGIN IMMEDIATE")
            if job is not None:
                targets = [job]
            else:
                targets = [
                    row["job"] for row in db.execute(
                        "SELECT DISTINCT job FROM events WHERE status NOT IN ('queued', 'running') ORDER BY job"
                    )
                ]
            for target in targets:
                rows = db.execute(
                    """SELECT seq FROM events
                       WHERE job = ? AND status NOT IN ('queued', 'running')
                       ORDER BY seq DESC""",
                    (target,),
                ).fetchall()
                kept += len(rows[:keep])
                stale = [row["seq"] for row in rows[keep:]]
                removed += len(stale)
                if stale and not dry_run:
                    db.executemany("DELETE FROM events WHERE seq = ?", ((seq,) for seq in stale))
        return {"job": job or "*", "kept": kept, "removed": removed, "dry_run": dry_run}

    def counts(self) -> dict[str, int]:
        with self._connect() as db:
            out = {"queued": 0, "running": 0, "terminal": 0}
            for row in db.execute("SELECT status, COUNT(*) AS n FROM events GROUP BY status"):
                status = str(row["status"])
                if status in ("queued", "running"):
                    out[status] += int(row["n"])
                else:
                    out["terminal"] += int(row["n"])
            return out

    def release(self, job: str, ids: list[str]) -> None:
        now = time.time()
        with self._connect() as db:
            db.executemany(
                "UPDATE events SET status = 'queued', updated_at = ? WHERE job = ? AND id = ? AND status = 'running'",
                ((now, job, event_id) for event_id in ids),
            )

    def recover(self) -> None:
        """保留未开始的事件，标记结果未知的运行以免重复执行。"""
        with self._connect() as db:
            db.execute(
                "UPDATE events SET status = 'interrupted', payload = NULL, updated_at = ? WHERE status = 'running'",
                (time.time(),),
            )

    def recent(self, job: str | None = None, limit: int = 20) -> list[dict]:
        sql = "SELECT job, id, event_type, status, run_id, received_at, updated_at FROM events"
        params: tuple[str | int, ...] = (max(0, limit),)
        if job is not None:
            sql += " WHERE job = ?"
            params = (job, *params)
        with self._connect() as db:
            rows = []
            for row in db.execute(sql + " ORDER BY seq DESC LIMIT ?", params):
                item = dict(row)
                if item.get("event_type") is None:
                    item.pop("event_type", None)
                rows.append(item)
            return rows
