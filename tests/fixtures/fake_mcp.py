#!/usr/bin/env python3
"""测试用 MCP 上游：2 个读工具、1 个写工具、1 个必失败调用。

FAKE_NAME 决定工具返回里带的标记，便于断言路由是否命中正确的上游。
"""

from __future__ import annotations

import os
import time

_START_LOG = os.environ.get("FAKE_START_LOG")
if _START_LOG:
    with open(_START_LOG, "a", encoding="utf-8") as _fh:
        _fh.write(f"{os.environ.get('FAKE_NAME', 'fake')} {time.time()}\n")

if os.environ.get("FAKE_STUCK"):
    time.sleep(float(os.environ["FAKE_STUCK"]))

from mcp.server.fastmcp import FastMCP  # noqa: E402 — 先处理 FAKE_STUCK 再导入

NAME = os.environ.get("FAKE_NAME", "fake")
app = FastMCP(NAME)


@app.tool()
def search(q: str = "") -> str:
    """Search the fake corpus."""
    return f"{NAME}:search:{q}"


@app.tool()
def read_item(item_id: str) -> str:
    """Read one item."""
    return f"{NAME}:item:{item_id}"


@app.tool()
def write_item(text: str) -> str:
    """Write an item (mutating)."""
    return f"{NAME}:wrote:{text}"


@app.tool()
def boom() -> str:
    """Always fails."""
    raise RuntimeError(f"{NAME}:kaboom")


@app.tool()
def env_token() -> str:
    """Echo SECRET_TOKEN from the environment (proves secret injection)."""
    return os.environ.get("SECRET_TOKEN", "")


@app.tool()
def slow(seconds: float = 3.0) -> str:
    """Sleep, then answer — used to test client-side timeouts."""
    time.sleep(seconds)
    return "done"


@app.tool()
def big() -> str:
    """Return a payload larger than the client output cap."""
    return "x" * 20000


if __name__ == "__main__":
    app.run()