# agent-harness Delta

## ADDED Requirements

### Requirement: harness MUST 声明执行协议

每个 harness MUST 声明 `protocol`，取值为 `cli` 或 `acp`；缺省 MUST 视为 `cli`，使存量定义无需迁移。`acp` harness MUST 提供 Provider 启动命令 `command` 与可选的 `args`，MUST NOT 要求命令模板包含 `{{prompt}}`。

#### Scenario: 注册 ACP harness

- **WHEN** 用户执行 `okron agent add hermes-acp --preset hermes-acp`
- **THEN** 注册表保存 `protocol=acp`、命令 `hermes acp`
- **AND** `okron agent list` 显示协议为 `acp`

#### Scenario: 存量 CLI harness

- **WHEN** 读取一个没有 `protocol` 字段的旧 agent 定义
- **THEN** 系统按 `cli` 执行
- **AND** 原有 `prompt_mode` 与占位符规则不变

### Requirement: ACP harness 的提示词 MUST 通过 session/prompt 投递

对 `protocol=acp` 的 harness，提示词 MUST 只通过 `session/prompt` 的 text content 发送；MUST NOT 把提示词写入启动 argv 或环境变量模板。`{{prompt}}` 出现在 ACP `args` 中时 MUST 在注册时拒绝。

#### Scenario: ACP 参数拒绝 prompt 占位符

- **WHEN** 用户注册 ACP harness 且 `--args` 含 `{{prompt}}`
- **THEN** 注册被拒绝并提示 ACP 使用 session/prompt

### Requirement: ACP harness MUST 声明权限策略

ACP harness MUST 支持 `permission_policy`，取值为 `read`（缺省）、`write`、`bypass`；可按 Provider 配置 `permission_mode` 并透传 `session/set_mode`。权限策略是客户端策略边界，不是沙箱；文档 MUST 明确这一点。

#### Scenario: 缺省安全策略

- **WHEN** 用户注册 ACP harness 未指定 `permission_policy`
- **THEN** 保存为 `read`
- **AND** 写工具权限请求默认被拒绝