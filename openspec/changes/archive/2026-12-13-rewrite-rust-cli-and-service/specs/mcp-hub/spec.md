## ADDED Requirements

### Requirement: 单二进制内置 MCP Hub 与一次性调用

`okron mcp serve` 与 `okron call` MUST 直接内置于 `okron` 二进制中，无需额外安装外部 Python MCP SDK，同时支持 `stdio` 与 Streamable `http` 上游传输。

#### Scenario: 无 Python SDK 环境下运行 Hub

- **WHEN** 仅分发单个 `okron` 二进制并执行 `okron mcp serve` 或 `okron call`
- **THEN** 无需外部 Python 包即可连接上游 MCP 服务并按策略过滤与审计调用
