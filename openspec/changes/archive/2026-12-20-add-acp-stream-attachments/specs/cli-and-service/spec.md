## ADDED Requirements

### Requirement: ACP 流式测试参数

`okron agent test <name>` MUST 支持 `--stream` 布尔参数：与 `--exec` 且 Agent `protocol=acp` 同时使用时，把 ACP `session/update` 精简进度行实时写入 stderr；未传 `--stream` 或非 ACP Agent 时 MUST 保持原有输出。`--exec` 的 JSON 摘要 MUST 包含 `attachments` 字段（非 ACP/无附件时为 null）。

#### Scenario: 开启流式参数

- **WHEN** 用户对 ACP Agent 执行 `okron agent test <name> --exec --stream --prompt attachments`
- **THEN** stderr 按顺序包含 message/tool 进度行
- **AND** stdout 仍可解析为 preview 与最终 summary JSON，summary 包含 `attachments` 数组
