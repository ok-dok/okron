## MODIFIED Requirements

### Requirement: 指标输出

`okron metrics` MUST 以 Prometheus 文本格式输出 gate 计数/断路器、job 最近状态、webhook 队列计数与 webhook 服务运行状态；`okron metrics` 与 Webhook 服务 `GET /metrics` MUST 统一使用 `okron_webhook_service_up` 表示服务存活状态。

#### Scenario: 输出指标

- **WHEN** 用户执行 `okron metrics`
- **THEN** 输出包含 `okron_gate_runs_total`、`okron_job_last_status`、`okron_webhook_queue_events` 与 `okron_webhook_service_up` 等指标

### Requirement: 指标加载只读

`okron metrics` 与 `okron doctor` MUST 以只读方式加载任务定义并打开 `webhook.sqlite3`（`SQLITE_OPEN_READ_ONLY`，不执行建表、迁移或 WAL 切换），MUST NOT 因损坏定义写缺陷文件或触发告警钩子。日志指标 MUST 通过单遍流式读取汇总，且日志轮转覆写最旧备份前 MUST 将其计数累加至 `internal/metrics_retired.json`，保证计数器跨轮转单调不倒退。

#### Scenario: 只读队列与跨轮转单调计数

- **WHEN** `webhook.sqlite3` 仅具有只读权限，或 `log.jsonl` 经历多次轮转覆写旧备份后执行 `okron metrics`
- **THEN** 命令正常输出指标、不产生写入副作用且不触发告警
- **AND** 已轮转删除的历史日志计数仍保留在对应 `*_total` 指标中

### Requirement: 新控制面可观测性

`okron doctor` MUST 输出 `broker  :` 行反映 `broker_socket` 未配置、可达（含版本）或配置但不可达（含告警）；MUST 输出 `sandbox :` 行反映 `gate_sandbox` 为 off、生效中的后端（如 `auto via sandbox-exec`）或不可用/非法配置告警；`jobs    :` 行 MUST 包含 `timezone=N`，N 为带有非空 `timezone` 的任务数。Doctor 的 Broker 探测 MUST 不阻塞超过其 5 秒 ping 超时。

`okron metrics` MUST 新增 gauge：`okron_gate_sandbox_active`（是否实际生效）、`okron_gate_sandbox_available`（配置后端是否可用）、`okron_gate_sandbox_configured`（非 off 或配置非法时为 1）、`okron_broker_configured`（是否配置 `broker_socket`）。MUST 暴露只读日志计数器：`okron_webhook_rate_limited_total`（`webhook.rate_limited`）、`okron_oauth_discoveries_total`（`oauth.discovered`）、`okron_oauth_discovery_failures_total`（`oauth.discovery_failed`）、`okron_broker_http_mcp_requests_total` / `okron_broker_http_mcp_failures_total`（`broker.http_mcp` 按 `ok=true/false`）、`okron_mcp_sampling_requests_total` / `okron_mcp_sampling_failures_total`（`hub.sampling` 按 `ok=true/false`），不再导出已移除的 `okron_webhook_files_fetched_total` / `okron_webhook_file_fetch_failures_total`。

MCP 采样请求处理 MUST 追加 `kind=hub, action=sampling, ok` 审计；OAuth 自动发现失败 MUST 追加 `kind=oauth, action=discovery_failed, server, error` 审计且错误摘要截断。

#### Scenario: Doctor 报告新控制面状态

- **WHEN** 配置了 `gate_sandbox=auto`、存在带 `timezone` 的 Cron 任务，并分别启动或停止配置的 Broker 后执行 `okron doctor`
- **THEN** 输出包含 `jobs    : N (timezone=M)`、`sandbox : auto via <backend>`（可用时）以及 `broker  : ok (unix://... version ...)` 或 `broker  : ⚠ configured but unreachable`

#### Scenario: Metrics 暴露新控制面计数

- **WHEN** 日志中存在限流、OAuth 发现、Broker HTTP MCP 与 sampling 的成功/失败记录并执行 `okron metrics`
- **THEN** 输出对应 `*_total` 计数器为准确计数，并输出 sandbox 与 broker configured gauges，且不再包含 `okron_webhook_files_fetched_total`

#### Scenario: 采样与发现失败写入审计

- **WHEN** 上游发起 sampling 请求（成功/未配置命令）或 OAuth 自动发现失败
- **THEN** `log.jsonl` 包含 `hub.sampling` 的 `ok=true/false` 或 `oauth.discovery_failed` 记录
