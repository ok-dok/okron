## Context

0.15.0 已实现本机 `X-Okron-*` 签名入队、SQLite 去重和 ACP 会话恢复，但第三方平台（GitHub / GitLab / Codeup）自带各自的签名头，且缺少按任务隔离的密钥和队列终态裁剪。此外，实测 OpenCode ACP 会在 `toolCall.name` 发送真实工具名（如 `write`）而在 `toolCall.title` 发送目标文件名（如 `note.txt`）。

## Goals / Non-Goals

原生支持主流代码托管平台的 Webhook 验签而不降低默认 `okron` 协议的抗重放安全性；保证 SQLite 队列长期运行体积有界；确保 OpenCode ACP 的权限审批、MCP Hub、取消替换与会话恢复通过真实进程验证。不引入公网暴露或非标准库依赖。

## Decisions

- 验签协议按任务显式绑定 `webhook_source`（默认 `okron`），禁止跨协议隐式回退：
  - `okron`：维持 `X-Okron-Id` + `X-Okron-Timestamp`（±300s）+ `X-Okron-Signature`。
  - `github`：要求 `X-GitHub-Delivery` 与 `X-Hub-Signature-256: sha256=<hex>`（对原始请求体做 HMAC-SHA256），可选提取 `X-GitHub-Event`。
  - `gitlab` / `codeup`：常量时间比对 `X-Codeup-Token` / `X-Gitlab-Token`，从 `X-Codeup-Delivery` / `X-Gitlab-Event-UUID` / `X-Request-Id` 提取投递 ID，可选提取事件名头。
- 密钥解析优先读取 `0600` 权限的 `$OKRON_HOME/secrets/webhook-<job>.key`，不存在时回退 `$OKRON_HOME/secrets/webhook.key`，防止多外部仓库共享同一密钥时跨任务重放。
- `WebhookQueue.prune` 按任务保留最近 `keep` 条终态事件，绝不清理 `queued` / `running`；`finish` 时自动裁剪超出单任务上限（默认 1000 条）的旧终态行。
- 当 `toolCall` 已提供非空工具名（`name` / `toolName`）时，`tool:<glob>` 与裸工具名规则只匹配该工具名，不再匹配 `title`，防止目标文件名（如 `apply_patch`）绕过其他写工具限制；仅当工具名缺失时回退匹配 `title`。

## Risks / Trade-offs

GitHub 与 GitLab/Codeup 原生签名不包含时间戳，依赖投递 ID 去重与按任务隔离密钥限制重放范围；裁剪过早的终态记录会释放对应历史 ID 的去重记忆，因此默认自动保留单任务最近 1000 条终态记录。
