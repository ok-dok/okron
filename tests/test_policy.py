"""CR 第 1 轮四个阻塞项的回归测试（S1–S4）。

S1 写保护落到工具级     → gate 工具面隐藏写工具、直调被拒、call 不放过
S2 任务级 allow_write    → 双条件，缺一即拒；run record 标记写操作
S3 门控输出截断保留尾部 → 日志再长也不丢判定
S4 codex 导出可解析     → 多个 env 合并成一行表
"""

import asyncio
import json
import os
import stat
import subprocess
import sys
import time
import tomllib
from pathlib import Path

from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client

from okdokit import agents, jobs
from okdokit import mcp as registry

FIXTURE = Path(__file__).parent / "fixtures" / "fake_mcp.py"


def add_fake(name, read_only=True):
    registry.add({"name": name, "command": sys.executable, "args": [str(FIXTURE)],
                  "env": [f"FAKE_NAME={name}"], "read_only": read_only})


def run_okdo(home, *args, extra_env=None):
    env = {**os.environ, "OKDO_HOME": str(home)}
    env.update(extra_env or {})
    return subprocess.run([sys.executable, "-m", "okdokit.cli", *args],
                          capture_output=True, text=True, env=env, timeout=180)


async def _hub(profile, action, home):
    params = StdioServerParameters(
        command=sys.executable,
        args=["-m", "okdokit.cli", "mcp", "serve", "--profile", profile],
        env={**os.environ, "OKDO_HOME": str(home)})
    async with stdio_client(params) as (read, write):
        async with ClientSession(read, write) as session:
            await session.initialize()
            return await action(session)


def hub_tool_names(home, profile):
    async def action(session):
        listed = await session.list_tools()
        return [t.name for t in listed.tools]
    return asyncio.run(_hub(profile, action, home))


def hub_call(home, profile, tool, args=None):
    async def action(session):
        res = await session.call_tool(tool, args or {})
        text = res.content[0].text if res.content else ""
        return bool(res.isError), text
    return asyncio.run(_hub(profile, action, home))


# ------------------------------------------------------------------ S1


def test_gate_profile_hides_write_tools(okdo_home):
    add_fake("demo")  # 只读注册，但夹具里同时有 write_item
    names = hub_tool_names(okdo_home, "gate")
    assert "demo__search" in names
    assert "demo__write_item" not in names


def test_agent_profile_still_sees_write_tools(okdo_home):
    add_fake("demo")
    assert "demo__write_item" in hub_tool_names(okdo_home, "agent")


def test_gate_profile_refuses_direct_write_call(okdo_home):
    add_fake("demo")
    is_error, text = hub_call(okdo_home, "gate", "demo__write_item", {"text": "nope"})
    assert is_error is True
    assert "wrote" not in text


def test_call_refuses_write_tool_on_read_only_server(okdo_home):
    add_fake("demo")
    proc = run_okdo(okdo_home, "call", "demo", "write_item", "--args", '{"text":"x"}')
    assert proc.returncode != 0
    assert json.loads(proc.stdout)["error"]["code"] == "write_not_allowed"


def test_call_allows_read_tool_on_read_only_server(okdo_home):
    add_fake("demo")
    proc = run_okdo(okdo_home, "call", "demo", "search", "--args", '{"q":"x"}')
    assert proc.returncode == 0
    assert json.loads(proc.stdout)["ok"] is True


# ------------------------------------------------------------------ S2


def test_task_without_allow_write_is_refused(okdo_home):
    add_fake("rw", read_only=False)
    agents.add({"name": "echo", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})
    jobs.add({"name": "tight", "schedule": "*/5 * * * *", "agent": "echo", "prompt": "p"})
    proc = run_okdo(okdo_home, "call", "rw", "write_item", "--args", '{"text":"x"}',
                    "--allow-write", extra_env={"OKDO_JOB": "tight", "OKDO_RUN_ID": "tight-x"})
    assert proc.returncode == 2
    assert json.loads(proc.stdout)["error"]["code"] == "task_not_allowed"


def test_task_with_allow_write_and_flag_is_allowed(okdo_home):
    add_fake("rw", read_only=False)
    agents.add({"name": "echo", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})
    jobs.add({"name": "loose", "schedule": "*/5 * * * *", "agent": "echo",
              "prompt": "p", "allow_write": True})
    proc = run_okdo(okdo_home, "call", "rw", "write_item", "--args", '{"text":"x"}',
                    "--allow-write", extra_env={"OKDO_JOB": "loose", "OKDO_RUN_ID": "loose-x"})
    assert proc.returncode == 0
    assert json.loads(proc.stdout)["ok"] is True


def test_run_record_marks_writes(okdo_home, scripts_dir, monkeypatch):
    add_fake("rw", read_only=False)
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    py = sys.executable
    gate = scripts_dir / "writes.py"
    gate.write_text(
        "#!/usr/bin/env python3\n"
        "import json, subprocess, sys\n"
        f"p = subprocess.run([{py!r}, '-m', 'okdokit.cli', 'call', 'rw', 'write_item',\n"
        "                     '--args', '{\"text\":\"t\"}', '--allow-write'],\n"
        "                    capture_output=True, text=True)\n"
        "print(json.dumps({'decision': 'run', 'reason': 'always',\n"
        "                  'context': {'call_rc': p.returncode}}))\n",
        encoding="utf-8")
    gate.chmod(0o755)
    agents.add({"name": "cat", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})
    job = jobs.add({"name": "writer", "schedule": "*/5 * * * *", "gate": "writes",
                    "agent": "cat", "prompt": "go", "allow_write": True})
    rec = jobs.run_job(job)
    assert rec["status"] == "ok"
    assert rec["writes"] >= 1


def test_run_job_tells_the_gate_which_job_it_is(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    gate = scripts_dir / "ctx.py"
    gate.write_text(
        "#!/usr/bin/env python3\n"
        "import json, os\n"
        "print(json.dumps({'decision': 'run', 'reason': 'always',\n"
        "                  'context': {'job': os.environ.get('OKDO_JOB', ''),\n"
        "                              'run': os.environ.get('OKDO_RUN_ID', '')}}))\n",
        encoding="utf-8")
    gate.chmod(0o755)
    agents.add({"name": "cat", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})
    job = jobs.add({"name": "ctxjob", "schedule": "*/5 * * * *", "gate": "ctx",
                    "agent": "cat", "prompt": "go"})
    rec = jobs.run_job(job)
    assert "ctxjob" in rec["stdout_tail"]
    assert rec["run_id"] in rec["stdout_tail"]


# ------------------------------------------------------------------ S3


def test_chatty_gate_keeps_its_verdict(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    gate = scripts_dir / "chatty.py"
    gate.write_text(
        "#!/usr/bin/env python3\n"
        "import json\n"
        "print('x' * 9000)\n"
        "print(json.dumps({'decision': 'skip', 'reason': 'no work'}))\n",
        encoding="utf-8")
    gate.chmod(0o755)
    proc = run_okdo(okdo_home, "run", "chatty", "-p", "json")
    verdict = json.loads(proc.stdout)
    assert verdict["decision"] == "skip"
    assert verdict["source"] == "gate"


# ------------------------------------------------------------------ S4


def test_codex_export_is_valid_toml(okdo_home):
    registry.add({"name": "duo", "command": "/bin/echo", "args": [],
                  "env": ["A=1", "B=2"], "read_only": True})
    proc = run_okdo(okdo_home, "mcp", "export", "--target", "codex")
    parsed = tomllib.loads(proc.stdout)
    assert parsed["mcp_servers"]["duo"]["env"] == {"A": "1", "B": "2"}


# ------------------------------------------------------------------ S5 上游并发


def add_stuck(name, seconds=5):
    registry.add({"name": name, "command": sys.executable, "args": [str(FIXTURE)],
                  "env": [f"FAKE_NAME={name}", f"FAKE_STUCK={seconds}"]})


def test_broken_upstreams_do_not_serialize(okdo_home, monkeypatch, tmp_path):
    monkeypatch.setenv("OKDO_HUB_CONNECT_TIMEOUT", "1")
    monkeypatch.setenv("OKDO_HUB_CLOSE_TIMEOUT", "1")
    start_log = tmp_path / "starts.txt"
    monkeypatch.setenv("FAKE_START_LOG", str(start_log))
    for name in ("s1", "s2", "s3"):
        add_stuck(name)

    assert hub_tool_names(okdo_home, "agent") == []

    # 直接看三个上游的启动时间：并发时几乎同时拉起，串行时相差
    # 一个 (连接超时 + 关闭) ≈ 2s。比"总耗时 < N 秒"耐负载。
    starts = [float(line.split()[1]) for line in
              start_log.read_text(encoding="utf-8").splitlines() if line.strip()]
    assert len(starts) == 3, starts
    spread = max(starts) - min(starts)
    assert spread < 1.5, f"upstreams started {spread:.1f}s apart — still serialized"


# ------------------------------------------------------------------ S6 截断语义


def test_truncated_output_keeps_partial_result(okdo_home):
    add_fake("demo")
    proc = run_okdo(okdo_home, "call", "demo", "big")
    payload = json.loads(proc.stdout)
    assert payload["truncated"] is True
    assert payload["ok"] is True
    assert "error" not in payload
    assert payload["result"]["content"], "result 被整体丢掉了"
    assert len(payload["result"]["content"][0]["text"]) > 1000
    assert len(proc.stdout) <= 8192 + 256


# ------------------------------------------------------------------ S8/S9 原子写与权限


def test_definition_files_are_private_and_leave_no_temp(okdo_home):
    registry.add({"name": "tok", "command": "/bin/echo", "args": [],
                  "env": ["TOKEN=s3cret"]})
    path = okdo_home / "mcp" / "tok.json"
    assert stat.S_IMODE(path.stat().st_mode) == 0o600
    assert [p.name for p in path.parent.iterdir() if p.name.endswith(".tmp")] == []


def test_write_json_is_atomic_under_concurrency(okdo_home):
    import threading

    from okdokit import core

    target = okdo_home / "state" / "race.json"

    def hammer(tag):
        for i in range(40):
            core.write_json(target, {"tag": tag, "i": i, "pad": "x" * 2000})

    threads = [threading.Thread(target=hammer, args=(n,)) for n in range(3)]
    for t in threads:
        t.start()
    for t in threads:
        t.join()

    data = json.loads(target.read_text(encoding="utf-8"))
    assert data["tag"] in (0, 1, 2)
    assert [p.name for p in target.parent.iterdir() if p.name.endswith(".tmp")] == []