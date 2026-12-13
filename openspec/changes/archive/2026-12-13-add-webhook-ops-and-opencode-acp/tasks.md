## 1. Webhook 多源接入与队列裁剪

- [x] 1.1 支持任务级 `webhook_source`（`okron` / `github` / `gitlab` / `codeup`）、任务专属密钥 `webhook init --job` 与事件类型头透传。
- [x] 1.2 实现 `WebhookQueue.prune`、`okron webhook prune` 与单任务终态历史自动裁剪并补齐测试。

## 2. OpenCode ACP 预设、权限加固与运维诊断

- [x] 2.1 新增 `opencode-acp` 预设，加固 `toolCall.name` 存在时的白名单匹配边界并补齐回归测试。
- [x] 2.2 扩展 `okron doctor` Webhook 状态体检与 `okron status --json` 结构化输出。

## 3. 实机多 Provider 验收与发布归档

- [x] 3.1 纳入本机真实 OpenCode ACP 全链路验收测试（权限审批、MCP Hub、取消替换、会话恢复），复核 Hermes ACP。
- [x] 3.2 更新版本至 0.16.0 及操作文档，归档 OpenSpec 变更，完成全量校验并提交推送。
