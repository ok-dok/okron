"""okron.cli — okron 命令行入口。

三件事绑在一起：
    何时跑（schedule） + 该不该跑（gate，$0） + 谁来跑（agent harness）
"""

from __future__ import annotations

import argparse
import asyncio
import json
import os
import sys
import time

from . import __version__
from . import agents as agents_mod
from . import core
from . import gate as gate_mod
from . import jobs as jobs_mod
from . import mcp as mcp_mod

VERSION = __version__


# ---------------------------------------------------------------- gate 命令


def cmd_gate_run(args) -> int:
    verdict = gate_mod.evaluate_gate(args.gate)
    return gate_mod.emit(verdict, args.protocol)


def cmd_gate_check(args) -> int:
    gate = gate_mod.resolve_gate(args.gate)
    st = gate_mod.load_gate_state(args.gate)
    verdict = gate_mod.decide(args.gate, gate, st)
    print(f"gate        : {args.gate}")
    print(f"decision    : {verdict['decision']}")
    print(f"reason      : {verdict.get('reason', '')}")
    print(f"source      : {verdict.get('source', '')}")
    print(f"duration    : {verdict.get('ms', 0)} ms")
    print(f"skips-so-far: {st.get('consecutive_skips', 0)}")
    print(f"errors-so-far: {st.get('consecutive_errors', 0)}")
    if verdict.get("error"):
        print(f"error       : {verdict['error']}")
    body = gate_mod.format_context(verdict.get("context"))
    if body:
        print("context     :\n" + body)
    print("(dry run — no state or log written)")
    return 0


def cmd_status(args) -> int:
    home = core.home()
    files = [home / f"log.jsonl.{i}" for i in range(max(0, core.env_int("OKRON_LOG_BACKUPS", 3)), 0, -1)]
    files.append(home / "log.jsonl")
    files = [path for path in files if path.exists()]
    if not files:
        if getattr(args, "json", False):
            print(json.dumps({"gates": {}, "open_circuits": [], "alerts": []},
                             ensure_ascii=False, indent=1))
            return 0
        print(f"no log yet at {home / 'log.jsonl'}")
        return 0
    agg: dict[str, dict] = {}
    alerts: list[dict] = []
    for path in files:  # 旧 → 新，`last` 最终落在当前文件上
        for line in path.read_text(encoding="utf-8").splitlines():
            try:
                row = json.loads(line)
            except ValueError:
                continue
            if row.get("kind") == "alert":
                alerts.append(row)
                continue
            if row.get("kind") != "gate":
                continue
            gate_name = row.get("gate")
            if not isinstance(gate_name, str) or not gate_name:
                continue  # 截断/旧格式行：跳过，别让一行坏数据掀翻整个 status
            g = agg.setdefault(gate_name, {"run": 0, "skip": 0, "error": 0, "ms": 0, "last": ""})
            decision = row.get("decision")
            if decision in ("run", "skip"):
                g[decision] += 1
            else:
                g["error"] += 1
            if row.get("error"):
                g["error"] += 1
            try:
                g["ms"] += int(row.get("ms") or 0)
            except (TypeError, ValueError):
                pass
            g["last"] = str(row.get("ts") or g["last"])
    now = time.time()
    open_circuits = []
    for path in sorted((core.home() / "state").glob("*.json")):
        st = core.read_json(path, {}) or {}
        until = float(st.get("not_before") or 0)
        if until > now and int(st.get("consecutive_errors") or 0):
            open_circuits.append((path.stem, until, st.get("last_error") or ""))
    open_names = {name for name, _, _ in open_circuits}
    # circuit_open 告警已经在上面的“circuit open”块里展示；这里只保留历史告警，
    # 避免同一个门控在 status 输出里出现两次。
    recent_alerts = [
        row for row in alerts
        if not (row.get("code") == "circuit_open" and row.get("gate") in open_names)
    ][-5:]
    if getattr(args, "json", False):
        gates_out = {}
        for name, g in sorted(agg.items()):
            n = g["run"] + g["skip"]
            gates_out[name] = {
                "run": g["run"], "skip": g["skip"], "error": g["error"],
                "skip_rate": round(g["skip"] / n, 4) if n else None,
                "avg_ms": (g["ms"] // n) if n else None,
                "last": g["last"],
            }
        circuits_out = [
            {"gate": name, "retry_after": core.iso(until), "last_error": last_error}
            for name, until, last_error in open_circuits
        ]
        print(json.dumps({"gates": gates_out, "open_circuits": circuits_out,
                          "alerts": recent_alerts}, ensure_ascii=False, indent=1))
        return 0
    print(f"{'gate':28} {'run':>5} {'skip':>5} {'skip%':>6} {'err':>4} {'avg ms':>7}  last")
    for name, g in sorted(agg.items()):
        n = g["run"] + g["skip"]
        pct = f"{100 * g['skip'] / n:.0f}%" if n else "-"
        avg = f"{g['ms'] // n}" if n else "-"
        print(f"{name:28} {g['run']:5} {g['skip']:5} {pct:>6} {g['error']:4} {avg:>7}  {g['last']}")
    if open_circuits:
        print("\n⚠ circuit open (门控连续失败后已暂停):")
        for name, until, last_error in open_circuits:
            print(f"  {name:28} retry after {core.iso(until)}  {last_error[:80]}")
    if recent_alerts:
        print("\n最近告警（log.jsonl，最多 5 条）:")
        for row in recent_alerts:
            target = row.get("name") or row.get("gate") or row.get("server") or "-"
            detail = row.get("error") or row.get("message") or ""
            print(f"  {str(row.get('ts') or '-')[:19]}  {str(row.get('code') or '?'):32} "
                  f"{str(target):16} {str(detail)[:70]}")
    return 0


def cmd_commit(args) -> int:
    cleared = False
    if not gate_mod.gate_state_path(args.gate).exists():
        # 没有状态文件、门控脚本也不存在：这是拼错名字，不能凭空建状态。
        gate_mod.resolve_gate(args.gate)
    with core.file_lock(f"gate-{args.gate}"):
        st = gate_mod.load_gate_state(args.gate)
        if args.admit:
            st["last_admit_at"] = time.time()
            # 人工放行 = 我已经知道门控坏过：顺手把断路器合上，
            # 否则只能干等 not_before 到点（最长约 80 分钟）。
            cleared = bool(st.pop("not_before", None)) or bool(st.get("consecutive_errors"))
            st.pop("consecutive_errors", None)
            st.pop("last_error", None)
        if args.cursor is not None:
            st["cursor"] = args.cursor
        gate_mod.save_gate_state(args.gate, st)
    print(json.dumps({"committed": True, "gate": args.gate, "cursor": args.cursor,
                      "last_admit_at": core.iso(st.get("last_admit_at")),
                      "circuit_cleared": cleared}))
    return 0


# ---------------------------------------------------------------- agent


def cmd_agent(args) -> int:
    if args.agent_cmd == "list":
        specs = agents_mod.load_all()
        if not specs:
            print("no agents registered (okron agent add <name> --preset claude)")
            return 0
        print(f"{'name':16} {'protocol':8} {'command + args':56} mcp")
        for s in specs:
            line = (s["command"] + " " + " ".join(s.get("args", [])))[:56]
            mcp = s.get("mcp_hub") or s.get("mcp_target") or "-"
            print(f"{s['name']:16} {str(s.get('protocol') or 'cli'):8} {line:56} {mcp}")
        return 0
    if args.agent_cmd == "show":
        print(agents_mod.as_json(agents_mod.load(args.name)))
        return 0
    if args.agent_cmd == "remove":
        print("removed" if agents_mod.remove(args.name) else "not found")
        return 0
    if args.agent_cmd == "add":
        base = agents_mod.load_preset(args.preset) if args.preset else {"name": args.name}
        if base is None:
            raise SystemExit(f"okron: unknown preset {args.preset!r}")
        allow: list[str] = []
        if args.permission_allow is not None:
            allow.extend(args.permission_allow)
        if args.allow_tool is not None:
            allow.extend(f"tool:{item}" for item in args.allow_tool)
        if args.allow_command is not None:
            allow.extend(f"command:{item}" for item in args.allow_command)
        allow_specified = (args.permission_allow is not None or args.allow_tool is not None
                           or args.allow_command is not None)
        saved = agents_mod.add({
            "name": args.name or base.get("name"),
            "command": args.command or base.get("command"),
            "args": args.args if args.args is not None else base.get("args"),
            "prompt_mode": args.prompt_mode or base.get("prompt_mode"),
            "protocol": args.protocol or base.get("protocol"),
            "permission_mode": (args.permission_mode if args.permission_mode is not None
                                else base.get("permission_mode")),
            "permission_policy": (args.permission_policy if args.permission_policy is not None
                                  else base.get("permission_policy")),
            "permission_allow": allow if allow_specified else base.get("permission_allow"),
            "env": args.env, "cwd": args.cwd, "timeout_s": args.timeout,
            "mcp_target": args.mcp_target if args.mcp_target is not None else base.get("mcp_target"),
            "mcp_hub": args.mcp_hub,
            "description": args.description or base.get("description"),
        })
        print(f"agent {saved['name']} registered → {agents_mod.agent_path(saved['name'])}")
        return 0
    if args.agent_cmd == "test":
        spec = agents_mod.load(args.name)
        values = {k: f"<{k}>" for k in ("prompt", "job", "run_id", "mcp_config", "gate_context")}
        argv = [spec["command"]] + [agents_mod.expand(a, values) for a in spec.get("args", [])]
        print(json.dumps({"argv": argv, "protocol": spec.get("protocol") or "cli",
                          "prompt_mode": spec.get("prompt_mode"),
                          "permission_mode": spec.get("permission_mode"),
                          "permission_policy": spec.get("permission_policy"),
                          "permission_allow": spec.get("permission_allow") or [],
                          "mcp_hub": spec.get("mcp_hub"),
                          "timeout_s": spec.get("timeout_s"),
                          "mcp_target": spec.get("mcp_target")}, ensure_ascii=False, indent=1))
        if args.exec:
            res = agents_mod.spawn(spec, args.prompt or "ping")
            keys = ("status", "exit", "ms", "stdout", "stderr", "protocol",
                    "session_id", "stop_reason")
            print(json.dumps({k: res.get(k) for k in keys}, ensure_ascii=False, indent=1))
        return 0
    raise SystemExit("okron: agent needs a subcommand")


# ---------------------------------------------------------------- mcp


def cmd_mcp(args) -> int:
    if args.mcp_cmd == "list":
        specs = mcp_mod.load_all()
        if not specs:
            print("no mcp servers registered (okron mcp add <name> --command ...)")
            return 0
        print(f"{'name':20} {'transport':10} {'target':40} ro")
        for s in specs:
            target = s.get("url") or f"{s.get('command')} {' '.join(s.get('args') or [])}"
            print(f"{s['name']:20} {s['transport']:10} {target[:40]:40} "
                  f"{'yes' if s.get('read_only') else 'no'}")
        return 0
    if args.mcp_cmd == "remove":
        print("removed" if mcp_mod.remove(args.name) else "not found")
        return 0
    if args.mcp_cmd == "add":
        saved = mcp_mod.add({
            "name": args.name, "command": args.command, "args": args.args,
            "url": args.url, "transport": args.transport, "env": args.env,
            "headers": args.header, "read_only": not args.read_write,
            "description": args.description,
        })
        print(f"mcp {saved['name']} registered ({saved['transport']})")
        return 0
    if args.mcp_cmd == "serve":
        try:
            from . import hub
            asyncio.run(hub.serve(args.profile))
        except ImportError as exc:
            print(f"okron: MCP SDK not installed — pip install 'okron[hub]' ({exc})",
                  file=sys.stderr)
            return 2
        except KeyboardInterrupt:
            return 0
        return 0
    if args.mcp_cmd == "export":
        print("okron: `mcp export` is deprecated and will be removed after v1; "
              "point clients at `okron mcp serve` instead.", file=sys.stderr)
        text = mcp_mod.export(args.target, only_readonly=args.read_only)
        if args.write:
            path = mcp_mod.write_generated(args.target, only_readonly=args.read_only)
            print(f"# written to {path}")
        sys.stdout.write(text if text.endswith("\n") else text + "\n")
        return 0
    raise SystemExit("okron: mcp needs a subcommand")


# ---------------------------------------------------------------- job


def cmd_job(args) -> int:
    if args.job_cmd == "list":
        jobs = jobs_mod.load_all()
        if not jobs:
            print("no jobs registered (okron job add ...)")
            return 0
        for job in jobs:
            print(jobs_mod.summary(job))
        return 0
    if args.job_cmd == "show":
        print(jobs_mod.as_json(jobs_mod.load(args.name)))
        return 0
    if args.job_cmd == "remove":
        print("removed" if jobs_mod.remove(args.name) else "not found")
        return 0
    if args.job_cmd in ("pause", "resume"):
        spec = jobs_mod.set_enabled(args.name, args.job_cmd == "resume")
        print(f"{spec['name']} {'enabled' if spec['enabled'] else 'paused'}")
        return 0
    if args.job_cmd == "add":
        try:
            saved = jobs_mod.add({
                "name": args.name, "schedule": args.schedule, "gate": args.gate,
                "after_agent": args.after_agent, "webhook_source": args.webhook_source,
                "agent": args.agent, "prompt": args.prompt, "timeout_s": args.timeout,
                "notify_command": args.notify_cmd, "allow_write": args.allow_write,
            })
        except (ValueError, TypeError) as exc:
            print(f"okron: invalid job: {exc}", file=sys.stderr)
            return 2
        print(f"job {saved['name']} registered ({(saved['schedule'] or {}).get('raw')})")
        return 0
    if args.job_cmd == "run":
        job = jobs_mod.load(args.name)
        rec = jobs_mod.run_job_locked(job, force=args.force)
        if rec is None:
            print(f"job {job['name']} is already running (locked); nothing started")
            return 1
        print(json.dumps({k: rec.get(k) for k in ("run_id", "status", "exit", "ms", "gate")},
                         ensure_ascii=False, indent=1))
        if rec.get("stdout_tail"):
            print("--- stdout ---\n" + rec["stdout_tail"][-2000:])
        if rec.get("stderr_tail"):
            print("--- stderr ---\n" + rec["stderr_tail"][-1000:])
        return 0 if rec.get("status") in ("ok", "skipped") else 1
    if args.job_cmd == "logs":
        if args.limit < 1:
            print("okron: --limit must be >= 1", file=sys.stderr)
            return 2
        rows = jobs_mod.recent_runs(args.name, limit=args.limit)
        if not rows:
            print("no runs yet")
            return 0
        for rec in rows:
            gate = (rec.get("gate") or {}).get("decision", "-")
            print(f"{rec.get('run_id', '?'):34} {rec.get('status', '?'):8} gate={gate:5} "
                  f"exit={rec.get('exit')} {rec.get('ms', 0)}ms")
        return 0
    raise SystemExit("okron: job needs a subcommand")


# ---------------------------------------------------------------- 其它


def cmd_call(args) -> int:
    from . import call as call_mod
    if args.timeout is not None and args.timeout <= 0:
        print("okron: --timeout must be > 0", file=sys.stderr)
        return 2
    return call_mod.main(args.server, args.tool, args.args, args.allow_write, args.timeout)


def cmd_tick(args) -> int:
    from datetime import datetime
    now = datetime.fromisoformat(args.now) if args.now else None
    done = jobs_mod.tick(now=now)
    if args.quiet:
        return 0
    for rec in done:
        print(f"{rec['job']}: {rec['status']} ({(rec.get('gate') or {}).get('decision', '-')})")
    if not done:
        print("no due jobs")
    return 0


def cmd_webhook(args) -> int:
    import sqlite3
    from . import webhook

    try:
        if args.webhook_cmd == "init":
            print(f"webhook key: {webhook.init_key(args.job)}")
        elif args.webhook_cmd == "events":
            if args.limit < 1:
                raise ValueError("--limit must be >= 1")
            rows = webhook.open_queue().recent(args.job, args.limit)
            print(json.dumps(rows, ensure_ascii=False, indent=1))
        elif args.webhook_cmd == "prune":
            result = webhook.open_queue().prune(keep=args.keep, job=args.job, dry_run=args.dry_run)
            print(json.dumps(result, ensure_ascii=False, indent=1))
        else:
            webhook.serve(args.port, args.workers, args.secret_file)
    except (OSError, ValueError, sqlite3.Error) as exc:
        print(f"okron: {exc}", file=sys.stderr)
        return 2
    return 0


def cmd_runs(args) -> int:
    if args.keep < 0:
        print("okron: --keep must be >= 0", file=sys.stderr)
        return 2
    result = jobs_mod.prune_runs(keep=args.keep, job=args.job, dry_run=args.dry_run)
    print(json.dumps(result, ensure_ascii=False, indent=1))
    return 0


def cmd_init(args) -> int:
    core.ensure_dirs()
    print(f"home: {core.home()}")
    for sub in sorted(p.name for p in core.home().iterdir() if p.is_dir()):
        print(f"  {sub}/")
    return 0


def cmd_doctor(args) -> int:
    core.ensure_dirs()
    print(f"okron  : {VERSION}")
    print(f"home    : {core.home()}")
    print(f"python  : {sys.version.split()[0]} ({sys.executable})")
    print(f"gates   : {', '.join(str(p) for p in core.gate_dirs())}")
    print(f"agents  : {len(agents_mod.load_all())}")
    print(f"mcp     : {len(mcp_mod.load_all())}")
    print(f"jobs    : {len(jobs_mod.load_all())}")

    probe = core.home() / ".doctor-write"
    try:
        probe.write_text("ok", encoding="utf-8")
        probe.unlink()
        print("writable: yes")
    except OSError as exc:
        print(f"writable: NO — {exc}")

    secret_files = [p for p in sorted((core.home() / "secrets").glob("*"))
                    if p.is_file() and not p.name.startswith(".")]
    loose = []
    for path in secret_files:
        try:
            if path.stat().st_mode & 0o077:
                loose.append(path.name)
        except OSError:
            pass
    if loose:
        print(f"secrets : ⚠ world/group-readable: {', '.join(loose)} (chmod 600)")
    else:
        print(f"secrets : {'ok' if secret_files else 'none'}")

    try:
        from importlib.metadata import version as _pkg_version
        import mcp as _mcp_sdk  # noqa: F401  只检查可导入
        print(f"hub sdk : mcp {_pkg_version('mcp')}")
    except ImportError:
        print("hub sdk : missing — okron call/serve need pip install 'okron[hub]'")

    tick_log = core.home() / "tick.log"
    if tick_log.exists():
        age = int(time.time() - tick_log.stat().st_mtime)
        suffix = " ⚠ looks stopped" if age > 300 else ""
        print(f"timer   : last tick {age}s ago{suffix}")
    else:
        print("timer   : no tick.log (not scheduled yet)")

    from . import webhook as webhook_mod
    print(f"webhook : {webhook_mod.doctor_summary()}")

    defects = list((core.home() / "state" / "defects").glob("*/*.json"))
    if defects:
        print(f"defects : ⚠ {len(defects)} invalid definition(s) — see *_invalid alerts in log.jsonl")
    return 0


# ---------------------------------------------------------------- parser


def build_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(prog="okron", description="定时任务先过闸，再唤起 Agent")
    ap.add_argument("--home", help="state dir (default ~/.okron)")
    ap.add_argument("--version", action="version", version=f"okron {VERSION}")
    sub = ap.add_subparsers(dest="cmd", required=True)

    p = sub.add_parser("run", help="evaluate a gate and emit the scheduler protocol")
    p.add_argument("gate")
    p.add_argument("-p", "--protocol", choices=gate_mod.PROTOCOLS,
                   default=core.env_value("OKRON_PROTOCOL", "hermes"),
                   help="hermes: wakeAgent JSON; exit: 0=run/10=skip; json: raw verdict")
    p.set_defaults(func=cmd_gate_run)

    p = sub.add_parser("check", help="dry-run a gate (no state, no log)")
    p.add_argument("gate")
    p.set_defaults(func=cmd_gate_check)

    p = sub.add_parser("status", help="gate skip-rate table")
    p.add_argument("--json", action="store_true", help="emit structured JSON")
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
    q.add_argument("--preset", choices=sorted(agents_mod.PRESETS))
    q.add_argument("--command")
    q.add_argument("--args", action="append")
    q.add_argument("--prompt-mode", choices=("argv", "stdin"))
    q.add_argument("--protocol", choices=("cli", "acp"))
    q.add_argument("--permission-mode", help="ACP session/set_mode (provider-specific)")
    q.add_argument("--permission-policy", choices=("read", "write", "auto", "bypass"))
    q.add_argument("--permission-allow", action="append", metavar="PATTERN",
                   help="ACP allowlist: kind:<glob>, tool:<glob>, command:<glob>, or <glob>")
    q.add_argument("--allow-tool", action="append", metavar="GLOB",
                   help="shorthand for --permission-allow tool:GLOB")
    q.add_argument("--allow-command", action="append", metavar="GLOB",
                   help="shorthand for --permission-allow command:GLOB")
    q.add_argument("--env", action="append", default=[])
    q.add_argument("--cwd")
    q.add_argument("--timeout", type=int)
    q.add_argument("--mcp-target", choices=("claude", "codex", "hermes", ""))
    q.add_argument("--mcp-hub", choices=("gate", "agent"),
                   help="attach the local okron MCP hub to ACP sessions with this profile")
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
    q.add_argument("--transport", choices=("stdio", "http"))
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
    q.add_argument("--target", choices=sorted(mcp_mod.EXPORTERS), required=True)
    q.add_argument("--write", action="store_true")
    q.add_argument("--read-only", action="store_true", help="only servers marked read-only")
    q.set_defaults(func=cmd_mcp)
    q = m.add_parser("serve")
    q.add_argument("--profile", choices=("agent", "gate"), default="agent",
                   help="gate: 只暴露 read_only server 的工具")
    q.set_defaults(func=cmd_mcp)

    p = sub.add_parser("job", help="manage scheduled jobs")
    j = p.add_subparsers(dest="job_cmd", required=True)
    q = j.add_parser("add")
    q.add_argument("name")
    q.add_argument("--schedule", required=True, help="'*/30 * * * *', 'every 30m' or 'webhook'")
    q.add_argument("--after-agent", choices=jobs_mod.AFTER_AGENT_POLICIES,
                   help="webhook delivery policy (default: queue, replace requires ACP)")
    q.add_argument("--webhook-source", choices=jobs_mod.WEBHOOK_SOURCES,
                   help="webhook signature format (default: okron)")
    q.add_argument("--gate")
    q.add_argument("--agent")
    q.add_argument("--prompt", required=True)
    q.add_argument("--timeout", type=int)
    q.add_argument("--notify-cmd")
    q.add_argument("--allow-write", action="store_true",
                   help="allow this job's gate to call write tools (still needs --allow-write per call)")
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

    p = sub.add_parser("call", help="call one MCP tool once (for gate scripts; read-only by default)")
    p.add_argument("server")
    p.add_argument("tool")
    p.add_argument("--args", help="JSON object passed as tool arguments")
    p.add_argument("--allow-write", action="store_true",
                   help="allow calling a read-write server (job must also opt in)")
    p.add_argument("--timeout", type=float, help="seconds (default 20)")
    p.set_defaults(func=cmd_call)

    p = sub.add_parser("webhook", help="receive signed events on loopback")
    hooks = p.add_subparsers(dest="webhook_cmd", required=True)
    q = hooks.add_parser("init", help="create a private signing key if absent")
    q.add_argument("--job", help="create a per-job key ($OKRON_HOME/secrets/webhook-<job>.key)")
    q = hooks.add_parser("serve", help="listen on 127.0.0.1 and dispatch pending events")
    q.add_argument("--port", type=int, default=8787)
    q.add_argument("--workers", type=int, default=4)
    q.add_argument("--secret-file", help="default: $OKRON_HOME/secrets/webhook.key")
    q = hooks.add_parser("events", help="list recent deliveries without request bodies")
    q.add_argument("--job")
    q.add_argument("--limit", type=int, default=20)
    q = hooks.add_parser("prune", help="keep only the newest N terminal events per job")
    q.add_argument("--keep", type=int, default=500)
    q.add_argument("--job", help="only prune one job")
    q.add_argument("--dry-run", action="store_true")
    p.set_defaults(func=cmd_webhook)

    p = sub.add_parser("tick", help="run due jobs (call every minute from system cron)")
    p.add_argument("--now", help="ISO time for testing")
    p.add_argument("--quiet", action="store_true", help="say nothing when no job was due")
    p.set_defaults(func=cmd_tick)

    p = sub.add_parser("runs", help="manage run records")
    r = p.add_subparsers(dest="runs_cmd", required=True)
    q = r.add_parser("prune", help="keep only the newest N records per job")
    q.add_argument("--keep", type=int, default=50)
    q.add_argument("--job", help="only prune one job")
    q.add_argument("--dry-run", action="store_true")
    q.set_defaults(func=cmd_runs)

    p = sub.add_parser("init", help="create the state tree")
    p.set_defaults(func=cmd_init)

    p = sub.add_parser("doctor", help="show paths and counts")
    p.set_defaults(func=cmd_doctor)
    return ap


def main(argv: list[str] | None = None) -> int:
    argv = list(sys.argv[1:] if argv is None else argv)
    args = build_parser().parse_args(argv)
    if getattr(args, "home", None):
        # 只认全局位置（子命令之前）的 --home；不再扫描任意 token，
        # 否则 `--prompt "--home"` 会把提示词当成状态目录。
        # 同时写三个名字：home() 优先读 OKRON_HOME，旧脚本仍读 OKCRON_HOME / OKDO_HOME。
        for key in ("OKRON_HOME", "OKCRON_HOME", "OKDO_HOME"):
            os.environ[key] = args.home
    return args.func(args)


if __name__ == "__main__":
    sys.exit(main())
