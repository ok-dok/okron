## Why

ACP Provider 通过 `session/update` 持续推送消息、思考、工具调用与附件块，但 okron 目前只在 turn 结束后输出聚合文本，且非文本 ContentBlock 被静默丢弃。需要提供实时进度观测与安全的附件元数据持久化。

## What Changes

- `AcpRunner` 新增 `call_with_sink` 增量回调；`okron agent test <name> --exec --stream` 将 `session/update` 精简进度行实时输出到 stderr，stdout 仍只输出最终 JSON 摘要，默认无 `--stream` 行为不变。
- 支持 `image` / `audio` / `resource_link` / `resource` ContentBlock：消息输出保留占位符（资源附带文本），工具更新内容收集附件。
- ACP 结果新增 `attachments` 元数据数组并写入 run record（非空时），去重上限 50，只保存类型、mime、uri/name/title/description、字节数/字符数/短 sha256；绝不保存或输出 base64 `data` 与 blob 原始内容。

## Capabilities

### New Capabilities

无。

### Modified Capabilities

- `acp-runtime`：流式进度回调、非文本附件占位符与安全元数据持久化。
- `cli-and-service`：`okron agent test --stream` 参数与输出契约。

## Impact

- 默认路径不变；新增字段 `attachments` 向后兼容。流式进度仅写 stderr，不影响 stdout JSON 解析与任务 run record 控制流。
