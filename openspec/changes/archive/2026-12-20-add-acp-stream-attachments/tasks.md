## 1. ACP 流式与附件

- [x] 1.1 `Turn` 增加增量 UpdateSink 回调并新增 `AcpRunner::call_with_sink`；`AcpProvider::prompt_with_sink` 在创建 Turn 时绑定回调避免丢事件。
- [x] 1.2 支持 image/audio/resource_link/resource ContentBlock 渲染占位符与去重附件元数据（上限 50，不含 base64/blob 原始数据）。
- [x] 1.3 `agent test --exec --stream` 实时打印进度行到 stderr，stdout 摘要与 run record 暴露 `attachments`。
- [x] 1.4 扩展 fake_acp 夹具并新增 `tests/acp_stream_attachments.rs` 覆盖流式顺序、附件元数据、原始数据不泄露与 run record 持久化。
- [x] 1.5 更新 `docs/acp.md`、README、CHANGELOG 并归档 OpenSpec 变更。
