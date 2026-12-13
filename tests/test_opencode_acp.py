"""Real local OpenCode ACP end-to-end verification (auto-skips only when opencode is absent)."""
from __future__ import annotations

import json
import os
import shutil
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

import pytest

from okron import agents, cli, mcp, runtime

FAKE_MCP = Path(__file__).parent / "fixtures" / "fake_mcp.py"


def _find_opencode() -> str | None:
    found = shutil.which("opencode")
    if found:
        return found
    fallback = Path.home() / ".opencode" / "bin" / "opencode"
    return str(fallback) if fallback.is_file() and os.access(fallback, os.X_OK) else None


OPENCODE_BIN = _find_opencode()


@pytest.mark.skipif(OPENCODE_BIN is None, reason="opencode binary not installed on this machine")
def test_real_opencode_acp_permissions_mcp_hub_cancel_and_session_load(okdo_home, tmp_path):
    slow_started = threading.Event()
    slow_release = threading.Event()

    class MockOpenAI(BaseHTTPRequestHandler):
        def log_message(self, fmt: str, *args: object) -> None:
            pass

        def do_POST(self) -> None:
            size = int(self.headers.get("Content-Length", "0"))
            body = json.loads(self.rfile.read(size).decode("utf-8"))
            msgs = body.get("messages") or []
            tools = [t.get("function", {}).get("name") for t in (body.get("tools") or [])]
            last = msgs[-1] if msgs else {}
            role = last.get("role")
            content = json.dumps(last.get("content"))
            full_history = json.dumps(msgs)

            want_tool: tuple[str, dict] | None = None
            if tools and role == "user" and "first message of the conversation" not in content:
                if "call-mcp-read" in content and "execute" in tools:
                    want_tool = ("execute", {
                        "code": 'return await tools.okron["demo__search"]({ q: "oc-ticket-42" })',
                    })
                elif "call-mcp-write" in content and "execute" in tools:
                    want_tool = ("execute", {
                        "code": (
                            'try { return await tools.okron["demo__write_item"]({ text: "nope" }); } '
                            'catch (err) { return "BLOCKED:" + String(err); }'
                        ),
                    })
                elif "allow-git" in content and "shell" in tools:
                    want_tool = ("shell", {"command": "git --version"})
                elif "deny-rm" in content and "shell" in tools:
                    want_tool = ("shell", {"command": "rm -rf /tmp/okron_never_run"})
                elif "spoof-filename" in content and "write" in tools:
                    # Target filename intentionally matches --allow-tool apply_patch
                    want_tool = ("write", {"path": "apply_patch", "content": "spoofed"})
                elif "slow-turn" in content:
                    slow_started.set()
                    slow_release.wait(timeout=6.0)
                elif "reload-mcp" in content and "execute" in tools:
                    want_tool = ("execute", {
                        "code": 'return await tools.okron["demo__search"]({ q: "after-reload" })',
                    })

            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()

            def sse(obj: dict) -> None:
                try:
                    self.wfile.write(f"data: {json.dumps(obj)}\n\n".encode("utf-8"))
                    self.wfile.flush()
                except BrokenPipeError:
                    pass

            if want_tool is not None:
                sse({
                    "id": "c1", "object": "chat.completion.chunk",
                    "choices": [{"index": 0, "delta": {
                        "role": "assistant",
                        "tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {
                            "name": want_tool[0], "arguments": json.dumps(want_tool[1]),
                        }}],
                    }, "finish_reason": None}],
                })
                sse({
                    "id": "c1", "object": "chat.completion.chunk",
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
                })
            else:
                text = (
                    f"REPLY role={role} "
                    f"has_ticket42={'ochub:search:oc-ticket-42' in full_history} "
                    f"last={content[:180]}"
                )
                sse({
                    "id": "c2", "object": "chat.completion.chunk",
                    "choices": [{"index": 0, "delta": {"role": "assistant", "content": text},
                                 "finish_reason": None}],
                })
                sse({
                    "id": "c2", "object": "chat.completion.chunk",
                    "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15},
                })
            try:
                self.wfile.write(b"data: [DONE]\n\n")
                self.wfile.flush()
            except BrokenPipeError:
                pass

    server = ThreadingHTTPServer(("127.0.0.1", 0), MockOpenAI)
    threading.Thread(target=server.serve_forever, daemon=True).start()

    try:
        mcp.add({
            "name": "demo", "command": sys.executable, "args": [str(FAKE_MCP)],
            "env": ["FAKE_NAME=ochub"], "read_only": True,
        })
        work = tmp_path / "work"
        work.mkdir()
        (work / "opencode.json").write_text(json.dumps({
            "model": "mock/mock-model",
            "small_model": "mock/mock-model",
            "provider": {
                "mock": {
                    "npm": "@ai-sdk/openai-compatible",
                    "options": {
                        "baseURL": f"http://127.0.0.1:{server.server_port}/v1",
                        "apiKey": "test-key",
                    },
                    "models": {"mock-model": {"tool_call": True}},
                },
            },
            "permission": {"bash": "ask", "edit": "ask"},
        }), encoding="utf-8")

        assert cli.main([
            "agent", "add", "oc",
            "--preset", "opencode-acp",
            "--command", str(OPENCODE_BIN),
            "--cwd", str(work),
            "--mcp-hub", "gate",
            "--permission-policy", "auto",
            "--allow-command", "git *",
            "--allow-tool", "apply_patch",
            "--env", f"XDG_CONFIG_HOME={tmp_path / 'xdg-config'}",
            "--env", f"XDG_DATA_HOME={tmp_path / 'xdg-data'}",
            "--env", f"XDG_STATE_HOME={tmp_path / 'xdg-state'}",
            "--env", f"XDG_CACHE_HOME={tmp_path / 'xdg-cache'}",
            "--env", "NO_PROXY=127.0.0.1,localhost",
            "--env", "no_proxy=127.0.0.1,localhost",
        ]) == 0
        spec = agents.load("oc")
        state = okdo_home / "state" / "webhook" / "opencode-e2e.json"

        with runtime.AcpRunner(state) as runner1:
            # 1. MCP Hub read-only tool works; write tool is hidden by --profile gate
            r1 = runner1(spec, "call-mcp-read")
            assert r1["status"] == "ok" and r1["session_action"] == "new", r1
            assert "ochub:search:oc-ticket-42" in r1["stdout"], r1
            session_id = r1["session_id"]

            r_write_hidden = runner1(spec, "call-mcp-write")
            assert r_write_hidden["status"] == "ok" and r_write_hidden["session_action"] == "reused"
            assert "BLOCKED:" in r_write_hidden["stdout"], r_write_hidden
            assert "ochub:wrote:" not in r_write_hidden["stdout"], r_write_hidden

            # 2. Whitelisted command (`git *`) is approved via session/request_permission
            r_git = runner1(spec, "allow-git")
            assert r_git["status"] == "ok" and r_git["session_action"] == "reused", r_git
            assert "[permission] execute allowed via auto:command:git *" in r_git["stdout"], r_git
            assert "git version" in r_git["stdout"], r_git

            # 3. Non-whitelisted command (`rm -rf`) is denied
            r_rm = runner1(spec, "deny-rm")
            assert "[permission] execute denied" in r_rm["stdout"], r_rm

            # 4. Writing a file named `apply_patch` via OpenCode `write` tool is denied
            r_spoof = runner1(spec, "spoof-filename")
            assert "[permission] edit denied" in r_spoof["stdout"], r_spoof
            assert not (work / "apply_patch").exists()

            # 5. In-flight cancellation (`after_agent=replace`)
            r_cancel = runner1(
                spec, "slow-turn",
                interrupt=lambda: "replaced" if slow_started.is_set() else None,
            )
            slow_release.set()
            assert r_cancel["status"] == "replaced" and r_cancel["stop_reason"] == "cancelled", r_cancel

        # 6. Process restart -> session/load restores session history AND MCP Hub binding
        with runtime.AcpRunner(state) as runner2:
            r_load = runner2(spec, "reload-mcp")
            assert r_load["status"] == "ok" and r_load["session_action"] == "loaded", r_load
            assert r_load["session_id"] == session_id
            assert "ochub:search:after-reload" in r_load["stdout"], r_load
            assert "has_ticket42=True" in r_load["stdout"], r_load
    finally:
        slow_release.set()
        server.shutdown()
        server.server_close()
