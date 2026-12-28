## ADDED Requirements

### Requirement: Hub 按需上游挂载与故障降级提示

`okron mcp serve` MUST 支持可选 `--servers <s1,s2>` 与 `--require <s1,s2>` 参数，仅挂载所列上游（未指定 `--servers` 时保持挂载全部已启用上游）。当指定 `--require` 时，Hub MUST 在初始化阶段同步校验所有必需上游连通性与工具列表；任一必需上游启动或发现失败时 MUST 记录 `mcp_required_unavailable` 告警、向 stderr 输出脱敏错误并以退出码 `1` fail-closed 退出。非必需上游启动失败时，Hub MUST 保持其余上游可用，对错误文本脱敏（移除 URL query/fragment 及长度至少为 6 的 secret 值并截断）后记录，并在 `tools/call` 或 `prompts/get` 命中 `<failed>__*` 时返回包含脱敏原因的显式降级提示。

#### Scenario: 必需上游失败导致 Hub fail-closed 退出

- **WHEN** 执行 `okron mcp serve --servers broken --require broken`
- **THEN** 进程退出码为 `1`，stderr 包含脱敏失败原因，且写入 `mcp_required_unavailable` 告警

#### Scenario: 可选上游失败返回脱敏降级提示

- **WHEN** 执行 `okron mcp serve --servers good,bad` 且 `bad` 启动报错中包含敏感 query 或 secret 值
- **THEN** `good` 的工具仍可正常列出与调用
- **AND** 调用 `bad__anything` 返回明确不可用降级提示，且错误文本中不包含原始 secret 或 URL query 参数
