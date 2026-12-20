#!/usr/bin/env python3
"""Minimal ACP Provider used by the test suite.

It is intentionally a real process speaking line-delimited JSON-RPC on stdio:
framing, request ids, notifications and cancellation are all exercised through
actual pipes instead of mocks.
"""

from __future__ import annotations

import json
import os
import sys
import threading
import time

_write_lock = threading.Lock()
_state_lock = threading.Lock()
_condition = threading.Condition(_state_lock)
_responses: dict[int, dict] = {}
_cancel: dict[str, threading.Event] = {}
_session_seq = 0
_request_seq = 1000


def send(message: dict) -> None:
    with _write_lock:
        sys.stdout.write(json.dumps(message, ensure_ascii=False) + "\n")
        sys.stdout.flush()


def notify(method: str, params: dict) -> None:
    send({"jsonrpc": "2.0", "method": method, "params": params})


def update(session_id: str, payload: dict) -> None:
    notify("session/update", {"sessionId": session_id, "update": payload})


def text_chunk(session_id: str, text: str) -> None:
    update(session_id, {"sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": text}})


def respond(request_id: int, result: dict) -> None:
    send({"jsonrpc": "2.0", "id": request_id, "result": result})


def respond_error(request_id: int, code: int, message: str) -> None:
    send({"jsonrpc": "2.0", "id": request_id, "error": {"code": code, "message": message}})


def next_request_id() -> int:
    global _request_seq
    with _state_lock:
        _request_seq += 1
        return _request_seq


def wait_response(request_id: int, timeout_s: float = 5.0) -> dict | None:
    deadline = time.monotonic() + timeout_s
    with _condition:
        while request_id not in _responses:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return None
            _condition.wait(remaining)
        return _responses.pop(request_id)


def permission(session_id: str, kind: str, title: str,
               command: str | None = None) -> bool:
    request_id = next_request_id()
    tool_call: dict[str, object] = {"toolCallId": "tool-permission", "title": title,
                                     "kind": kind, "status": "pending"}
    if command is not None:
        tool_call["rawInput"] = {"command": command}
    send({
        "jsonrpc": "2.0", "id": request_id, "method": "session/request_permission",
        "params": {
            "sessionId": session_id,
            "toolCall": tool_call,
            "options": [
                {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                {"optionId": "reject", "name": "Reject", "kind": "reject_once"},
            ],
        },
    })
    reply = wait_response(request_id)
    if not isinstance(reply, dict):
        return False
    outcome = (reply.get("result") or {}).get("outcome") or {}
    return outcome.get("outcome") == "selected" and outcome.get("optionId") == "allow"


def handle_prompt(request_id: int, params: dict) -> None:
    session_id = str(params.get("sessionId") or "")
    parts = params.get("prompt") or []
    text = "".join(str(part.get("text") or "") for part in parts if isinstance(part, dict))
    try:
        if "exit" in text:
            os._exit(7)
        if text == "ignore-cancel":
            time.sleep(15)
            return
        if text == "missing-reason":
            respond(request_id, {})
            return
        if text == "argv":
            text_chunk(session_id, json.dumps(sys.argv[1:]))
            respond(request_id, {"stopReason": "end_turn"})
            return
        if text == "attachments":
            update(session_id, {"sessionUpdate": "agent_message_chunk",
                                "content": {"type": "image", "mimeType": "image/png",
                                            "data": "aGVsbG8="}})
            update(session_id, {"sessionUpdate": "agent_message_chunk",
                                "content": {"type": "resource_link",
                                            "uri": "file:///tmp/report.md",
                                            "name": "report.md",
                                            "title": "Report"}})
            update(session_id, {"sessionUpdate": "agent_message_chunk",
                                "content": {"type": "resource",
                                            "resource": {"uri": "file:///tmp/doc.txt",
                                                         "mimeType": "text/plain",
                                                         "text": "resource body"}}})
            update(session_id, {"sessionUpdate": "tool_call", "toolCallId": "tool-audio",
                                "title": "audio tool", "kind": "execute", "status": "pending"})
            update(session_id, {"sessionUpdate": "tool_call_update", "toolCallId": "tool-audio",
                                "status": "completed",
                                "content": [{"type": "audio", "mimeType": "audio/wav",
                                             "data": "UklGRg=="}]})
            text_chunk(session_id, " done")
            respond(request_id, {"stopReason": "end_turn"})
            return
        text_chunk(session_id, "hello ")
        update(session_id, {"sessionUpdate": "agent_thought_chunk",
                            "content": {"type": "text", "text": "thinking"}})
        text_chunk(session_id, "world")
        update(session_id, {"sessionUpdate": "tool_call", "toolCallId": "tool-read",
                            "title": "read notes", "kind": "read", "status": "pending"})
        update(session_id, {"sessionUpdate": "tool_call_update", "toolCallId": "tool-read",
                            "title": "read notes", "kind": "read", "status": "completed"})

        if "permission-command" in text:
            allowed = permission(session_id, "execute", "git status", "git status")
            text_chunk(session_id, " approved" if allowed else " denied")
        elif "permission-tool" in text:
            allowed = permission(session_id, "edit", "apply_patch")
            text_chunk(session_id, " approved" if allowed else " denied")
        elif "permission-unknown" in text:
            allowed = permission(session_id, "mystery", "mystery tool")
            text_chunk(session_id, " approved" if allowed else " denied")
        elif "permission" in text:
            allowed = permission(session_id, "edit", "edit notes")
            text_chunk(session_id, " approved" if allowed else " denied")

        if "hang" in text:
            event = _cancel.get(session_id)
            if event is None:
                event = threading.Event()
                _cancel[session_id] = event
            if event.wait(15.0):
                respond(request_id, {"stopReason": "cancelled"})
            else:
                respond(request_id, {"stopReason": "end_turn"})
            return

        text_chunk(session_id, " done")
        respond(request_id, {"stopReason": "end_turn"})
    except Exception as exc:  # keep the fake process diagnosable
        respond_error(request_id, -32000, f"fake prompt failed: {exc}")


def handle(message: dict) -> None:
    global _session_seq
    method = message.get("method")
    request_id = message.get("id")
    if not isinstance(method, str):
        if isinstance(request_id, int):
            with _condition:
                _responses[request_id] = message
                _condition.notify_all()
        return

    params = message.get("params")
    if not isinstance(params, dict):
        params = {}
    if trace := os.environ.get("FAKE_ACP_TRACE"):
        with open(trace, "a", encoding="utf-8") as log:
            print(json.dumps({"pid": os.getpid(), "method": method, "params": params}), file=log)

    if method == "session/cancel":
        session_id = str(params.get("sessionId") or "")
        _cancel.setdefault(session_id, threading.Event()).set()
        return
    if not isinstance(request_id, int):
        return

    if method == "initialize":
        respond(request_id, {"protocolVersion": 1, "agentInfo": {"name": "fake-acp", "version": "1"},
                             "agentCapabilities": {"loadSession": bool(os.environ.get("FAKE_ACP_LOAD"))}})
    elif method == "session/new":
        with _state_lock:
            _session_seq += 1
            session_id = f"s{_session_seq}"
        _cancel[session_id] = threading.Event()
        respond(request_id, {"sessionId": session_id})
    elif method == "session/load":
        if os.environ.get("FAKE_ACP_LOAD") == "reject":
            respond_error(request_id, -32000, "session not found")
        else:
            text_chunk(params["sessionId"], "replayed text")
            respond(request_id, {})
    elif method == "session/set_mode":
        respond(request_id, {})
    elif method == "session/prompt":
        session_id = str(params.get("sessionId") or "")
        _cancel[session_id] = threading.Event()
        threading.Thread(target=handle_prompt, args=(request_id, params), daemon=True).start()
    elif method == "session/close":
        respond(request_id, {})
    else:
        respond_error(request_id, -32601, f"unknown method {method}")


def main() -> None:
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        if isinstance(message, dict):
            handle(message)


if __name__ == "__main__":
    main()
