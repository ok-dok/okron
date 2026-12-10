# agent-harness Delta

## MODIFIED Requirements

### Requirement: ACP harness MUST 声明权限策略

ACP harness MUST 支持 `permission_policy`，取值为 `read`（缺省）、`write`、
`auto`、`bypass`；可按 Provider 配置 `permission_mode` 并透传
`session/set_mode`。`auto` 和 `write` MUST 支持 `permission_allow` 白名单；
`read` / `bypass` 与非空白名单组合 MUST 在注册或加载时拒绝。权限策略是客户端
策略边界，不是沙箱；文档 MUST 明确这一点。

#### Scenario: 缺省安全策略

- **WHEN** 用户注册 ACP harness 未指定 `permission_policy`
- **THEN** 保存为 `read`
- **AND** 写工具权限请求默认被拒绝

#### Scenario: auto 加白名单

- **WHEN** 用户注册 ACP harness 时指定 `permission_policy=auto`、`--allow-tool apply_patch` 和 `--allow-command 'git *'`
- **THEN** 定义保存 `permission_allow=["tool:apply_patch", "command:git *"]`
- **AND** 执行时只自动批准读类与这两条白名单命中的操作

#### Scenario: 白名单不适用于 read

- **WHEN** 用户注册 `permission_policy=read` 的 ACP harness，并同时传入
  `--allow-tool apply_patch`
- **THEN** 注册被拒绝，提示白名单需要 `auto` 或 `write`