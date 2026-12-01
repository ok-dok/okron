"""MCP 定义注册与导出。"""

import json

import pytest

from okdokit import cli, mcp


def test_args_starting_with_dash_are_kept(okdo_home):
    saved = mcp.add({"name": "fs", "command": "npx", "args": ["-y", "@mcp/fs"]})
    assert saved["args"] == ["-y", "@mcp/fs"]


def test_args_accept_json_array_string(okdo_home):
    saved = mcp.add({"name": "fs", "command": "npx", "args": '["-y","pkg"]'})
    assert saved["args"] == ["-y", "pkg"]


def test_bad_server_name_rejected(okdo_home):
    with pytest.raises(SystemExit):
        mcp.add({"name": "Bad Name", "command": "npx"})


def test_stdio_needs_command(okdo_home):
    with pytest.raises(SystemExit):
        mcp.add({"name": "nocommand", "transport": "stdio"})


def test_http_needs_url(okdo_home):
    with pytest.raises(SystemExit):
        mcp.add({"name": "nourl", "transport": "http"})


def test_read_only_is_the_default(okdo_home):
    assert mcp.add({"name": "a", "command": "npx"})["read_only"] is True
    assert mcp.add({"name": "b", "command": "npx", "read_only": False})["read_only"] is False


def test_export_claude_matches_schema(okdo_home):
    mcp.add({"name": "fs", "command": "npx", "args": ["-y", "pkg"]})
    payload = json.loads(mcp.export("claude"))
    assert payload["mcpServers"]["fs"]["command"] == "npx"
    assert payload["mcpServers"]["fs"]["args"] == ["-y", "pkg"]


def test_export_only_readonly_filters_write_servers(okdo_home):
    mcp.add({"name": "ro", "command": "npx"})
    mcp.add({"name": "rw", "command": "npx", "read_only": False})
    payload = json.loads(mcp.export("claude", only_readonly=True))
    assert list(payload["mcpServers"]) == ["ro"]


def test_export_codex_uses_toml_tables(okdo_home):
    mcp.add({"name": "fs", "command": "npx", "args": ["-y", "pkg"]})
    text = mcp.export("codex")
    assert "[mcp_servers.fs]" in text
    assert 'command = "npx"' in text


def test_export_hermes_is_yaml(okdo_home):
    mcp.add({"name": "fs", "command": "npx"})
    text = mcp.export("hermes")
    assert text.startswith("mcp_servers:")
    assert "  fs:" in text


def test_export_never_leaks_hub_secrets(okdo_home):
    mcp.add({"name": "api", "transport": "http", "url": "https://example.com/mcp"})
    (okdo_home / "secrets").mkdir(exist_ok=True)
    (okdo_home / "secrets" / "api.json").write_text('{"token":"SENTINEL-XYZ"}', encoding="utf-8")
    for target in ("claude", "codex", "hermes"):
        text = mcp.export(target)
        assert "SENTINEL-XYZ" not in text
        assert "secrets" not in text


def test_export_keeps_user_declared_env(okdo_home):
    """用户在注册时显式声明的 env 属于"怎么连"，导出时必须保留。"""
    mcp.add({"name": "fs", "command": "npx", "env": ["INBOX=/data/inbox"]})
    payload = json.loads(mcp.export("claude"))
    assert payload["mcpServers"]["fs"]["env"] == {"INBOX": "/data/inbox"}


def test_export_command_warns_deprecation(okdo_home, capsys):
    mcp.add({"name": "fs", "command": "npx"})
    assert cli.main(["mcp", "export", "--target", "claude"]) == 0
    captured = capsys.readouterr()
    assert "deprecated" in captured.err.lower()
    assert "mcpServers" in captured.out