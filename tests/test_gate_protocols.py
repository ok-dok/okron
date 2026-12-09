"""三种宿主协议的 golden 输出。"""

import json

from okron import cli, gate

RUN = {"decision": "run", "context": {"count": 2, "items": ["a", "b"]}}
SKIP = {"decision": "skip", "reason": "inbox empty"}


def test_hermes_run_prints_context_then_wake_true(capsys):
    rc = gate.emit(RUN, "hermes")
    lines = capsys.readouterr().out.strip().splitlines()
    assert lines[-1] == '{"wakeAgent": true}'
    assert "- count: 2" in lines[0]
    assert rc == 0


def test_hermes_skip_prints_only_wake_false(capsys):
    rc = gate.emit(SKIP, "hermes")
    assert capsys.readouterr().out.strip() == '{"wakeAgent": false}'
    assert rc == 0


def test_exit_protocol_run(capsys):
    rc = gate.emit(RUN, "exit")
    assert rc == 0
    assert "- count: 2" in capsys.readouterr().out


def test_exit_protocol_skip_is_10_and_silent(capsys):
    rc = gate.emit(SKIP, "exit")
    assert rc == 10
    assert capsys.readouterr().out.strip() == ""


def test_json_protocol_is_the_raw_verdict(capsys):
    rc = gate.emit(RUN, "json")
    payload = json.loads(capsys.readouterr().out)
    assert payload["decision"] == "run"
    assert payload["context"]["items"] == ["a", "b"]
    assert rc == 0


def test_unknown_protocol_falls_back_to_hermes(capsys):
    gate.emit(SKIP, "nonsense")
    assert capsys.readouterr().out.strip() == '{"wakeAgent": false}'


def test_protocol_default_honors_okron_protocol(monkeypatch):
    monkeypatch.setenv("OKRON_PROTOCOL", "exit")
    args = cli.build_parser().parse_args(["run", "example"])
    assert args.protocol == "exit"


def test_protocol_default_honors_legacy_protocol_names(monkeypatch):
    monkeypatch.setenv("OKCRON_PROTOCOL", "json")
    args = cli.build_parser().parse_args(["run", "example"])
    assert args.protocol == "json"
    monkeypatch.delenv("OKCRON_PROTOCOL")
    monkeypatch.setenv("OKDO_PROTOCOL", "exit")
    args = cli.build_parser().parse_args(["run", "example"])
    assert args.protocol == "exit"