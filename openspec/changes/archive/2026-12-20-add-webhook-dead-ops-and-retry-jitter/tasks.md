## 1. 死信运维

- [x] 1.1 `WebhookQueue::recent_with_status` 支持状态过滤并输出 `next_retry_at`。
- [x] 1.2 新增 `retry_all_dead` 与 CLI `webhook retry --all-dead --limit`，参数校验与单 ID 兼容。

## 2. 重试抖动

- [x] 2.1 引入 `RetryPolicy`，`fail_event` 延迟叠加随机抖动；任务字段与 `--webhook-retry-jitter` 校验。

## 3. 验证与归档

- [x] 3.1 新增 webhook_dead_ops 测试；make check 与 OpenSpec 严格校验通过并归档。
