# ops-observability Specification

## Purpose
TBD - created by archiving change harden-ops-ecosystem-and-release-v1. Update Purpose after archive.
## Requirements
### Requirement: 统一告警钩子

系统 MUST 将断路器打开、Webhook 耗尽重试进入死信（`webhook_failed`）、MCP Hub 配置/权限/传输异常、配置缺陷等所有告警统一经 `core::emit_alert` 写入 `log.jsonl`（`kind=alert`）；当配置 `alert_command`（或环境变量 `OKRON_ALERT_COMMAND`）时 MUST 以 JSON 行作为 stdin 调用该命令，超时 10s，且钩子失败 MUST NOT 影响主流程。

#### Scenario: 断路器或 Hub 告警触发钩子

- **WHEN** 门控连续错误达到阈值使断路器打开，或 Hub 检测到 `read_only_server_has_write_tools` 等告警且已配置 `alert_command`
- **THEN** 告警行写入日志且钩子命令收到对应 `code` 的 JSON

### Requirement: 指标输出

`okron metrics` MUST 以 Prometheus 文本格式输出 gate 计数/断路器、job 最近状态、webhook 队列计数与 webhook 服务运行状态；`okron metrics` 与 Webhook 服务 `GET /metrics` MUST 统一使用 `okron_webhook_service_up` 表示服务存活状态。

#### Scenario: 输出指标

- **WHEN** 用户执行 `okron metrics`
- **THEN** 输出包含 `okron_gate_runs_total`、`okron_job_last_status`、`okron_webhook_queue_events` 与 `okron_webhook_service_up` 等指标

### Requirement: 有界异步告警队列

告警钩子 MUST 通过有界后台队列（上限 64）异步执行，等待超时 10s；排满时 MUST 丢弃最旧待处理任务而不阻塞主流程；CLI 命令结束前 MUST 在有限时间内 flush 已排队钩子。

#### Scenario: 告警不阻塞门控主路径

- **WHEN** 一次门控执行触发告警且 `alert_command` 较慢
- **THEN** 门控判定与状态写盘不等待钩子进程结束，CLI 退出前最多等待 12s flush

### Requirement: 指标加载只读

`okron metrics` 与 `okron doctor` MUST 以只读方式加载任务定义并打开 `webhook.sqlite3`（`SQLITE_OPEN_READ_ONLY`，不执行建表、迁移或 WAL 切换），MUST NOT 因损坏定义写缺陷文件或触发告警钩子。日志指标 MUST 通过单遍流式读取汇总，且日志轮转覆写最旧备份前 MUST 将其计数累加至 `internal/metrics_retired.json`，保证计数器跨轮转单调不倒退。

#### Scenario: 只读队列与跨轮转单调计数

- **WHEN** `webhook.sqlite3` 仅具有只读权限，或 `log.jsonl` 经历多次轮转覆写旧备份后执行 `okron metrics`
- **THEN** 命令正常输出指标、不产生写入副作用且不触发告警
- **AND** 已轮转删除的历史日志计数仍保留在对应 `*_total` 指标中

### Requirement: 扩展运维指标

`okron metrics` MUST 输出 Webhook 精确状态事件（`okron_webhook_events`）、死信数（`okron_webhook_dead_events`）、告警队列丢弃（`okron_alert_hook_dropped_total`）、OAuth 刷新失败（`okron_oauth_refresh_failures_total`）、MCP 上游失败/重连（`okron_mcp_upstream_*`）与 Webhook 失败计数；Webhook `/metrics` MUST 输出精确状态与死信指标。

#### Scenario: 失败事件计数进入指标

- **WHEN** 日志中存在 `alert_hook` dropped、`oauth` refresh_failed 或 `hub` upstream_failed/reconnected 记录
- **THEN** 对应 Prometheus counter 在 `okron metrics` 中递增

### Requirement: 新控制面可观测性

`okron doctor` MUST 输出 `broker  :` 行反映 `broker_socket` 未配置、可达（含版本）或配置但不可达（含告警）；MUST 输出 `sandbox :` 行反映 `gate_sandbox` 为 off、生效中的后端（如 `auto via sandbox-exec`）或不可用/非法配置告警；`jobs    :` 行 MUST 包含 `timezone=N`，N 为带有非空 `timezone` 的任务数。Doctor 的 Broker 探测 MUST 不阻塞超过其 5 秒 ping 超时。

`okron metrics` MUST 新增 gauge：`okron_gate_sandbox_active`（是否实际生效）、`okron_gate_sandbox_available`（配置后端是否可用）、`okron_gate_sandbox_configured`（非 off 或配置非法时为 1）、`okron_broker_configured`（是否配置 `broker_socket`）。MUST 暴露只读日志计数器：`okron_webhook_rate_limited_total`（`webhook.rate_limited`）、`okron_oauth_discoveries_total`（`oauth.discovered`）、`okron_oauth_discovery_failures_total`（`oauth.discovery_failed`）、`okron_broker_http_mcp_requests_total` / `okron_broker_http_mcp_failures_total`（`broker.http_mcp` 按 `ok=true/false`）、`okron_broker_stdio_mcp_requests_total` / `okron_broker_stdio_mcp_failures_total`（`broker.stdio_mcp` 按 `ok=true/false`）、`okron_mcp_required_unavailable_total`（`alert` 且 `code="mcp_required_unavailable"`）、`okron_mcp_sampling_requests_total` / `okron_mcp_sampling_failures_total`（`hub.sampling` 按 `ok=true/false`），不再导出已移除的 `okron_webhook_files_fetched_total` / `okron_webhook_file_fetch_failures_total`。

MCP 采样请求处理 MUST 追加 `kind=hub, action=sampling, ok` 审计；Broker `stdio_mcp` 请求处理 MUST 追加 `kind=broker, action=stdio_mcp, server, ok` 审计；OAuth 自动发现失败 MUST 追加 `kind=oauth, action=discovery_failed, server, error` 审计且错误摘要截断。

#### Scenario: Doctor 报告新控制面状态

- **WHEN** 配置了 `gate_sandbox=auto`、存在带 `timezone` 的 Cron 任务，并分别启动或停止配置的 Broker 后执行 `okron doctor`
- **THEN** 输出包含 `jobs    : N (timezone=M)`、`sandbox : auto via <backend>`（可用时）以及 `broker  : ok (unix://... version ...)` 或 `broker  : ⚠ configured but unreachable`

#### Scenario: Metrics 暴露新控制面计数

- **WHEN** 日志中存在限流、OAuth 发现、Broker HTTP/stdio MCP、`mcp_required_unavailable` 告警与 sampling 的成功/失败记录并执行 `okron metrics`
- **THEN** 输出对应 `*_total` 计数器为准确计数，并输出 sandbox 与 broker configured gauges，且不再包含 `okron_webhook_files_fetched_total`

#### Scenario: 采样与发现失败写入审计

- **WHEN** 上游发起 sampling 请求（成功/未配置命令）、Broker 处理 `stdio_mcp` 或 OAuth 自动发现失败
- **THEN** `log.jsonl` 包含 `hub.sampling`、`broker.stdio_mcp` 的 `ok=true/false` 或 `oauth.discovery_failed` 记录

### Requirement: 钩子沙箱可观测性

`okron doctor` 的 `sandbox :` 行 MUST 同时报告 gate 与 hook 作用域状态（例如 `auto via sandbox-exec; hook=off` 或 `off; hook=auto via ...`），gate 作用域处于启用状态时 MUST 保持 `sandbox : <setting> via <backend>` 前缀兼容。`okron metrics` MUST 输出 gauge：`okron_hook_sandbox_active`（hook 沙箱是否实际生效）、`okron_hook_sandbox_available`（配置后端是否可用）、`okron_hook_sandbox_configured`（非 off 或配置非法时为 1）。

#### Scenario: Doctor 与 Metrics 展示 hook 沙箱状态

- **WHEN** 配置 `hook_sandbox=auto`（gate 保持 off）并执行 `okron doctor` / `okron metrics`
- **THEN** doctor 的 sandbox 行包含 `off; hook=auto via <backend>`（后端可用时）
- **AND** metrics 包含 `okron_hook_sandbox_configured 1` 及可用的 active/available=1

