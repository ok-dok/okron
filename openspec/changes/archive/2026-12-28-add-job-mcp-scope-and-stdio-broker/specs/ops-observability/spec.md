## MODIFIED Requirements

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
