## ADDED Requirements

### Requirement: 显式工具名优先于标题匹配权限白名单

当 Provider 在 `session/request_permission` 的 `toolCall` 中显式提供工具名（如 `name` 字段）时，`tool:<glob>` 与裸工具名白名单条目 MUST 仅匹配该工具名，不得因 `title`（如目标文件名）同名而放行其他工具；仅当工具名缺失时才回退匹配 `title`。

#### Scenario: 文件名与白名单工具同名时拒绝其他写工具

- **WHEN** agent 配置 `permission_policy=auto`、`permission_allow=["tool:apply_patch"]`
- **AND** Provider 请求 `kind=edit`、`name=write`、`title=apply_patch`
- **THEN** 客户端拒绝该请求，不因标题与白名单同名而误批 `write` 工具
