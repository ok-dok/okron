"""ACP 权限策略与工具/命令白名单匹配。

策略只做**客户端决策**，不是沙箱：Provider 仍以启动它的用户权限运行。
白名单用于 ``auto``（自动审批）以及需要收窄写权限的 ``write``：

- ``read``：只放行读类工具；白名单不适用。
- ``write``：放行读类与已知写类；配置白名单后，写类必须命中白名单。
- ``auto``：放行读类；其余工具/命令必须命中白名单。
- ``bypass``：放行任何 Provider 提供的 allow 选项；白名单不适用。

白名单条目：

- ``kind:<glob>``：匹配 ACP ``toolCall.kind``，例如 ``kind:execute``。
- ``tool:<glob>``：匹配工具标题/名字，例如 ``tool:apply_patch``。
- ``command:<glob>``：匹配 ``execute`` 类请求的命令字段，例如 ``command:git status``。
- 裸条目：匹配 kind 或工具标题/名字；``*`` 表示全部。
"""

from __future__ import annotations

import json
import re
from fnmatch import fnmatchcase
from typing import Any

READ_KINDS = frozenset({"read", "search", "think", "fetch"})
WRITE_KINDS = frozenset({"edit", "delete", "move", "execute", "switch_mode"})
PERMISSION_POLICIES = ("read", "write", "auto", "bypass")
ALLOW_PREFIXES = ("kind", "tool", "command")

_READ_WORDS = frozenset({"read", "search", "list", "get", "view", "find", "fetch", "lookup", "grep"})
_WRITE_WORDS = frozenset({"write", "edit", "delete", "remove", "move", "rename", "create", "update",
                          "set", "patch", "execute", "run", "shell"})


def normalize_policy(value: object) -> str:
    policy = str(value or "read").strip().lower()
    if policy not in PERMISSION_POLICIES:
        raise ValueError("permission policy must be read, write, auto or bypass")
    return policy


def normalize_allow(value: object) -> list[str]:
    """把列表或单个字符串规范化为去重、去空白的白名单。"""
    if value is None:
        return []
    if isinstance(value, str):
        items: list[object] = [value]
    elif isinstance(value, (list, tuple)):
        items = list(value)
    else:
        raise ValueError("permission allowlist must be a list of strings")

    entries: list[str] = []
    for item in items:
        if not isinstance(item, str):
            raise ValueError("permission allowlist entries must be strings")
        entry = item.strip()
        if not entry:
            continue
        prefix, sep, pattern = entry.partition(":")
        if sep and prefix.strip().lower() in ALLOW_PREFIXES:
            pattern = pattern.strip()
            if not pattern:
                raise ValueError(f"permission allowlist entry {entry!r} has an empty pattern")
            entry = f"{prefix.strip().lower()}:{pattern}"
        if entry not in entries:
            entries.append(entry)
    return entries


def validate_allow_for_policy(policy: str, allow: list[str]) -> None:
    if allow and policy in ("read", "bypass"):
        raise ValueError("permission allowlist requires permission_policy auto or write")


def decide_permission(policy: str, kind: str, title: str = "", *,
                      allow: list[str] | tuple[str, ...] | None = None,
                      command: str = "", tool: str = "") -> tuple[bool, str | None]:
    """返回 ``(allowed, rule)``；rule 用于 run record / 日志审计。"""
    policy = normalize_policy(policy)
    entries = list(allow or [])
    kind_norm = kind.strip().lower()
    title_text = title.strip()

    if policy == "bypass":
        return True, "bypass"

    if kind_norm in READ_KINDS:
        return True, "read"
    title_words = re.findall(r"[^\W_]+", title_text.lower()) if not kind_norm else []
    title_has_write = not _WRITE_WORDS.isdisjoint(title_words)
    if title_words and title_words[0] in _READ_WORDS and not title_has_write:
        return True, "read:title"

    if policy == "read":
        return False, None

    if policy == "write" and not entries and kind_norm in WRITE_KINDS:
        return True, "write"
    if policy == "write" and not entries and title_has_write:
        return True, "write:title"

    matched = allowlist_match(entries, kind=kind_norm, title=title_text,
                              tool=tool, command=command)
    if matched is not None:
        rule = f"{policy}:{matched}"
        return True, rule
    return False, None


def policy_allows(policy: str, kind: str, title: str = "", *,
                  allow: list[str] | tuple[str, ...] | None = None,
                  command: str = "", tool: str = "") -> bool:
    return decide_permission(policy, kind, title, allow=allow,
                             command=command, tool=tool)[0]


def allowlist_match(entries: list[str] | tuple[str, ...], *, kind: str = "",
                    title: str = "", tool: str = "", command: str = "") -> str | None:
    """返回命中的白名单条目，未命中返回 None。"""
    kind_text = kind.strip().lower()
    title_text = title.strip()
    tool_text = tool.strip()
    tool_candidates = (tool_text,) if tool_text else (title_text,)
    command_text = command.strip() or title_text

    for entry in entries:
        entry = entry.strip()
        if not entry:
            continue
        if entry == "*":
            return entry

        prefix, sep, pattern = entry.partition(":")
        if sep and prefix.strip().lower() in ALLOW_PREFIXES:
            name = prefix.strip().lower()
            pattern = pattern.strip()
            if not pattern:
                continue
            if name == "kind":
                if fnmatchcase(kind_text, pattern.lower()):
                    return entry
            elif name == "tool":
                if any(candidate and fnmatchcase(candidate.lower(), pattern.lower())
                       for candidate in tool_candidates):
                    return entry
            elif kind_text == "execute" and command_text and fnmatchcase(command_text, pattern):
                return entry
            continue

        if fnmatchcase(kind_text, entry.lower()):
            return entry
        if any(candidate and fnmatchcase(candidate.lower(), entry.lower())
               for candidate in tool_candidates):
            return entry
    return None


def extract_tool_facts(tool: dict[str, Any]) -> tuple[str, str, str, str]:
    """从 ACP ``toolCall`` 提取 ``(kind, title, tool_name, command)``。"""
    kind = str(tool.get("kind") or "").strip().lower()
    title = str(tool.get("title") or "").strip()
    tool_name = ""
    for key in ("name", "toolName", "tool_name"):
        value = tool.get(key)
        if isinstance(value, str) and value.strip():
            tool_name = value.strip()
            break
    return kind, title, tool_name, _extract_command(tool)


def _extract_command(tool: dict[str, Any]) -> str:
    command = _command_value(tool.get("rawInput"))
    if command:
        return command
    for key in ("command", "cmd", "shellCommand", "input"):
        command = _command_value(tool.get(key))
        if command:
            return command
    title = str(tool.get("title") or "")
    match = re.search(r"(?i)(?:run|command|shell|exec(?:ute)?)\s*[:：]\s*(.+)$", title)
    if match:
        return match.group(1).strip().strip("`\"'")
    return ""


def _command_value(value: object) -> str:
    if isinstance(value, str):
        text = value.strip()
        if not text:
            return ""
        if text.startswith("{"):
            try:
                return _command_value(json.loads(text))
            except (ValueError, TypeError):
                return text
        return text
    if isinstance(value, dict):
        for key in ("command", "cmd", "shellCommand", "value"):
            found = _command_value(value.get(key))
            if found:
                return found
        argv = value.get("argv")
        if isinstance(argv, list):
            return " ".join(str(item) for item in argv)
        return ""
    if isinstance(value, list):
        return " ".join(str(item) for item in value)
    return ""
