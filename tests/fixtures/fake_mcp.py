#!/usr/bin/env python3
"""Zero-dependency stdlib MCP stdio server fixture for Rust integration & real ACP tests.

Implements MCP JSON-RPC 2.0 over line-delimited stdio:
- search (read-only)
- read_item (read-only)
- write_item (mutating, readOnlyHint=False)
- boom (always returns isError=True)
- env_token (echoes SECRET_TOKEN, readOnlyHint=True)
- slow (sleeps `seconds`, readOnlyHint=True)
- big (returns 20000 'x' chars, readOnlyHint=True)
"""

from __future__ import annotations

import json
import os
import sys
import time

_START_LOG = os.environ.get("FAKE_START_LOG")
if _START_LOG:
    with open(_START_LOG, "a", encoding="utf-8") as _fh:
        _fh.write(f"{os.environ.get('FAKE_NAME', 'fake')} {time.time()}\n")

if os.environ.get("FAKE_STUCK"):
    time.sleep(float(os.environ["FAKE_STUCK"]))

NAME = os.environ.get("FAKE_NAME", "fake")

TOOLS = [
    {
        "name": "search",
        "description": "Search the fake corpus.",
        "inputSchema": {
            "type": "object",
            "properties": {"q": {"type": "string", "default": ""}},
        },
        "annotations": {"readOnlyHint": True},
    },
    {
        "name": "read_item",
        "description": "Read one item.",
        "inputSchema": {
            "type": "object",
            "properties": {"item_id": {"type": "string"}},
            "required": ["item_id"],
        },
        "annotations": {"readOnlyHint": True},
    },
    {
        "name": "write_item",
        "description": "Write an item (mutating).",
        "inputSchema": {
            "type": "object",
            "properties": {"text": {"type": "string"}},
            "required": ["text"],
        },
        "annotations": {"readOnlyHint": False},
    },
    {
        "name": "boom",
        "description": "Always fails.",
        "inputSchema": {"type": "object", "properties": {}},
        "annotations": {"readOnlyHint": True},
    },
    {
        "name": "env_token",
        "description": "Echo SECRET_TOKEN from the environment.",
        "inputSchema": {"type": "object", "properties": {}},
        "annotations": {"readOnlyHint": True},
    },
    {
        "name": "slow",
        "description": "Sleep, then answer — used to test client-side timeouts.",
        "inputSchema": {
            "type": "object",
            "properties": {"seconds": {"type": "number", "default": 3.0}},
        },
        "annotations": {"readOnlyHint": True},
    },
    {
        "name": "big",
        "description": "Return a payload larger than the client output cap.",
        "inputSchema": {"type": "object", "properties": {}},
        "annotations": {"readOnlyHint": True},
    },
]


_EXTENDED = bool(os.environ.get("FAKE_EXTENDED"))
_SAMPLE = bool(os.environ.get("FAKE_SAMPLE"))
_CRASH_MARKER = os.environ.get("FAKE_CRASH_MARKER")
_TOOL_CHANGE_MARKER = os.environ.get("FAKE_TOOL_CHANGE_MARKER")

if _SAMPLE:
    TOOLS.append({
        "name": "sample",
        "description": "Ask the client to run sampling/createMessage.",
        "inputSchema": {
            "type": "object",
            "properties": {"prompt": {"type": "string"}},
        },
        "annotations": {"readOnlyHint": True},
    })
if _TOOL_CHANGE_MARKER:
    _tool_name = "after_crash" if os.path.exists(_TOOL_CHANGE_MARKER) else "before_crash"
    TOOLS.append({
        "name": _tool_name,
        "description": "Tool name changes after reconnect.",
        "inputSchema": {"type": "object", "properties": {}},
        "annotations": {"readOnlyHint": True},
    })
if _CRASH_MARKER:
    TOOLS.append({
        "name": "crash_once",
        "description": "Exit the server process on the first call, succeed on reconnect.",
        "inputSchema": {"type": "object", "properties": {}},
        "annotations": {"readOnlyHint": True},
    })


def send(payload: dict) -> None:
    sys.stdout.write(json.dumps(payload, ensure_ascii=False) + "\n")
    sys.stdout.flush()


def _recv_response(req_id) -> dict:
    while True:
        raw = sys.stdin.readline()
        if not raw:
            raise RuntimeError("client closed stdin while waiting for sampling response")
        try:
            msg = json.loads(raw)
        except json.JSONDecodeError:
            continue
        if isinstance(msg, dict) and msg.get("id") == req_id:
            return msg


def call_tool(tool_name: str, args: dict) -> dict:
    if tool_name == "search":
        q = str(args.get("q", ""))
        return {"content": [{"type": "text", "text": f"{NAME}:search:{q}"}], "isError": False}
    if tool_name == "read_item":
        item_id = str(args.get("item_id", ""))
        return {"content": [{"type": "text", "text": f"{NAME}:item:{item_id}"}], "isError": False}
    if tool_name == "write_item":
        text = str(args.get("text", ""))
        return {"content": [{"type": "text", "text": f"{NAME}:wrote:{text}"}], "isError": False}
    if tool_name == "boom":
        return {"content": [{"type": "text", "text": f"{NAME}:kaboom"}], "isError": True}
    if tool_name == "env_token":
        tok = os.environ.get("SECRET_TOKEN", "")
        return {"content": [{"type": "text", "text": tok}], "isError": False}
    if tool_name == "slow":
        secs = float(args.get("seconds", 3.0))
        time.sleep(secs)
        return {"content": [{"type": "text", "text": "done"}], "isError": False}
    if tool_name == "big":
        return {"content": [{"type": "text", "text": "x" * 20000}], "isError": False}
    if tool_name == "sample":
        prompt = str(args.get("prompt", "hello"))
        send({
            "jsonrpc": "2.0",
            "id": 9001,
            "method": "sampling/createMessage",
            "params": {
                "messages": [{"role": "user", "content": {"type": "text", "text": prompt}}],
                "maxTokens": 64,
            },
        })
        msg = _recv_response(9001)
        if "error" in msg:
            return {"content": [{"type": "text", "text": f"SAMPLE_ERROR:{msg['error'].get('message')}"}], "isError": True}
        result = msg.get("result") or {}
        content = result.get("content") or {}
        text = content.get("text", "") if isinstance(content, dict) else str(content)
        return {"content": [{"type": "text", "text": f"SAMPLE:{text}"}], "isError": False}
    if tool_name == "crash_once":
        if _CRASH_MARKER:
            if not os.path.exists(_CRASH_MARKER):
                open(_CRASH_MARKER, "w").close()
                os._exit(1)
        return {"content": [{"type": "text", "text": f"{NAME}:recovered"}], "isError": False}
    return {"content": [{"type": "text", "text": f"unknown tool {tool_name}"}], "isError": True}


def main() -> None:
    while True:
        raw = sys.stdin.readline()
        if not raw:
            break
        line = raw.strip()
        if not line:
            continue
        try:
            msg = json.loads(line)
        except json.JSONDecodeError:
            continue
        if not isinstance(msg, dict):
            continue
        method = msg.get("method")
        req_id = msg.get("id")
        params = msg.get("params") or {}
        if req_id is None:
            continue
        if method == "initialize":
            ver = params.get("protocolVersion") or "2025-03-26"
            caps = {"tools": {"listChanged": False}}
            if _EXTENDED:
                caps["resources"] = {}
                caps["prompts"] = {}
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": {
                    "protocolVersion": ver,
                    "capabilities": caps,
                    "serverInfo": {"name": NAME, "version": "1.0.0"},
                },
            })
        elif method == "ping":
            send({"jsonrpc": "2.0", "id": req_id, "result": {}})
        elif method == "tools/list":
            send({"jsonrpc": "2.0", "id": req_id, "result": {"tools": TOOLS}})
        elif method == "tools/call":
            tname = str(params.get("name") or "")
            targs = params.get("arguments") if isinstance(params.get("arguments"), dict) else {}
            send({"jsonrpc": "2.0", "id": req_id, "result": call_tool(tname, targs)})
        elif method == "resources/list" and _EXTENDED:
            uri = f"mem://{NAME}/notes"
            send({"jsonrpc": "2.0", "id": req_id, "result": {
                "resources": [{
                    "uri": uri,
                    "name": "Notes",
                    "description": "In-memory notes",
                    "mimeType": "text/plain",
                }]
            }})
        elif method == "resources/templates/list" and _EXTENDED:
            send({"jsonrpc": "2.0", "id": req_id, "result": {
                "resourceTemplates": [{
                    "uriTemplate": f"mem://{NAME}/notes/{{id}}",
                    "name": "Note template",
                    "description": "Template note",
                }]
            }})
        elif method == "resources/read" and _EXTENDED:
            uri = str(params.get("uri") or "")
            send({"jsonrpc": "2.0", "id": req_id, "result": {
                "contents": [{
                    "uri": uri,
                    "mimeType": "text/plain",
                    "text": f"{NAME}:resource:{uri}",
                }]
            }})
        elif method == "prompts/list" and _EXTENDED:
            send({"jsonrpc": "2.0", "id": req_id, "result": {
                "prompts": [{
                    "name": "greet",
                    "description": "Greeting prompt",
                    "arguments": [{"name": "who", "required": True}],
                }]
            }})
        elif method == "prompts/get" and _EXTENDED:
            who = str((params.get("arguments") or {}).get("who") or "")
            send({"jsonrpc": "2.0", "id": req_id, "result": {
                "description": "Greeting prompt",
                "messages": [{
                    "role": "user",
                    "content": {"type": "text", "text": f"{NAME}:prompt:{who}"},
                }],
            }})
        else:
            send({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32601, "message": f"Method not found: {method}"},
            })


if __name__ == "__main__":
    main()
