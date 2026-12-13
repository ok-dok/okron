"""okron.core — 宿主无关的基础设施：路径、状态、日志、锁、cron 解析。

GATE/1 判定与协议输出在 :mod:`okron.gate`，这里只放"谁都要用"的东西。
"""

from __future__ import annotations

import json
import os
import re
import tempfile
import threading
import time
from contextlib import contextmanager
from datetime import datetime
from pathlib import Path

# ------------------------------------------------------------------ 路径


def home() -> Path:
    """状态目录。每次调用都读环境变量，方便测试与 `--home` 覆盖。

    新目录是 `~/.okron`；迁移期如果新目录还不存在，依次回退到 `~/.okcron`、
    `~/.okdokit`，避免把已有任务/状态留在原地不生效。显式 `OKRON_HOME` /
    `OKCRON_HOME` / `OKDO_HOME` 优先。
    """
    explicit = env_value("OKRON_HOME")
    if explicit:
        return Path(explicit)
    new = Path.home() / ".okron"
    if new.exists():
        return new
    for legacy_name in (".okcron", ".okdokit"):
        legacy = Path.home() / legacy_name
        if legacy.exists():
            return legacy
    return new


_ALIASES = ("OKRON_", "OKCRON_", "OKDO_")


def env_value(name: str, default: str | None = None) -> str | None:
    """读环境变量；`OKRON_*`、`OKCRON_*`、`OKDO_*` 按新到旧优先级互认。

    调用点统一用新前缀 `OKRON_*`；旧前缀只在这里做兼容，避免散落到各模块。
    """
    for prefix in _ALIASES:
        if name.startswith(prefix):
            suffix = name[len(prefix):]
            for alias in _ALIASES:
                key = alias + suffix
                if key in os.environ:
                    return os.environ[key]
            break
    return os.environ.get(name, default)


def install_dir() -> Path:
    return Path(__file__).resolve().parent


def gate_dirs() -> list[Path]:
    """门控脚本搜索路径：`OKRON_GATE_DIRS`（路径分隔符分隔）→ 状态目录 → 安装目录。

    同一目录可能同时出现在这三处（例如 `OKRON_GATE_DIRS=$OKRON_HOME/gates`），
    按解析后的真实路径去重，避免 `okron doctor` 里打印两遍、搜索也白跑一遍。
    """
    dirs: list[Path] = []
    extra = env_value("OKRON_GATE_DIRS")
    if extra:
        dirs.extend(Path(p) for p in extra.split(os.pathsep) if p)
    dirs.extend([home() / "gates", install_dir() / "gates"])

    seen: set[Path] = set()
    unique: list[Path] = []
    for path in dirs:
        key = path.expanduser().resolve()
        if key in seen:
            continue
        seen.add(key)
        unique.append(path)
    return unique


def env_float(name: str, default: float) -> float:
    raw = env_value(name)
    if raw is None:
        return default
    try:
        return float(raw)
    except (TypeError, ValueError):
        return default


def env_int(name: str, default: int) -> int:
    raw = env_value(name)
    if raw is None:
        return default
    try:
        return int(raw)
    except (TypeError, ValueError):
        return default


def on_error_policy() -> str:
    """门控故障时的策略：open（当作有活）/ closed（当作没活）。"""
    return (env_value("OKRON_ON_ERROR") or "open").strip().lower()


def ensure_dirs() -> None:
    for sub in ("agents", "mcp", "jobs", "state", "runs", "locks", "generated", "gates", "secrets"):
        (home() / sub).mkdir(parents=True, exist_ok=True)


def read_json(path: Path, default=None):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return default


def load_definition(path: Path) -> tuple[dict | None, str | None]:
    """读一份持久化定义，区分「文件坏了」和「内容不是对象」。

    ``read_json`` 会把坏 JSON 静默变成默认值，命令层面看不出区别；
    定义加载必须能把原因报出来（tick 的 job_invalid 告警、list 的跳过）。
    """
    try:
        text = path.read_text(encoding="utf-8")
    except OSError as exc:
        return None, f"unreadable: {exc}"
    try:
        data = json.loads(text)
    except ValueError as exc:
        return None, f"bad JSON: {exc}"
    if not isinstance(data, dict):
        return None, f"expected a JSON object, got {type(data).__name__}"
    return data, None


def _defect_path(kind: str, key: str) -> Path:
    safe = re.sub(r"[^a-zA-Z0-9_.-]+", "_", str(key))[:80] or "unknown"
    return home() / "state" / "defects" / kind / f"{safe}.json"


def note_problem(kind: str, key: str, problem: str) -> None:
    """同一个定义问题只告警一次；修好后再坏算新事件。"""
    path = _defect_path(kind, key)
    previous = read_json(path, {}) or {}
    if previous.get("problem") == problem:
        return
    append_log({"kind": "alert", "code": f"{kind}_invalid", "name": key, "error": problem})
    write_json(path, {"problem": problem, "at": time.time()})


def clear_problem(kind: str, key: str) -> None:
    _defect_path(kind, key).unlink(missing_ok=True)


def write_json(path: Path, obj) -> None:
    """原子写：mkstemp 保证临时文件名唯一且 0600，写完 replace 覆盖目标。

    固定临时文件名（`x.json.tmp`）在两个进程同时写同一份状态时会互相截断，
    读到的坏 JSON 会被 ``read_json`` 静默当成默认值。
    """
    write_text_atomic(path, json.dumps(obj, ensure_ascii=False, indent=1))


def write_text_atomic(path: Path, text: str, mode: int = 0o600) -> None:
    """文本的原子写：同目录临时文件 + 0600 + `os.replace`。

    直接 `path.write_text()` 会先截断再写，正在读这份文件的并发进程会看到空文件
    或半截内容（典型场景：tick 里两个任务同时生成同一份 MCP 配置）。
    """
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=str(path.parent))
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as fh:
            fh.write(text)
        os.chmod(tmp_name, mode)
        os.replace(tmp_name, path)
    except BaseException:
        try:
            os.unlink(tmp_name)
        except OSError:
            pass
        raise


def iso(ts: float | None) -> str:
    return "" if not ts else time.strftime("%Y-%m-%dT%H:%M:%S%z", time.localtime(ts))


def normalize_args(values) -> list[str]:
    """允许 `--args '["-y","pkg"]'` 的 JSON 写法，避免以短横线开头的参数被 argparse 吞掉。"""
    if isinstance(values, str):
        values = [values]
    vals = list(values or [])
    if len(vals) == 1 and str(vals[0]).strip().startswith("["):
        try:
            parsed = json.loads(vals[0])
            if isinstance(parsed, list):
                return [str(v) for v in parsed]
        except ValueError:
            pass
    return [str(v) for v in vals]


# ------------------------------------------------------------------ 锁


_LOCK_REGISTRY: dict[str, threading.Lock] = {}
_REGISTRY_GUARD = threading.Lock()


def _thread_lock(key: str) -> threading.Lock:
    with _REGISTRY_GUARD:
        return _LOCK_REGISTRY.setdefault(key, threading.Lock())


@contextmanager
def _flock(name: str):
    """跨进程排他锁（``state/<name>.lock``）；没有 fcntl 的平台退化为不加锁。"""
    path = home() / "state" / f"{name}.lock"
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        fh = path.open("a+")
    except OSError:
        yield
        return
    try:
        try:
            import fcntl
            fcntl.flock(fh.fileno(), fcntl.LOCK_EX)
        except (ImportError, OSError):
            pass
        yield
    finally:
        try:
            import fcntl
            fcntl.flock(fh.fileno(), fcntl.LOCK_UN)
        except (ImportError, OSError):
            pass
        fh.close()


@contextmanager
def file_lock(name: str):
    """进程内线程锁 + 跨进程 flock。

    `tick` 并发后，门控状态、日志这类"读—改—写"临界区必须串行化：
    线程锁挡住同一进程里的多个任务，flock 挡住 cron tick 与手工 `okron run`。
    """
    with _thread_lock(name):
        with _flock(name):
            yield


# ------------------------------------------------------------------ 日志


def append_log(row: dict) -> None:
    try:
        path = home() / "log.jsonl"
        path.parent.mkdir(parents=True, exist_ok=True)
        row.setdefault("ts", iso(time.time()))
        line = json.dumps(row, ensure_ascii=False) + "\n"
        # 轮转与写入必须在同一把锁里：否则 rename 走当前文件后，
        # 还在写的线程会把行追加到归档文件里，甚至写进已被替换掉的 inode。
        with file_lock("log"):
            _rotate_log(path)
            with path.open("a", encoding="utf-8") as fh:
                fh.write(line)
    except OSError:
        pass


def _rotate_log(path: Path) -> None:
    """按大小轮转：log.jsonl → .1 → .2 …，保留 OKRON_LOG_BACKUPS 份。"""
    max_bytes = env_int("OKRON_LOG_MAX_BYTES", 5 * 1024 * 1024)
    keep = max(0, env_int("OKRON_LOG_BACKUPS", 3))
    if max_bytes <= 0 or keep == 0:
        return
    try:
        if path.stat().st_size < max_bytes:
            return
    except OSError:
        return
    try:
        for i in range(keep - 1, 0, -1):
            src = path.with_name(f"{path.name}.{i}")
            if src.exists():
                os.replace(src, path.with_name(f"{path.name}.{i + 1}"))
        os.replace(path, path.with_name(f"{path.name}.1"))
    except OSError:
        pass  # 另一个进程已经轮转过，继续写新文件即可


# ------------------------------------------------------------------ 写操作标记


def _writes_path(run_id: str) -> Path:
    return home() / "state" / "writes" / f"{run_id}.jsonl"


def mark_write(run_id: str | None, tool: str = "") -> None:
    """记一次写调用，供 run record 汇总；没有 run_id（手工调用）就只进审计。"""
    if not run_id:
        return
    try:
        path = _writes_path(run_id)
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("a", encoding="utf-8") as fh:
            fh.write(json.dumps({"ts": iso(time.time()), "tool": tool}, ensure_ascii=False) + "\n")
    except OSError:
        pass


def take_writes(run_id: str | None) -> int:
    """读取并清空某个 run 的写标记，返回次数。

    先原子改名再读：读与删之间新追加的标记会写进新文件，下一轮还能取到，
    不会因为「读完后 unlink」把并发写调用吞掉。
    """
    if not run_id:
        return 0
    path = _writes_path(run_id)
    tmp = path.with_name(f".{path.name}.{os.getpid()}.{time.time_ns()}.tmp")
    try:
        os.replace(path, tmp)
    except OSError:
        return 0
    try:
        return len([ln for ln in tmp.read_text(encoding="utf-8").splitlines() if ln.strip()])
    except OSError:
        return 0
    finally:
        tmp.unlink(missing_ok=True)


# ------------------------------------------------------------------ 锁


def acquire_lock(name: str, stale_s: float = 7200) -> Path | None:
    """O_EXCL 锁；持有者崩了按 mtime 判定 stale。返回锁路径或 None。"""
    path = home() / "locks" / f"{name}.lock"
    path.parent.mkdir(parents=True, exist_ok=True)
    try:
        fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
    except FileExistsError:
        try:
            if time.time() - path.stat().st_mtime > stale_s:
                path.unlink(missing_ok=True)
                fd = os.open(path, os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600)
            else:
                return None
        except OSError:
            return None
    with os.fdopen(fd, "w") as fh:
        fh.write(f"{os.getpid()} {iso(time.time())}")
    return path


def is_locked(name: str, stale_s: float = 7200) -> bool:
    path = home() / "locks" / f"{name}.lock"
    try:
        return time.time() - path.stat().st_mtime <= stale_s
    except OSError:
        return False


def release_lock(path: Path | None) -> None:
    if path:
        path.unlink(missing_ok=True)


# ------------------------------------------------------------------ cron


def _parse_field(text: str, lo: int, hi: int) -> set[int]:
    values: set[int] = set()
    for part in text.split(","):
        part = part.strip()
        if not part:
            raise ValueError("empty cron field")
        step = 1
        if "/" in part:
            part, step_s = part.split("/", 1)
            step = int(step_s)
            if step <= 0:
                raise ValueError("bad step")
        if part == "*":
            start, end = lo, hi
        elif "-" in part:
            a, b = part.split("-", 1)
            start, end = int(a), int(b)
        else:
            start = end = int(part)
        if start < lo or end > hi or start > end:
            raise ValueError(f"out of range: {part}")
        values.update(range(start, end + 1, step))
    return values


def parse_cron(expr: str) -> dict:
    fields = expr.split()
    if len(fields) != 5:
        raise ValueError(f"need 5 cron fields, got {len(fields)}: {expr!r}")
    return {
        "minutes": _parse_field(fields[0], 0, 59),
        "hours": _parse_field(fields[1], 0, 23),
        "doms": _parse_field(fields[2], 1, 31),
        "months": _parse_field(fields[3], 1, 12),
        "dows": {d % 7 for d in _parse_field(fields[4], 0, 7)},
        "dom_restricted": fields[2] != "*",
        "dow_restricted": fields[4] != "*",
    }


def cron_matches(parsed: dict, dt: datetime) -> bool:
    if dt.minute not in parsed["minutes"] or dt.hour not in parsed["hours"] or dt.month not in parsed["months"]:
        return False
    dom_ok = dt.day in parsed["doms"]
    dow_ok = (dt.weekday() + 1) % 7 in parsed["dows"]  # Python Mon=0 → cron Sun=0
    if parsed["dom_restricted"] and parsed["dow_restricted"]:
        return dom_ok or dow_ok
    return dom_ok and dow_ok


_INTERVAL_RE = re.compile(r"^(?:every\s+)?(\d+)\s*([smh])$")


def parse_schedule(text: str) -> dict:
    text = (text or "").strip()
    m = _INTERVAL_RE.match(text)
    if m:
        n, unit = int(m.group(1)), m.group(2)
        return {"kind": "interval", "seconds": n * {"s": 1, "m": 60, "h": 3600}[unit], "raw": text}
    try:
        parse_cron(text)
    except ValueError as exc:
        raise ValueError(
            f"unsupported schedule {text!r}: use cron ('*/30 * * * *') "
            f"or interval ('every 30m'); {exc}"
        ) from None
    return {"kind": "cron", "expr": text, "raw": text}


def job_is_due(job: dict, now: datetime | None = None) -> bool:
    now = now or datetime.now()
    sched = job.get("schedule") or {}
    if sched.get("kind") == "webhook":
        return False
    if sched.get("kind") == "interval":
        last = float(job.get("last_run_at") or 0)
        return (now.timestamp() - last) >= max(1, int(sched.get("seconds") or 60))
    slot = now.strftime("%Y-%m-%dT%H:%M")
    if job.get("last_slot") == slot:
        return False
    return cron_matches(parse_cron(sched.get("expr", "")), now)
