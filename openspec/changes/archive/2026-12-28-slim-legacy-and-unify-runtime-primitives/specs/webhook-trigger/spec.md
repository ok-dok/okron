## MODIFIED Requirements

### Requirement: 失败事件自动退避重试

Webhook 任务 MUST 复用任务级 `max_retries`（0..10，Webhook 任务缺省为 2，且兼容读取旧定义中的 `webhook_max_retries`）与 `retry_backoff_s`（0..3600，缺省 30，兼容读取旧定义中的 `webhook_retry_backoff_s`）。事件执行 `error`/`timeout` 时，单次队列分发 MUST 仅执行一次任务尝试而不叠加进程内 sleep 重试；尝试次数未超过上限时 MUST 由 `WebhookQueue` 按指数退避设置 `next_retry_at` 并重新入队，耗尽后 MUST 进入 `dead` 且保留 payload/attempts/last_error。

#### Scenario: 自动重试后成功

- **WHEN** 任务配置 `max_retries=2`、`retry_backoff_s=0`，首次执行失败第二次成功
- **THEN** 事件最终 status 为 `ok` 且 attempts=2，无需人工 retry，且不会发生双层重试相乘

### Requirement: 重试随机抖动

任务 MUST 复用任务级 `retry_jitter_s`（0..3600，缺省 0，兼容读取旧定义中的 `webhook_retry_jitter_s`）；Webhook 失败重试延迟 MUST 为 `backoff_s * 2^(attempts-1) + random(0..jitter_s)`，事件记录 MUST 暴露 `next_retry_at`。

#### Scenario: 抖动范围

- **WHEN** 事件失败且策略为 `backoff_s=0, jitter_s=30`
- **THEN** 事件被重新排队，`next_retry_at` 落在当前时间到当前时间 +30s 之间

## REMOVED Requirements

### Requirement: PR/MR 变更文件 API 回退与路径过滤

**Reason**: 按架构减法决策 1B 移除 HTTP 入口内的同步平台文件拉取客户端（`src/webhook_files.rs`），消除同步翻页阻塞 HTTP 线程池与 URL 路径穿越风险。
**Migration**: 改用 `okron gate init github-pr-files` 生成的门控模板读取 `OKRON_EVENT_FILE` 完成变更文件拉取与路径过滤。
