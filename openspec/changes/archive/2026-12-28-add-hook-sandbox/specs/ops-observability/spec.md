## ADDED Requirements

### Requirement: 钩子沙箱可观测性

`okron doctor` 的 `sandbox :` 行 MUST 同时报告 gate 与 hook 作用域状态（例如 `auto via sandbox-exec; hook=off` 或 `off; hook=auto via ...`），gate 作用域处于启用状态时 MUST 保持 `sandbox : <setting> via <backend>` 前缀兼容。`okron metrics` MUST 输出 gauge：`okron_hook_sandbox_active`（hook 沙箱是否实际生效）、`okron_hook_sandbox_available`（配置后端是否可用）、`okron_hook_sandbox_configured`（非 off 或配置非法时为 1）。

#### Scenario: Doctor 与 Metrics 展示 hook 沙箱状态

- **WHEN** 配置 `hook_sandbox=auto`（gate 保持 off）并执行 `okron doctor` / `okron metrics`
- **THEN** doctor 的 sandbox 行包含 `off; hook=auto via <backend>`（后端可用时）
- **AND** metrics 包含 `okron_hook_sandbox_configured 1` 及可用的 active/available=1
