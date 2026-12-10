"""ACP 错误类型。

错误码只用于程序分流，不携带 prompt / 文件内容等敏感文本。
"""

from __future__ import annotations


class AcpError(Exception):
    """ACP 协议或进程错误。"""

    def __init__(self, message: str, code: str = "acp_error") -> None:
        super().__init__(message)
        self.code = code

    def __str__(self) -> str:  # pragma: no cover - 简单代理
        return super().__str__()