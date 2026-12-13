## ADDED Requirements

### Requirement: 内置 OpenCode ACP 预设

系统 MUST 提供 `opencode-acp` 内置预设，默认协议为 `acp`、启动命令为 `opencode acp`、缺省权限策略为 `read`，并支持与 `--mcp-hub`、`--permission-policy` 及白名单参数组合注册。

#### Scenario: 注册 OpenCode ACP harness

- **WHEN** 用户执行 `okron agent add opencode-acp --preset opencode-acp`
- **THEN** 注册表保存 `protocol=acp`、命令 `opencode`、参数 `["acp"]` 与 `permission_policy=read`
