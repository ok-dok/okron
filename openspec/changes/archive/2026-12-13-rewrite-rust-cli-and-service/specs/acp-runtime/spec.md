## ADDED Requirements

### Requirement: ACP 会话直接挂载当前单二进制 Hub

当 ACP agent 配置 `mcp_hub`（`gate` 或 `agent`）时，`session/new` 与 `session/load` 注入的 `mcpServers` MUST 直接调用当前 `okron` 可执行文件启动本机 stdio Hub，不依赖外部解释器。

#### Scenario: ACP 注入单二进制 Hub

- **WHEN** 配置 `--mcp-hub gate` 的 ACP 任务创建或恢复会话
- **THEN** `mcpServers` 中的 `command` 为当前 `okron` 可执行文件路径，参数包含 `--home <OKRON_HOME> mcp serve --profile gate`
