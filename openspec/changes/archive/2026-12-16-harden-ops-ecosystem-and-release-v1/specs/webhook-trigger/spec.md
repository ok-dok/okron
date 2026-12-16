# webhook-trigger Delta

## ADDED Requirements

### Requirement: 入队前事件过滤

Webhook 任务 MUST 支持按事件名、动作、分支、路径、标签与评论内容过滤事件；未命中过滤规则的事件 MUST 返回 `202 {"status":"filtered"}` 且 MUST NOT 入队或唤醒 Agent。

#### Scenario: 分支不匹配被过滤

- **WHEN** 任务配置仅接受 `main` 分支，收到 `refs/heads/dev` 的 push 事件
- **THEN** 服务端返回 `202 {"status":"filtered"}`，队列与任务执行记录均不新增

### Requirement: 失败死信与人工重放

Webhook 事件执行失败（`error` / `timeout`）MUST 记录为终态 `dead`，保留原始 payload、累计 `attempts` 与 `last_error`，并 MUST 支持 `okron webhook retry <id> [--job <name>]` 将其重新入队。

#### Scenario: 失败事件重放

- **WHEN** 某事件执行失败进入 `dead` 状态后用户执行 `okron webhook retry`
- **THEN** 该事件重新变为 `queued` 且 `attempts` 递增，payload 保持可用

### Requirement: 回环健康与指标端点

Webhook HTTP 服务 MUST 在 127.0.0.1 提供 `GET /healthz` JSON 与 `GET /metrics` Prometheus 文本端点，反映队列计数与服务状态。

#### Scenario: 健康检查

- **WHEN** 客户端请求 `GET /healthz`
- **THEN** 返回 200 JSON，包含 `ok`、`queued`、`running`、`terminal` 字段
