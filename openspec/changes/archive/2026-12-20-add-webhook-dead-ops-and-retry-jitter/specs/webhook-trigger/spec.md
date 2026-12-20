# webhook-trigger Delta

## ADDED Requirements

### Requirement: 死信批量重放与状态过滤

`okron webhook events` MUST 支持 `--status <status>` 精确过滤；`okron webhook retry` MUST 支持 `--all-dead [--job <name>] [--limit N]` 按 seq 顺序批量将 dead 事件重新入队（1..10000，默认 100），且 MUST 拒绝同时传入 event_id 与 `--all-dead`。

#### Scenario: 批量重放死信

- **WHEN** 队列存在 3 条 dead 事件，用户执行 `okron webhook retry --all-dead --limit 1`
- **THEN** 仅 seq 最早的 1 条重新变为 queued，其余 2 条保持 dead

### Requirement: 重试随机抖动

任务 MUST 支持 `webhook_retry_jitter_s`（0..3600，默认 0）；失败重试延迟 MUST 为 `backoff_s * 2^(attempts-1) + random(0..jitter_s)`，事件记录 MUST 暴露 `next_retry_at`。

#### Scenario: 抖动范围

- **WHEN** 事件失败且策略为 `backoff_s=0, jitter_s=30`
- **THEN** 事件被重新排队，`next_retry_at` 落在当前时间到当前时间 +30s 之间
