## Why

后续新增的凭据 Broker、门控沙箱、Cron 时区、任务级限流、changed-files 回退、OAuth 自动发现与 MCP Sampling 缺少统一的 doctor 状态与 Prometheus 指标；排障时只能手工执行各子命令或翻日志。需要把这些控制面的可用性与计数纳入现有可观测性入口。

## What Changes

- `okron doctor` 新增 `broker` 行（未配置 / 可达版本 / 不可达告警）、`sandbox` 行（off / 生效后端 / 不可用或非法设置告警），`jobs` 行追加 `timezone=N`（使用 IANA 时区的任务数）。
- `okron metrics` 新增 gauges：`okron_gate_sandbox_active`、`okron_gate_sandbox_available`、`okron_gate_sandbox_configured`、`okron_broker_configured`。
- `okron metrics` 新增日志 counters：
  - `okron_webhook_rate_limited_total`、`okron_webhook_files_fetched_total`、`okron_webhook_file_fetch_failures_total`；
  - `okron_oauth_discoveries_total`、`okron_oauth_discovery_failures_total`；
  - 按 `ok` 布尔拆分的 `okron_broker_http_mcp_requests_total` / `okron_broker_http_mcp_failures_total` 与 `okron_mcp_sampling_requests_total` / `okron_mcp_sampling_failures_total`。
- 审计日志补充：`handle_sampling_request` 写 `kind=hub, action=sampling, ok`；OAuth 自动发现失败写 `kind=oauth, action=discovery_failed, server, error`。
- 新增 `tests/observability_new_features.rs` 覆盖 doctor 与 metrics，并在 `http_sampling`、`oauth_auto_discovery` 断言新增审计行。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `ops-observability`：新控制面的 doctor 体检、metrics gauge/counter 与审计事件。

## Impact

只增加只读诊断输出、日志行与指标；doctor 的 broker 检查最多等待 Broker ping 5 秒；不改变 Broker/沙箱/调度/Webhook 主流程。
