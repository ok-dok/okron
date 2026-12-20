## Why

Webhook 死信目前只能单个按 ID 或人工排查，重试退避没有随机抖动，多任务同时失败时容易形成重试惊群；运维还需要按状态过滤事件列表。

## What Changes

- `okron webhook events` 新增 `--status` 精确状态过滤；事件输出增加 `next_retry_at`。
- 新增 `okron webhook retry --all-dead [--job] [--limit]` 批量按 seq 重放死信，单事件重放保持兼容；非法参数组合报错。
- 任务新增 `webhook_retry_jitter_s` / `--webhook-retry-jitter`，重试延迟叠加 `[0, jitter_s]` 随机抖动。

## Capabilities

### Modified Capabilities

- `webhook-trigger`：死信批量运维、状态过滤与重试抖动。

## Impact

仅扩展 Webhook 队列查询/重试与任务字段，兼容已有 `webhook.sqlite3` 与任务定义。
