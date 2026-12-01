"""判定引擎：失败策略、跳过预算、退避、水位线。"""

import json
import time

import pytest

from okdokit import cli, gate

SKIP_BODY = """#!/usr/bin/env python3
import json
print(json.dumps({"v": 1, "decision": "skip", "reason": "nothing"}))
"""
RUN_BODY = """#!/usr/bin/env python3
import json
print(json.dumps({"v": 1, "decision": "run", "context": {"k": "v"}}))
"""
CRASH_BODY = """#!/usr/bin/env python3
raise SystemExit(3)
"""
SILENT_BODY = """#!/usr/bin/env python3
pass
"""
EXIT10_BODY = """#!/usr/bin/env python3
raise SystemExit(10)
"""


def make_gate(root, name, body):
    path = root / f"{name}.py"
    path.write_text(body, encoding="utf-8")
    path.chmod(0o755)
    return path


def test_crash_fails_open_by_default(okdo_home, scripts_dir):
    path = make_gate(scripts_dir, "crash", CRASH_BODY)
    verdict = gate.decide("crash", path, {})
    assert verdict["decision"] == "run"
    assert verdict["source"] == "error"


def test_crash_fails_closed_when_configured(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_ON_ERROR", "closed")
    path = make_gate(scripts_dir, "crash", CRASH_BODY)
    verdict = gate.decide("crash", path, {})
    assert verdict["decision"] == "skip"
    assert "fail-closed" in verdict["reason"]


def test_skip_budget_forces_run(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_MAX_SKIPS", "6")
    path = make_gate(scripts_dir, "quiet", SKIP_BODY)
    verdict = gate.decide("quiet", path, {"consecutive_skips": 6})
    assert verdict["decision"] == "run"
    assert verdict["source"] == "budget"
    assert "6" in verdict["reason"]


def test_silent_success_counts_as_no_work(okdo_home, scripts_dir):
    path = make_gate(scripts_dir, "silent", SILENT_BODY)
    assert gate.decide("silent", path, {})["decision"] == "skip"


def test_exit_10_without_output_counts_as_no_work(okdo_home, scripts_dir):
    path = make_gate(scripts_dir, "ten", EXIT10_BODY)
    verdict = gate.decide("ten", path, {})
    assert verdict["decision"] == "skip"
    assert "exit 10" in verdict["reason"]


def test_backoff_skips_without_running_script(okdo_home, scripts_dir):
    marker = scripts_dir / "ran"
    body = f"""#!/usr/bin/env python3
open({str(marker)!r}, "w").write("x")
print('{{"decision":"run"}}')
"""
    path = make_gate(scripts_dir, "backoff", body)
    verdict = gate.decide("backoff", path, {"not_before": time.time() + 60})
    assert verdict["decision"] == "skip"
    assert verdict["source"] == "backoff"
    assert not marker.exists()


def test_watermark_advances_only_on_run(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    make_gate(scripts_dir, "flip", RUN_BODY)
    gate.evaluate_gate("flip")
    st = gate.load_gate_state("flip")
    admitted = st["last_admit_at"]
    assert admitted > 0

    make_gate(scripts_dir, "flip", SKIP_BODY)
    gate.evaluate_gate("flip")
    st = gate.load_gate_state("flip")
    assert st["last_admit_at"] == admitted
    assert st["consecutive_skips"] == 1


def test_check_is_a_dry_run(okdo_home, scripts_dir, monkeypatch, capsys):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    make_gate(scripts_dir, "dry", RUN_BODY)
    assert cli.main(["check", "dry"]) == 0
    assert "decision    : run" in capsys.readouterr().out
    assert not (okdo_home / "state" / "dry.json").exists()
    assert not (okdo_home / "log.jsonl").exists()


def test_unknown_gate_is_a_clear_error(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    with pytest.raises(SystemExit) as exc:
        gate.resolve_gate("ghost")
    assert "no gate" in str(exc.value)


def test_illegal_gate_name_rejected(okdo_home, scripts_dir, monkeypatch):
    monkeypatch.setenv("OKDO_GATE_DIRS", str(scripts_dir))
    with pytest.raises(SystemExit):
        gate.resolve_gate("../etc/passwd")