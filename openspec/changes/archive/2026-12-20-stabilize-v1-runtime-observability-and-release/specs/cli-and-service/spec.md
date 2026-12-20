# cli-and-service Delta

## ADDED Requirements

### Requirement: Doctor OAuth 状态与 MCP 探测

`okron doctor` MUST 输出 `oauth   :` 行汇总令牌缓存（valid / expired refreshable / expired login required / invalid），Webhook 统计包含 dead 与 queued>100 的 backlog 提示；`okron doctor --probe` MUST 以 3s 超时探测每个已启用 MCP 上游并输出 `mcp-probe:` 行。

#### Scenario: 探测上游

- **WHEN** 用户执行 `okron doctor --probe` 且存在可连接的 MCP 上游
- **THEN** 输出该上游的工具/资源/prompt 数量；连接失败则输出明确告警行
