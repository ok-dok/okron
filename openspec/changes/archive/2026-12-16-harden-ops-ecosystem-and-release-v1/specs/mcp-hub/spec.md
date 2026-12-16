# mcp-hub Delta

## ADDED Requirements

### Requirement: 按上游超时配置

MCP server 定义 MUST 支持可选 `connect_timeout` 与 `call_timeout`（秒）；Hub 连接/列举/调用上游时 MUST 优先使用 server 级配置，否则回退 `OKRON_HUB_CONNECT_TIMEOUT`（默认 10s）与 `OKRON_HUB_CALL_TIMEOUT`（默认 120s）。

#### Scenario: 慢启动上游不阻塞握手

- **WHEN** 上游启动耗时 3s，客户端先发送 `initialize` 再发送 `tools/list`
- **THEN** `initialize` 立即返回，`tools/list` 等待上游就绪后返回工具列表
