## ADDED Requirements

### Requirement: 门控沙箱配置与状态命令

CLI MUST 支持 `okron config set gate_sandbox off|auto|sandbox-exec|bwrap`（别名 `disabled`/`none`、`bubblewrap` 可规范化为 `off`/`bwrap`，其它值 MUST 拒绝），`config unset gate_sandbox` 可移除配置。CLI MUST 提供 `okron sandbox status` 输出 JSON，包含 `ok`、`setting`、解析出的 `backend`、`available` 与 `active`；配置值非法时退出非零。环境变量 `OKRON_GATE_SANDBOX` 非空时 MUST 覆盖配置文件值。

#### Scenario: 查看默认与启用后的状态

- **WHEN** 初始执行 `okron sandbox status`
- **THEN** 输出 `setting: off` 与 `active: false`
- **WHEN** 执行 `okron config set gate_sandbox auto` 且后端可用
- **THEN** `sandbox status` 输出对应后端且 `available: true`、`active: true`

#### Scenario: 拒绝非法配置值

- **WHEN** 用户执行 `okron config set gate_sandbox bogus`
- **THEN** 命令失败并提示支持的取值
