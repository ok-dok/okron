# agent-harness Delta

## ADDED Requirements

### Requirement: 移除旧式 mcp_target 静态导出

系统 MUST NOT 再提供 `--mcp-target` 选项、Agent 定义 `mcp_target` 字段、`generated/` 静态 MCP 导出或 `OKRON_MCP_CONFIG` 注入；CLI Agent 接入 MCP MUST 通过 MCP Hub 或 Agent 自身配置完成。

#### Scenario: 旧参数被拒绝

- **WHEN** 用户执行 `okron agent add x --command true --mcp-target claude`
- **THEN** 命令因未知参数失败，不写入任何 `generated/` 文件
