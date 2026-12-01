"""GATE/1 判定解析：只认 stdout 最后一行非空文本。"""

from okdokit import gate


def test_last_line_json_wins():
    out = 'checking...\n{"v":1,"decision":"skip","reason":"inbox empty"}\n'
    assert gate.parse_verdict(out)["decision"] == "skip"


def test_logs_before_last_line_are_ignored():
    out = 'INFO scanning\nINFO 0 items\n{"decision":"run","context":{"n":0}}'
    verdict = gate.parse_verdict(out)
    assert verdict["decision"] == "run"
    assert verdict["context"] == {"n": 0}


def test_empty_output_has_no_verdict():
    assert gate.parse_verdict("") is None
    assert gate.parse_verdict("\n \n") is None


def test_non_json_last_line_has_no_verdict():
    assert gate.parse_verdict("INFO done\nno work today") is None


def test_unknown_decision_is_rejected():
    assert gate.parse_verdict('{"decision":"maybe"}') is None


def test_legacy_wake_agent_is_understood():
    assert gate.parse_verdict('{"wakeAgent": false}')["decision"] == "skip"
    assert gate.parse_verdict('{"wakeAgent": true}')["decision"] == "run"