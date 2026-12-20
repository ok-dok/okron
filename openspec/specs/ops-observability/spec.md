# ops-observability Specification

## Purpose
TBD - created by archiving change harden-ops-ecosystem-and-release-v1. Update Purpose after archive.
## Requirements
### Requirement: 统一告警钩子

系统 MUST 将断路器打开、Webhook 执行失败、配置缺陷等告警统一写入 `log.jsonl`（`kind=alert`）；当配置 `alert_command`（或环境变量 `OKRON_ALERT_COMMAND`）时 MUST 以 JSON 行作为 stdin 调用该命令，超时 10s，且钩子失败 MUST NOT 影响主流程。

#### Scenario: 断路器告警触发钩子

- **WHEN** 门控连续错误达到阈值使断路器打开且已配置 `alert_command`
- **THEN** 告警行写入日志且钩子命令收到包含 `code="circuit_open"` 的 JSON

### Requirement: 指标输出

`okron metrics` MUST 以 Prometheus 文本格式输出 gate 计数/断路器、job 最近状态、webhook 队列计数与 webhook 服务运行状态；Webhook 服务 `GET /metrics` MUST 提供队列与服务指标。

#### Scenario: 输出指标

- **WHEN** 用户执行 `okron metrics`
- **THEN** 输出包含 `okron_gate_runs_total`、`okron_job_last_status`、`okron_webhook_queue_events` 等指标

### Requirement: 有界异步告警队列

告警钩子 MUST 通过有界后台队列（上限 64）异步执行，等待超时 10s；排满时 MUST 丢弃最旧待处理任务而不阻塞主流程；CLI 命令结束前 MUST 在有限时间内 flush 已排队钩子。

#### Scenario: 告警不阻塞门控主路径

- **WHEN** 一次门控执行触发告警且 `alert_command` 较慢
- **THEN** 门控判定与状态写盘不等待钩子进程结束，CLI 退出前最多等待 12s flush

### Requirement: 指标加载只读

`okron metrics` MUST 以只读方式加载任务定义，MUST NOT 因损坏定义写缺陷文件或触发告警钩子。

#### Scenario: 损坏任务不影响 metrics

- **WHEN** `$OKRON_HOME/jobs` 中存在损坏 JSON 且用户执行 `okron metrics`
- **THEN** 命令正常输出其余指标且不新增日志告警

### Requirement: 扩展运维指标

`okron metrics` MUST 输出 Webhook 精确状态事件（`okron_webhook_events`）、死信数（`okron_webhook_dead_events`）、告警队列丢弃（`okron_alert_hook_dropped_total`）、OAuth 刷新失败（`okron_oauth_refresh_failures_total`）、MCP 上游失败/重连（`okron_mcp_upstream_*`）与 Webhook 失败计数；Webhook `/metrics` MUST 输出精确状态与死信指标。

#### Scenario: 失败事件计数进入指标

- **WHEN** 日志中存在 `alert_hook` dropped、`oauth` refresh_failed 或 `hub` upstream_failed/reconnected 记录
- **THEN** 对应 Prometheus counter 在 `okron metrics` 中递增

