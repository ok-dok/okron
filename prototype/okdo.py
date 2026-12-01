#!/usr/bin/env python3
"""okdo — 外部 Agent 的统一编排层（GATE/1）。

三件事绑在一起：
    何时跑（schedule） + 该不该跑（gate，$0） + 谁来跑（agent harness）

子命令：
  run/check/status/commit       门控引擎
  agent add|list|show|remove    注册/移除可触发的 Agent Harness
  mcp   add|list|remove|export  统一管理 MCP server 定义并导出给各 Agent
  job   add|list|show|run|...   定时任务
  tick                          处理到期任务（系统 cron 每分钟调一次）
"""

from __future__ import annotations

import argparse
import json
import os
import sys
from pathlib import Path

# --home 必须在 import 前生效（模块级常量）
for _i, _arg in enumerate(sys.argv):
    if _arg == "--home" and _i + 1 < len(sys.argv):
        os.environ["OKDO_HOME"] = sys.argv[_i + 1]
    elif _arg.startswith("--home="):
        os.environ["OKDO_HOME"] = _arg.split("=", 1)[1]

sys.path.insert(0, str(Path(__file__).resolve().parent))

import okagents  # noqa: E402
import okcore  # noqa: E402
import okjobs  # noqa: E402
import okmcp  # noqa: E402
from okcore import OKDO_HOME  # noqa: E402

VERSION = "0.2.0"


# ---------------------------------------------------------------- gate 命令

def cmd_gate_run(args) -> int:
    verdict = okcore.evaluate_gate(args.gate)
    return okcore.emit(verdict, args.protocol)


def cmd_gate_check(args) -> int:
    gate = okcore.resolve_gate(args.gate)
    st = okcore.load_gate_state(args.gate)
    verdict = okcore.decide(args.gate, gate, st)
    print(f"gate        : {args.gate}")
    print(f"decision    : {verdict['decision']}")
    print(f"reason      : {verdict.get('reason', '')}")
    print(f"source      : {verdict.get('source', '')}")
    print(f"duration    : {verdict.get('ms', 0)} ms")
    print(f"skips-so-far: {st.get('consecutive_skips', 0)}")
    if verdict.get("error"):
        print(f"error       : {verdict['error']}")
    body = okcore.format_context(verdict.get("context"))
    if body:
        print("context     :\n" + body)
    print("(dry run — no state or log written)")
    return 0


def cmd_status(args) -> int:
    path = OKDO_HOME / "log.jsonl"
    if not path.exists():
        print(f"no log yet at {path}")
        return 0
    agg: dict[str, dict] = {}
    for line in path.read_text(encoding="utf-8").splitlines():
        try:
            row = json.loads(line)
        except ValueError:
            continue
        if row.get("kind") != "gate":
            continue
        g = agg.setdefault(row["gate"], {"run": 0, "skip": 0, "error": 0, "ms": 0, "last": ""})
        g[row["decision"]] = g.get(row["decision"], 0) + 1
        if row.get("error"):
            g["error"] += 1
        g["ms"] += int(row.get("ms") or 0)
        g["last"] = row.get("ts", "")
    print(f"{'gate':28} {'run':>5} {'skip':>5} {'skip%':>6} {'err':>4} {'avg ms':>7}  last")
    for name, g in sorted(agg.items()):
        n = g["run"] + g["skip"]
        pct = f"{100 * g['skip'] / n:.0f}%" if n else "-"
        avg = f"{g['ms'] // n}" if n else "-"
        print(f"{name:28} {g['run']:5} {g['skip']:5} {pct:>6} {g['error']:4} {avg:>7}  {g['last']}")
    return 0


def cmd_commit(args) -> int:
    import time as _t
    st = okcore.load_gate_state(args.gate)
    if args.admit:
        st["last_admit_at"] = _t.time()
    if args.cursor is not None:
        st["cursor"] = args.cursor
    okcore.save_gate_state(args.gate, st)
    print(json.dumps({"committed": True, "gate": args.gate, "cursor": args.cursor,
                      "last_admit_at": okcore.iso(st.get("last_admit_at"))}))
    return 0


# ---------------------------------------------------------------- agent

def cmd_agent(args) -> int:
    if args.agent_cmd == "list":
        specs = okagents.load_all()
        if not specs:
            print("no agents registered (okdo agent add <name> --preset claude)")
            return 0
        print(f"{'name':16} {'command + args':60} mcp")
        for s in specs:
            line = (s["command"] + " " + " ".join(s.get("args", [])))[:60]
            print(f"{s['name']:16} {line:60} {s.get('mcp_target') or '-'}")
        return 0
    if args.agent_cmd == "show":
        print(okagents.as_json(okagents.load(args.name)))
        return 0
    if args.agent_cmd == "remove":
        print("removed" if okagents.remove(args.name) else "not found")
        return 0
    if args.agent_cmd == "add":
        base = okagents.load_preset(args.preset) if args.preset else {"name": args.name}
        if base is None:
            raise SystemExit(f"okdo: unknown preset {args.preset!r}")
        saved = okagents.add({
            "name": args.name or base.get("name"),
            "command": args.command or base.get("command"),
            "args": args.args if args.args is not None else base.get("args"),
            "prompt_mode": args.prompt_mode or base.get("prompt_mode"),
            "env": args.env, "cwd": args.cwd, "timeout_s": args.timeout,
            "mcp_target": args.mcp_target if args.mcp_target is not None else base.get("mcp_target"),
            "description": args.description or base.get("description"),
        })
        print(f"agent {saved['name']} registered → {okagents.agent_path(saved['name'])}")
        return 0
    if args.agent_cmd == "test":
        spec = okagents.load(args.name)
        values = {k: f"<{k}>" for k in ("prompt", "job", "run_id", "mcp_config", "gate_context")}
        argv = [spec["command"]] + [okagents.expand(a, values) for a in spec.get("args", [])]
        print(json.dumps({"argv": argv, "prompt_mode": spec.get("prompt_mode"),
                          "timeout_s": spec.get("timeout_s"),
                          "mcp_target": spec.get("mcp_target")}, ensure_ascii=False, indent=1))
        if args.exec:
            res = okagents.spawn(spec, args.prompt or "ping")
            print(json.dumps({k: res[k] for k in ("status", "exit", "ms", "stdout", "stderr")},
                             ensure_ascii=False, indent=1))
        return 0
    raise SystemExit("okdo: agent needs a subcommand")


# ---------------------------------------------------------------- mcp

def cmd_mcp(args) -> int:
    if args.mcp_cmd == "list":
        specs = okmcp.load_all()
        if not specs:
            print("no mcp servers registered (okdo mcp add <name> --command ...)")
            return 0
        print(f"{'name':20} {'transport':10} {'target':40} ro")
        for s in specs:
            target = s.get("url") or f"{s.get('command')} {' '.join(s.get('args') or [])}"
            print(f"{s['name']:20} {s['transport']:10} {target[:40]:40} "
                  f"{'yes' if s.get('read_only') else 'no'}")
        return 0
    if args.mcp_cmd == "remove":
        print("removed" if okmcp.remove(args.name) else "not found")
        return 0
    if args.mcp_cmd == "add":
        saved = okmcp.add({
            "name": args.name, "command": args.command, "args": args.args,
            "url": args.url, "transport": args.transport, "env": args.env,
            "headers": args.header, "read_only": not args.read_write,
            "description": args.description,
        })
        print(f"mcp {saved['name']} registered ({saved['transport']})")
        return 0
    if args.mcp_cmd == "export":
        text = okmcp.export(args.target, only_readonly=args.read_only)
        if args.write:
            path = okmcp.write_generated(args.target, only_readonly=args.read_only)
            print(f"# written to {path}")
        sys.stdout.write(text if text.endswith("\n") else text + "\n")
        return 0
    raise SystemExit("okdo: mcp needs a subcommand")


# ---------------------------------------------------------------- job

def cmd_job(args) -> int:
    if args.job_cmd == "list":
        jobs = okjobs.load_all()
        if not jobs:
            print("no jobs registered (okdo job add ...)")
            return 0
        for job in jobs:
            print(okjobs.summary(job))
        return 0
    if args.job_cmd == "show":
        print(okjobs.as_json(okjobs.load(args.name)))
        return 0
    if args.job_cmd == "remove":
        print("removed" if okjobs.remove(args.name) else "not found")
        return 0
    if args.job_cmd in ("pause", "resume"):
        spec = okjobs.set_enabled(args.name, args.job_cmd == "resume")
        print(f"{spec['name']} {'enabled' if spec['enabled'] else 'paused'}")
        return 0
    if args.job_cmd == "add":
        saved = okjobs.add({
            "name": args.name, "schedule": args.schedule, "gate": args.gate,
            "agent": args.agent, "prompt": args.prompt, "timeout_s": args.timeout,
            "notify_command": args.notify_cmd,
        })
        print(f"job {saved['name']} registered ({(saved['schedule'] or {}).get('raw')})")
        return 0
    if args.job_cmd == "run":
        job = okjobs.load(args.name)
        rec = okjobs.run_job(job, force=args.force)
        print(json.dumps({k: rec.get(k) for k in ("run_id", "status", "exit", "ms", "gate")},
                         ensure_ascii=False, indent=1))
        if rec.get("stdout_tail"):
            print("--- stdout ---\n" + rec["stdout_tail"][-2000:])
        if rec.get("stderr_tail"):
            print("--- stderr ---\n" + rec["stderr_tail"][-1000:])
        return 0 if rec.get("status") in ("ok", "skipped") else 1
    if args.job_cmd == "logs":
        rows = okjobs.recent_runs(args.name, limit=args.limit)
        if not rows:
            print("no runs yet")
            return 0
        for rec in rows:
            gate = (rec.get("gate") or {}).get("decision", "-")
            print(f"{rec.get('run_id','?'):34} {rec.get('status','?'):8} gate={gate:5} "
                  f"exit={rec.get('exit')} {rec.get('ms',0)}ms")
        return 0
    raise SystemExit("okdo: job needs a subcommand")


# ---------------------------------------------------------------- 其它

def cmd_tick(args) -> int:
    from datetime import datetime
    now = datetime.fromisoformat(args.now) if args.now else None
    done = okjobs.tick(now=now)
    for rec in done:
        print(f"{rec['job']}: {rec['status']} ({(rec.get('gate') or {}).get('decision', '-')})")
    if not done:
        print("no due jobs")
    return 0


def cmd_init(args) -> int:
    okcore.ensure_dirs()
    print(f"home: {OKDO_HOME}")
    for sub in sorted(p.name for p in OKDO_HOME.iterdir() if p.is_dir()):
        print(f"  {sub}/")
    return 0


def cmd_doctor(args) -> int:
    okcore.ensure_dirs()
    print(f"okdo    : {VERSION}")
    print(f"home    : {OKDO_HOME}")
    print(f"python  : {sys.version.split()[0]} ({sys.executable})")
    print(f"gates   : {', '.join(str(p) for p in okcore.GATE_DIRS)}")
    print(f"agents  : {len(okagents.load_all())}")
    print(f"mcp     : {len(okmcp.load_all())}")
    print(f"jobs    : {len(okjobs.load_all())}")
    return 0


# ---------------------------------------------------------------- parser

def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="okdo", description="外部 Agent 的统一编排层")
    ap.add_argument("--home", help="state dir (default ~/.okdokit)")
    ap.add_argument("--version", action="version", version=f"okdo {VERSION}")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("run", help="evaluate a gate and emit the scheduler protocol")
    p.add_argument("gate")
    p.add_argument("-p", "--protocol", choices=okcore.PROTOCOLS,
                   default=os.environ.get("OKDO_PROTOCOL", "hermes"),
                   help="hermes: wakeAgent JSON; exit: 0=run/10=skip; json: raw verdict")
    p.set_defaults(func=cmd_gate_run)

    p = sub.add_parser("check", help="dry-run a gate (no state, no log)")
    p.add_argument("gate")
    p.set_defaults(func=cmd_gate_check)

    p = sub.add_parser("status", help="gate skip-rate table")
    p.set_defaults(func=cmd_status)

    p = sub.add_parser("commit", help="set a gate watermark manually")
    p.add_argument("gate")
    p.add_argument("--cursor")
    p.add_argument("--admit", action="store_true")
    p.set_defaults(func=cmd_commit)

    p = sub.add_parser("agent", help="manage agent harnesses")
    a = p.add_subparsers(dest="agent_cmd", required=True)
    q = a.add_parser("add")
    q.add_argument("name")
    q.add_argument("--preset", choices=sorted(okagents.PRESETS))
    q.add_argument("--command")
    q.add_argument("--args", action="append")
    q.add_argument("--prompt-mode", choices=("argv", "stdin"))
    q.add_argument("--env", action="append", default=[])
    q.add_argument("--cwd")
    q.add_argument("--timeout", type=int)
    q.add_argument("--mcp-target", choices=("claude", "codex", "hermes", ""))
    q.add_argument("--description")
    q.set_defaults(func=cmd_agent)
    for name in ("list", "show", "remove", "test"):
        q = a.add_parser(name)
        if name != "list":
            q.add_argument("name")
        if name == "test":
            q.add_argument("--exec", action="store_true")
            q.add_argument("--prompt")
        q.set_defaults(func=cmd_agent)

    p = sub.add_parser("mcp", help="manage MCP server definitions")
    m = p.add_subparsers(dest="mcp_cmd", required=True)
    q = m.add_parser("add")
    q.add_argument("name")
    q.add_argument("--command")
    q.add_argument("--args", action="append")
    q.add_argument("--url")
    q.add_argument("--transport", choices=("stdio", "http", "sse"))
    q.add_argument("--env", action="append", default=[])
    q.add_argument("--header", action="append", default=[])
    q.add_argument("--read-write", action="store_true", help="not read-only (gates should avoid)")
    q.add_argument("--description")
    q.set_defaults(func=cmd_mcp)
    for name in ("list", "remove"):
        q = m.add_parser(name)
        if name == "remove":
            q.add_argument("name")
        q.set_defaults(func=cmd_mcp)
    q = m.add_parser("export")
    q.add_argument("--target", choices=sorted(okmcp.EXPORTERS), required=True)
    q.add_argument("--write", action="store_true")
    q.add_argument("--read-only", action="store_true", help="only servers marked read-only")
    q.set_defaults(func=cmd_mcp)

    p = sub.add_parser("job", help="manage scheduled jobs")
    j = p.add_subparsers(dest="job_cmd", required=True)
    q = j.add_parser("add")
    q.add_argument("name")
    q.add_argument("--schedule", required=True, help="'*/30 * * * *' or 'every 30m'")
    q.add_argument("--gate")
    q.add_argument("--agent")
    q.add_argument("--prompt", required=True)
    q.add_argument("--timeout", type=int)
    q.add_argument("--notify-cmd")
    q.set_defaults(func=cmd_job)
    for name in ("list", "show", "remove", "pause", "resume", "run"):
        q = j.add_parser(name)
        if name != "list":
            q.add_argument("name")
        if name == "run":
            q.add_argument("--force", action="store_true", help="run even if the gate says skip")
        q.set_defaults(func=cmd_job)
    q = j.add_parser("logs")
    q.add_argument("name", nargs="?")
    q.add_argument("--limit", type=int, default=10)
    q.set_defaults(func=cmd_job)

    p = sub.add_parser("tick", help="run due jobs (call every minute from system cron)")
    p.add_argument("--now", help="ISO time for testing")
    p.set_defaults(func=cmd_tick)

    p = sub.add_parser("init", help="create the state tree")
    p.set_defaults(func=cmd_init)

    p = sub.add_parser("doctor", help="show paths and counts")
    p.set_defaults(func=cmd_doctor)
    return ap


def main() -> int:
    args = build_parser().parse_args()
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())