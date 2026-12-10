"""ACP 权限策略判定。

策略只做**客户端决策**，不是沙箱：Provider 仍以启动它的用户权限运行。

- ``read``：只放行读类工具。
- ``write``：放行读类与已知写类。
- ``bypass``：放行任何 Provider 提供的 allow 选项。
"""

from __future__ import annotations

READ_KINDS = frozenset({"read", "search", "think", "fetch"})
WRITE_KINDS = frozenset({"edit", "delete", "move", "execute", "switch_mode"})
PERMISSION_POLICIES = ("read", "write", "bypass")

_READ_WORDS = ("read", "search", "list", "get", "view", "find", "fetch", "lookup", "grep")
_WRITE_WORDS = ("write", "edit", "delete", "remove", "move", "rename", "create", "execute", "run", "shell")


def normalize_policy(value: object) -> str:
    policy = str(value or "read").strip().lower()
    if policy not in PERMISSION_POLICIES:
        raise ValueError("permission policy must be read, write or bypass")
    return policy


def policy_allows(policy: str, kind: str, title: str = "") -> bool:
    """``kind`` 缺失时按标题动词保守判断。"""
    policy = normalize_policy(policy)
    kind_norm = kind.strip().lower()
    title_text = title.strip().lower()

    if policy == "bypass":
        return True
    if kind_norm in READ_KINDS:
        return True
    if (not kind_norm and any(word in title_text for word in _READ_WORDS)
            and not any(word in title_text for word in _WRITE_WORDS)):
        return True
    if policy == "read":
        return False
    if policy == "write" and kind_norm in WRITE_KINDS:
        return True
    if policy == "write" and not kind_norm:
        if any(word in title_text for word in _WRITE_WORDS):
            return True
    return False