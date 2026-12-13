## ADDED Requirements

### Requirement: 按任务隔离的多源 Webhook 验签

Webhook 任务 MUST 支持显式声明 `webhook_source`（`okron`、`github`、`gitlab`、`codeup`，缺省为 `okron`），服务端 MUST 仅按该任务声明的协议验签，不得跨协议回退。密钥 MUST 优先读取权限为 `0600` 的任务专属密钥 `secrets/webhook-<job>.key`，未配置时回退全局 `secrets/webhook.key`。

#### Scenario: GitHub 签名投递与去重

- **WHEN** 任务配置 `webhook_source=github` 且请求携带有效 `X-GitHub-Delivery` 与 `X-Hub-Signature-256`
- **THEN** 首次入队返回 202，并在携带 `X-GitHub-Event` 时将事件类型随事件元数据传递给门控与执行器
- **AND** 同一 `X-GitHub-Delivery` 重试返回 200 且不重复入队

#### Scenario: 协议不匹配或跨任务密钥隔离

- **WHEN** 向 `webhook_source=okron` 的任务发送 GitHub/Codeup 头，或使用任务 A 的专属密钥向任务 B 投递
- **THEN** 请求被拒绝（400 或 401）且不入队

### Requirement: 终态事件裁剪与运维体检

系统 MUST 支持按任务裁剪已处于终态的 Webhook 事件记录，保留活跃（`queued`、`running`）事件不受影响，并在运行过程中限制单任务终态历史无界增长。`okron doctor` MUST 报告 Webhook 密钥、服务运行态与队列积压概况。

#### Scenario: 裁剪终态记录并保留待处理事件

- **WHEN** 队列中同时存在多条已完成记录与未执行的 `queued` 记录，管理员执行 `okron webhook prune --keep 1`
- **THEN** 仅删除超出保留数的旧终态记录
- **AND** `queued` 记录完整保留且后续正常消费
