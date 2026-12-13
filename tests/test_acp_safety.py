"""Permission and process-group cleanup regressions."""

from __future__ import annotations

import os
import select
import signal
import sys

import pytest

from okron import agents, cli
from okron.acp.transport import start_process, stop_process
from okron.permissions import decide_permission


@pytest.mark.parametrize("policy", ["read", "auto"])
@pytest.mark.parametrize("title", ["update budget", "prepare a read operation", "read and update settings"])
def test_unclassified_tool_title_does_not_imply_read_permission(policy, title):
    assert decide_permission(policy, "", title) == (False, None)


def test_unclassified_read_tool_keeps_word_boundary_support():
    assert decide_permission("read", "", "get_notes") == (True, "read:title")


@pytest.mark.parametrize("policy", ["auto", "write"])
def test_command_rule_only_applies_to_execute_requests(policy):
    allow = ["command:git *"]
    assert decide_permission(policy, "edit", "Edit notes", command="git status", allow=allow) == (False, None)
    assert decide_permission(policy, "execute", "Git status", command="git status", allow=allow) == (
        True, f"{policy}:command:git *",
    )


@pytest.mark.parametrize("entry", ["all", "any"])
def test_bare_rule_matches_name_without_approving_unrelated_tools(entry):
    assert decide_permission("auto", "edit", "Edit notes", allow=[entry]) == (False, None)
    assert decide_permission("auto", "edit", "Edit notes", tool=entry, allow=[entry]) == (True, f"auto:{entry}")


@pytest.mark.parametrize("allow_entry", ["tool:apply_patch", "apply_patch"])
def test_explicit_tool_name_prevents_filename_title_from_matching_allowlist(allow_entry):
    # OpenCode sends toolCall.name="write" and toolCall.title="<target filename>".
    assert decide_permission("auto", "edit", "apply_patch", tool="write", allow=[allow_entry]) == (False, None)
    assert decide_permission("auto", "edit", "note.txt", tool="apply_patch", allow=[allow_entry]) == (
        True, f"auto:{allow_entry}",
    )
    assert decide_permission("auto", "edit", "apply_patch", tool="", allow=[allow_entry]) == (
        True, f"auto:{allow_entry}",
    )


def test_opencode_acp_preset_registers_cleanly(okdo_home):
    assert cli.main(["agent", "add", "oc", "--preset", "opencode-acp", "--mcp-hub", "gate"]) == 0
    spec = agents.load("oc")
    assert (spec["protocol"], spec["command"], spec["args"]) == ("acp", "opencode", ["acp"])
    assert (spec["permission_policy"], spec["mcp_hub"]) == ("read", "gate")


@pytest.mark.parametrize("leader_exit", ["eof", "term"])
def test_stop_process_closes_pipe_held_by_term_ignoring_descendant(leader_exit):
    descendant = (
        "import signal, time; "
        "signal.signal(signal.SIGTERM, signal.SIG_IGN); "
        "print('ready', flush=True); time.sleep(8)"
    )
    leader = """
import subprocess
import sys
import time

subprocess.Popen([sys.executable, '-c', sys.argv[1]], stdin=subprocess.DEVNULL)
if sys.argv[2] == 'eof':
    sys.stdin.read()
else:
    time.sleep(8)
"""
    proc = start_process([sys.executable, "-c", leader, descendant, leader_exit])
    assert proc.stdout is not None
    try:
        assert select.select([proc.stdout], [], [], 3)[0]
        assert proc.stdout.readline() == b"ready\n"

        stop_process(proc, grace_s=0.1)

        assert proc.poll() is not None
        assert select.select([proc.stdout], [], [], 1)[0], "descendant still holds the Provider stdout pipe"
        assert proc.stdout.read() == b""
    finally:
        try:
            os.killpg(proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        proc.wait(timeout=3)
        for pipe in (proc.stdin, proc.stdout, proc.stderr):
            if pipe is not None:
                pipe.close()
