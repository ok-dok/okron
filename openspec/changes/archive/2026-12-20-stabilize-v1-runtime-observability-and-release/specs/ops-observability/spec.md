# ops-observability Delta

## ADDED Requirements

### Requirement: 扩展运维指标

`okron metrics` MUST 输出 Webhook 精确状态事件（`okron_webhook_events`）、死信数（`okron_webhook_dead_events`）、告警队列丢弃（`okron_alert_hook_dropped_total`）、OAuth 刷新失败（`okron_oauth_refresh_failures_total`）、MCP 上游失败/重连（`okron_mcp_upstream_*`）与 Webhook 失败计数；Webhook `/metrics` MUST 输出精确状态与死信指标。

#### Scenario: 失败事件计数进入指标

- **WHEN** 日志中存在 `alert_hook` dropped、`oauth` refresh_failed 或 `hub` upstream_failed/reconnected 记录
- **THEN** 对应 Prometheus counter 在 `okron metrics` 中递增
