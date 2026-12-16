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

