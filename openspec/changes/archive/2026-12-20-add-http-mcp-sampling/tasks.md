## 1. MCP HTTP Sampling

- [x] 1.1 HttpMcpClient 流式解析 SSE 响应，处理 `sampling/createMessage` 服务端请求并通过独立 POST 回传 result/error，记录会话 ID。
- [x] 1.2 Broker 上游代理实现流式 SSE 采样应答（复用注入后的 secrets/OAuth 头与会话 ID），Hub 客户端仅解析最终响应。
- [x] 1.3 SSE 最终响应匹配跳过 `method` 请求，修复双向 id 冲突；未配置 sampling_command 回传 -32601 错误。
- [x] 1.4 新增 `tests/http_sampling.rs` 覆盖直连 SSE 采样往返、会话头、未配置命令错误回传与 Broker 模式采样/凭据头转发。
- [x] 1.5 更新 README、安装文档、CHANGELOG 并归档 OpenSpec。
