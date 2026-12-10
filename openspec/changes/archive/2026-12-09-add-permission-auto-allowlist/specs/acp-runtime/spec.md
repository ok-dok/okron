# acp-runtime Delta

## ADDED Requirements

### Requirement: ACP 权限策略 MUST 支持自动审批与工具/命令白名单

客户端 MUST 支持 `permission_policy=auto`。`auto` MUST 自动批准读类
（`read` / `search` / `think` / `fetch`），并且只批准 `permission_allow` 白名单
命中的其他工具/命令；白名单为空时 MUST 等同 `read`。`permission_allow` MUST
支持 `kind:<glob>`、`tool:<glob>`、`command:<glob>` 与裸条目，命令 MUST 优先
从 `toolCall.rawInput` 提取。`write` 配置白名单时 MUST 只批准命中的写类；
`read` / `bypass` 与非空白名单组合 MUST 在注册或加载时被拒绝。权限摘要 MUST
能审计命中的规则。

#### Scenario: auto 自动批准白名单命令

- **WHEN** agent 配置 `permission_policy=auto` 和 `permission_allow=["command:git *"]`
- **AND** Provider 请求 `kind=execute`、命令为 `git status` 的权限
- **THEN** 客户端返回 allow，并在摘要中记录 `auto:command:git *`

#### Scenario: auto 拒绝未列入白名单的工具

- **WHEN** `permission_policy=auto`，白名单只有 `tool:apply_patch`
- **AND** Provider 请求 `kind=edit`、标题为 `edit notes`
- **THEN** 客户端返回拒绝，不自动放行写操作

#### Scenario: write 用白名单收窄

- **WHEN** `permission_policy=write` 且白名单为 `command:git *`
- **AND** Provider 请求 `kind=edit`、命令为 `git status`
- **THEN** 客户端拒绝该写请求

#### Scenario: read/bypass 不接受白名单

- **WHEN** agent 配置 `permission_policy=read` 或 `bypass`，并同时提供非空
  `permission_allow`
- **THEN** 注册或加载失败，并说明白名单仅适用于 `auto` / `write`