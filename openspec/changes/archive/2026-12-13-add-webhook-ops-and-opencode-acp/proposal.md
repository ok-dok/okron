## Why

Webhook 服务上线后，接入 GitHub、GitLab、Codeup 等外部代码托管平台仍需额外编写验签中转层，且长期运行后 SQLite 终态事件记录会持续增长、缺少统一的 `doctor` 体检与常驻服务模板。同时，本机具备完整客户端权限请求机制的 OpenCode ACP 需要纳入一等预设与真实进程验收矩阵。

## What Changes

- 新增任务级 `--webhook-source okron|github|gitlab|codeup`（默认 `okron`）及按任务隔离的签名密钥 `secrets/webhook-<job>.key`（`okron webhook init [--job <name>]`）。
- 新增 `okron webhook prune` 与终态事件自动保留上限裁剪，扩充 `okron doctor` Webhook 诊断与 `okron status --json` 结构化输出，补充常驻守护配置文档。
- 新增 `opencode-acp` 预设；加固权限白名单在 Provider 显式提供 `toolCall.name` 时的匹配边界，避免文件名标题误命中 `tool:<glob>`；纳入本机真实 OpenCode ACP 全链路验收。

## Capabilities

### Modified Capabilities

- `webhook-trigger`：多源原生验签、按任务密钥隔离、终态记录裁剪与运维体检。
- `agent-harness`：新增 `opencode-acp` 内置预设。
- `acp-runtime`：显式工具名优先于标题的白名单匹配边界与多 Provider 实机适配。

## Impact

保持零第三方核心依赖与本机回环监听模型；未指定 `--webhook-source` 的存量 Webhook 任务保持 `okron` HMAC+时间窗契约不变。
