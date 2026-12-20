## ADDED Requirements

### Requirement: ACP 流式进度与附件元数据

ACP 运行时 MUST 支持在 turn 执行期间通过增量回调接收每个 `session/update`，并保持 `AcpRunner::call` 默认行为不变。CLI `okron agent test <name> --exec --stream` MUST 将 `agent_message_chunk`、`agent_thought_chunk`、`tool_call`、`tool_call_update` 格式化为 `[message]` / `[thought]` / `[tool]` 进度行实时输出到 stderr，stdout MUST 仍只包含 preview 与最终 JSON 摘要。

运行时 MUST 识别 `image`、`audio`、`resource_link`、`resource` ContentBlock：文本输出中使用 `[image <mime>]`、`[audio <mime>]`、`[resource_link <name> <uri>]`、`[resource <uri>]` 占位符（`resource` 附带的文本内容 MUST 保留），并收集工具更新 `content` 中的附件。ACP 结果 MUST 包含 `attachments` 数组，去重上限 50，每项仅包含类型及安全元数据（`mime_type`、`uri`、`name`、`title`、`description`、`size_bytes`、`text_chars`、`blob_bytes`、短 `sha256`）；MUST NOT 包含或输出 image/audio 的 base64 `data` 与 `blob` 原始内容。非空 `attachments` MUST 复制到 job run record。

#### Scenario: 流式输出不含原始数据

- **WHEN** Provider 发送 image/audio/resource_link/resource 更新并执行 `agent test --exec --stream`
- **THEN** stderr 按事件顺序出现占位符进度行，stdout 摘要的 `attachments` 包含类型、mime、uri 等元数据
- **AND** stderr 与 stdout 均不出现原始 base64 数据
- **AND** 不带 `--stream` 时 stderr 不输出进度行

#### Scenario: run record 持久化附件元数据

- **WHEN** ACP 任务返回附件并以 `job run --force` 执行
- **THEN** run record 写入 `attachments` 数组且不包含原始数据
