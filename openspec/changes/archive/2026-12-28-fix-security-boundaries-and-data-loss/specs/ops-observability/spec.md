## MODIFIED Requirements

### Requirement: 统一告警钩子

系统 MUST 将断路器打开、Webhook 耗尽重试进入死信（`webhook_failed`）、MCP Hub 配置/权限/传输异常、配置缺陷等所有告警统一经 `core::emit_alert` 写入 `log.jsonl`（`kind=alert`）；当配置 `alert_command`（或环境变量 `OKRON_ALERT_COMMAND`）时 MUST 以 JSON 行作为 stdin 调用该命令，超时 10s，且钩子失败 MUST NOT 影响主流程。

#### Scenario: 断路器或 Hub 告警触发钩子

- **WHEN** 门控连续错误达到阈值使断路器打开，或 Hub 检测到 `read_only_server_has_write_tools` 等告警且已配置 `alert_command`
- **THEN** 告警行写入日志且钩子命令收到对应 `code` 的 JSON
