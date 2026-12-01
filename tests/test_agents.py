"""Agent harness：占位符、投递方式、超时与进程树、缺失 harness。"""

import os
import sys
import time

import pytest

from okdokit import agents, jobs


def test_expand_replaces_known_placeholders():
    out = agents.expand("{{a}}-{{b}}", {"a": "1", "b": "2"})
    assert out == "1-2"


def test_expand_clears_unknown_placeholders():
    assert agents.expand("x{{nope}}y", {"a": "1"}) == "xy"


def test_argv_mode_requires_prompt_placeholder(okdo_home):
    with pytest.raises(SystemExit):
        agents.add({"name": "bad", "command": "/bin/cat", "args": ["--flag"]})


def test_stdin_mode_delivers_multiline_prompt(okdo_home):
    agents.add({"name": "cat", "command": "/bin/cat", "args": [], "prompt_mode": "stdin"})
    prompt = "line1\nline2\nline3"
    res = agents.spawn(agents.load("cat"), prompt)
    assert res["status"] == "ok"
    assert res["stdout"] == prompt


def test_argv_prompt_is_not_shell_interpreted(okdo_home):
    script = "import sys; print(sys.argv[1])"
    agents.add({"name": "py", "command": sys.executable,
                "args": ["-c", script, "{{prompt}}"], "prompt_mode": "argv"})
    prompt = 'quote " and $HOME and ; rm -rf /'
    res = agents.spawn(agents.load("py"), prompt)
    assert res["status"] == "ok"
    assert prompt in res["stdout"]


@pytest.mark.slow
def test_timeout_kills_the_whole_process_group(okdo_home, tmp_path):
    pidfile = tmp_path / "child.pid"
    script = (
        "import subprocess, sys, time\n"
        "p = subprocess.Popen([sys.executable, '-c', 'import time; time.sleep(30)'])\n"
        f"open({str(pidfile)!r}, 'w').write(str(p.pid))\n"
        "time.sleep(30)\n"
    )
    agents.add({"name": "slow", "command": sys.executable, "args": ["-c", script],
                "prompt_mode": "stdin"})
    res = agents.spawn(agents.load("slow"), "ignore me", timeout_s=1)
    assert res["status"] == "timeout"
    assert res["exit"] == 124
    child = int(pidfile.read_text())
    time.sleep(0.2)
    with pytest.raises(OSError):
        os.kill(child, 0)


def test_missing_agent_is_recorded_not_raised(okdo_home):
    job = {"name": "ghostjob", "prompt": "hi", "agent": "ghost", "gate": None,
           "schedule": {"kind": "cron", "expr": "* * * * *"}}
    record = jobs.run_job(job)
    assert record["status"] == "error"
    assert "ghost" in record["stderr_tail"]